#![cfg(all(target_os = "linux", feature = "appimage"))]
use std::fs::{self, Permissions};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use updater_6529::{appimage::AppImage, measure, Artifact};

const OLD: &[u8] = b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0\x02\0\x3e\0old";
const NEW: &[u8] = b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0\x02\0\x3e\0new";
struct Case {
    dir: PathBuf,
    app: PathBuf,
    download: PathBuf,
    old: String,
    new: String,
}

impl Case {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "appimage-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        let app = dir.join("My renamed AppImage");
        let download = dir.join("next");
        fs::write(&app, OLD).unwrap();
        fs::set_permissions(&app, Permissions::from_mode(0o755)).unwrap();
        fs::write(&download, NEW).unwrap();
        fs::set_permissions(&download, Permissions::from_mode(0o600)).unwrap();
        Self {
            dir,
            app,
            download,
            old: measure(OLD).unwrap().1,
            new: measure(NEW).unwrap().1,
        }
    }
    fn old(&self) -> Artifact<'_> {
        Artifact {
            size: OLD.len() as u64,
            sha256: &self.old,
        }
    }
    fn new_image(&self) -> Artifact<'_> {
        Artifact {
            size: NEW.len() as u64,
            sha256: &self.new,
        }
    }
    fn slot(&self) -> PathBuf {
        fs::read_dir(&self.dir)
            .unwrap()
            .flatten()
            .find(|e| e.file_type().unwrap().is_dir())
            .unwrap()
            .path()
    }
    fn install(&self) -> std::io::Result<()> {
        AppImage::open(&self.app)?.install(&self.download, self.old(), self.new_image())
    }
}
impl Drop for Case {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

#[test]
fn relaunch_can_reverse_an_exchange_and_verify_the_recovery() {
    let c = Case::new();
    c.install().unwrap();
    assert_eq!(fs::read(&c.app).unwrap(), NEW);
    assert_eq!(
        fs::metadata(&c.app).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let app = AppImage::open(&c.app).unwrap();
    assert!(app.can_restore(c.new_image(), c.old()));
    assert!(app.confirm(c.old(), c.new_image()).is_err());
    app.restore(c.new_image(), c.old()).unwrap();
    assert_eq!(fs::read(&c.app).unwrap(), OLD);
    assert!(app.can_restore(c.old(), c.new_image()));
    app.confirm(c.old(), c.new_image()).unwrap();
    assert!(!c.slot().join("previous").exists());
}

#[test]
fn a_lost_process_leaves_either_the_old_file_or_the_checked_replacement() {
    let c = Case::new();
    drop(AppImage::open(&c.app).unwrap());
    let pending = c.slot().join("previous");
    fs::write(&pending, NEW).unwrap();
    fs::set_permissions(&pending, Permissions::from_mode(0o700)).unwrap();
    c.install().unwrap();
    assert!(c.install().is_err());
    assert_eq!(fs::read(&pending).unwrap(), OLD);
    AppImage::open(&c.app)
        .unwrap()
        .confirm(c.new_image(), c.old())
        .unwrap();
    assert_eq!(fs::read(&c.app).unwrap(), NEW);
    assert!(!pending.exists());
}

#[test]
fn a_changed_candidate_or_installed_file_leaves_the_old_install_alone() {
    let c = Case::new();
    for bad in [
        b"no".as_slice(),
        OLD,
        b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0\x02\0\x3e\0new-extra",
    ] {
        fs::write(&c.download, bad).unwrap();
        assert!(c.install().is_err());
        assert_eq!(fs::read(&c.app).unwrap(), OLD);
        assert!(!c.slot().join("previous").exists());
    }
    fs::write(&c.download, NEW).unwrap();
    fs::write(
        &c.app,
        b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0\x02\0\x3e\0alt",
    )
    .unwrap();
    assert!(c.install().is_err());
    assert_eq!(
        fs::read(&c.app).unwrap(),
        b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0\x02\0\x3e\0alt"
    );
}

#[test]
fn an_interrupted_copy_is_replaced_without_touching_its_target() {
    let c = Case::new();
    drop(AppImage::open(&c.app).unwrap());
    let partial = c.slot().join("incoming");
    symlink(&c.app, &partial).unwrap();
    c.install().unwrap();
    assert!(!partial.exists());
    assert_eq!(fs::read(c.slot().join("previous")).unwrap(), OLD);
    assert_eq!(fs::read(&c.app).unwrap(), NEW);
}

#[test]
fn the_application_can_pause_after_staging_and_resume_the_same_release() {
    let c = Case::new();
    let app = AppImage::open(&c.app).unwrap();
    assert!(app
        .install_if(&c.download, c.old(), c.new_image(), || false)
        .is_err());
    assert_eq!(fs::read(&c.app).unwrap(), OLD);
    assert!(!app.occupied().unwrap());
    app.install_if(&c.download, c.old(), c.new_image(), || true)
        .unwrap();
    assert!(app.can_restore(c.new_image(), c.old()));
}

#[test]
fn a_matching_digest_cannot_make_a_different_architecture_run() {
    let c = Case::new();
    let mut arm = NEW.to_vec();
    arm[18] = 183;
    fs::write(&c.download, &arm).unwrap();
    let digest = measure(arm.as_slice()).unwrap().1;
    let other = Artifact {
        size: arm.len() as u64,
        sha256: &digest,
    };
    assert!(AppImage::open(&c.app)
        .unwrap()
        .install(&c.download, c.old(), other)
        .is_err());
    assert_eq!(fs::read(&c.app).unwrap(), OLD);
}

#[test]
fn damaged_recovery_is_neither_run_nor_deleted() {
    let c = Case::new();
    c.install().unwrap();
    let saved = c.slot().join("previous");
    fs::write(
        &saved,
        b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0\x02\0\x3e\0bad",
    )
    .unwrap();
    let app = AppImage::open(&c.app).unwrap();
    assert!(!app.can_restore(c.new_image(), c.old()));
    assert!(app.restore(c.new_image(), c.old()).is_err());
    assert!(app.confirm(c.new_image(), c.old()).is_err());
    assert!(saved.exists());
    assert_eq!(fs::read(&c.app).unwrap(), NEW);
}

#[test]
fn concurrent_installers_and_links_cannot_replace_a_file() {
    let c = Case::new();
    let lock = AppImage::open(&c.app).unwrap();
    assert!(c.install().is_err());
    drop(lock);
    let link = c.dir.join("link");
    symlink(&c.app, &link).unwrap();
    assert!(AppImage::open(&link).is_err());
    symlink(&c.app, c.slot().join("previous")).unwrap();
    assert!(c.install().is_err());
    assert_eq!(fs::read(&c.app).unwrap(), OLD);
    fs::hard_link(&c.app, c.dir.join("hard")).unwrap();
    assert!(AppImage::inspect(&c.app).is_err());
}

#[test]
fn manual_download_remains_available_for_non_private_or_read_only_folders() {
    let c = Case::new();
    for mode in [0o555, 0o777, 0o775] {
        fs::set_permissions(&c.dir, Permissions::from_mode(mode)).unwrap();
        assert!(AppImage::inspect(&c.app).is_err());
    }
    fs::set_permissions(&c.dir, Permissions::from_mode(0o700)).unwrap();
    assert_eq!(fs::read(&c.app).unwrap(), OLD);
}

#[test]
fn resumed_downloads_are_private_without_changing_linked_files() {
    use updater_6529::appimage::open_partial;
    let c = Case::new();
    let partial = c.dir.join("partial");
    drop(open_partial(&partial).unwrap());
    assert_eq!(
        fs::metadata(&partial).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::write(&partial, NEW).unwrap();
    fs::set_permissions(&partial, Permissions::from_mode(0o664)).unwrap();
    drop(open_partial(&partial).unwrap());
    assert_eq!(
        fs::metadata(&partial).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::read(&partial).unwrap(), NEW);
    fs::remove_file(&partial).unwrap();
    fs::hard_link(&c.app, &partial).unwrap();
    assert!(open_partial(&partial).is_err());
    fs::remove_file(&partial).unwrap();
    symlink(&c.app, &partial).unwrap();
    assert!(open_partial(&partial).is_err());
    assert_eq!(
        fs::metadata(&c.app).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[test]
fn an_urgent_successor_preserves_older_files_even_when_permission_changes() {
    let c = Case::new();
    c.install().unwrap();
    let app = AppImage::open(&c.app).unwrap();
    let next = [NEW, b"-next"].concat();
    fs::write(&c.download, &next).unwrap();
    let (size, hash) = measure(next.as_slice()).unwrap();
    let third = Artifact {
        size,
        sha256: &hash,
    };
    let saved = c.slot().join("retained-1");
    assert!(app
        .install_if(&c.download, c.new_image(), c.old(), || false)
        .is_err());
    assert!(app
        .install_if(&c.download, c.new_image(), third, || false)
        .is_err());
    assert!(app.can_restore(c.new_image(), c.old()));
    assert!(!saved.exists());
    assert!(!c.slot().join("incoming").exists());
    app.install(&c.download, c.new_image(), third).unwrap();
    assert!(app.can_restore(third, c.new_image()));
    assert_eq!(fs::read(&saved).unwrap(), OLD);
    assert!(app.confirm(third, c.old()).is_err());
    app.confirm(third, c.new_image()).unwrap();
    assert_eq!(fs::read(&saved).unwrap(), OLD);
    assert_eq!(fs::read(&c.app).unwrap(), next);
}

#[test]
fn a_full_recovery_folder_never_overwrites_an_older_file() {
    let c = Case::new();
    c.install().unwrap();
    let app = AppImage::open(&c.app).unwrap();
    let next = [NEW, b"3"].concat();
    fs::write(&c.download, &next).unwrap();
    let (size, hash) = measure(next.as_slice()).unwrap();
    for n in 1..=3 {
        fs::write(c.slot().join(format!("retained-{n}")), [n]).unwrap();
    }
    assert!(app
        .install(
            &c.download,
            c.new_image(),
            Artifact {
                size,
                sha256: &hash
            }
        )
        .is_err());
    assert!(app.can_restore(c.new_image(), c.old()));
    assert!(!c.slot().join("incoming").exists());
    for n in 1..=3 {
        assert_eq!(
            fs::read(c.slot().join(format!("retained-{n}"))).unwrap(),
            [n]
        );
    }
}

#[test]
fn process_death_releases_the_lock_and_each_phase_can_resume() {
    use std::process::Command;
    use std::time::Duration;
    const PHASE: &str = "UPDATER_TEST_PHASE";
    if let Ok(phase) = std::env::var(PHASE) {
        let dir = std::env::current_dir().unwrap();
        let app = AppImage::open(&dir.join("My renamed AppImage")).unwrap();
        let old = Artifact {
            size: OLD.len() as u64,
            sha256: &measure(OLD).unwrap().1,
        };
        let new = Artifact {
            size: NEW.len() as u64,
            sha256: &measure(NEW).unwrap().1,
        };
        let pause = || -> bool {
            fs::write(&phase, b"locked").unwrap();
            std::thread::sleep(Duration::from_secs(20));
            panic!("parent did not terminate the child");
        };
        match phase.as_str() {
            "staged" => app.install_if(&dir.join("next"), old, new, pause).unwrap(),
            "installed" => app.install(&dir.join("next"), old, new).unwrap(),
            "restored" => app.restore(new, old).unwrap(),
            "confirmed" => app.confirm(old, new).unwrap(),
            _ => unreachable!(),
        }
        pause();
        return;
    }
    let c = Case::new();
    for phase in ["staged", "installed", "restored", "confirmed"] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "process_death_releases_the_lock_and_each_phase_can_resume",
            ])
            .env(PHASE, phase)
            .current_dir(&c.dir)
            .spawn()
            .unwrap();
        let ready = c.dir.join(phase);
        for _ in 0..500 {
            if ready.is_file() || child.try_wait().unwrap().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let conflict = AppImage::open(&c.app).is_err();
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        assert!(ready.is_file() && conflict, "{phase}");
        let app = AppImage::open(&c.app).unwrap();
        match phase {
            "staged" => assert!(app.can_restore(c.old(), c.new_image())),
            "installed" => assert!(app.can_restore(c.new_image(), c.old())),
            "restored" => app.restore(c.new_image(), c.old()).unwrap(),
            "confirmed" => {
                app.confirm(c.old(), c.new_image()).unwrap();
                assert!(!app.occupied().unwrap());
            }
            _ => unreachable!(),
        }
        assert_eq!(
            fs::read(&c.app).unwrap(),
            if phase == "installed" { NEW } else { OLD }
        );
    }
    c.install().unwrap();
    assert_eq!(fs::read(&c.app).unwrap(), NEW);
}

#[test]
fn failed_supersession_preserves_the_working_pair_and_can_retry() {
    let c = Case::new();
    c.install().unwrap();
    let bytes = [NEW, b"-third"].concat();
    fs::write(&c.download, &bytes).unwrap();
    let (size, hash) = measure(bytes.as_slice()).unwrap();
    let third = Artifact {
        size,
        sha256: &hash,
    };
    let slot = c.slot();
    for _ in 0..4 {
        let app = AppImage::open(&c.app).unwrap();
        let result = app.install_if(&c.download, c.new_image(), third, || {
            // The destination becomes read-only after staging.
            fs::set_permissions(&c.dir, Permissions::from_mode(0o555)).unwrap();
            true
        });
        fs::set_permissions(&c.dir, Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err());
        assert!(app.can_restore(c.new_image(), c.old()));
        assert_eq!(fs::read_dir(&slot).unwrap().count(), 1);
    }
    let app = AppImage::open(&c.app).unwrap();
    assert!(app
        .install_if(&c.download, c.new_image(), third, || false)
        .is_err());
    assert!(app.can_restore(c.new_image(), c.old()));
    app.install(&c.download, c.new_image(), third).unwrap();
    assert!(app.can_restore(third, c.new_image()));
    assert_eq!(fs::read(slot.join("retained-1")).unwrap(), OLD);
    assert!(!slot.join("retained-2").exists());
}

#[test]
fn three_supersessions_preserve_every_generation_and_stop_before_another_copy() {
    let c = Case::new();
    let versions: Vec<_> = (1..=6u8).map(|n| [OLD, &[n]].concat()).collect();
    let digests: Vec<_> = versions
        .iter()
        .map(|b| measure(b.as_slice()).unwrap())
        .collect();
    let file = |i: usize| Artifact {
        size: digests[i].0,
        sha256: &digests[i].1,
    };
    fs::write(&c.app, &versions[0]).unwrap();
    for (i, bytes) in versions.iter().enumerate().take(5).skip(1) {
        fs::write(&c.download, bytes).unwrap();
        let app = AppImage::open(&c.app).unwrap();
        app.install(&c.download, file(i - 1), file(i)).unwrap();
        assert!(app.can_restore(file(i), file(i - 1)));
    }
    fs::write(&c.download, &versions[5]).unwrap();
    let app = AppImage::open(&c.app).unwrap();
    assert!(app
        .install_if(&c.download, file(4), file(5), || panic!(
            "staged despite full capacity"
        ))
        .is_err());
    assert!(app.can_restore(file(4), file(3)));
    for (n, bytes) in versions.iter().take(3).enumerate() {
        assert_eq!(
            fs::read(c.slot().join(format!("retained-{}", n + 1))).unwrap(),
            *bytes
        );
    }
    app.confirm(file(4), file(3)).unwrap();
    app.install(&c.download, file(4), file(5)).unwrap();
    assert!(app.can_restore(file(5), file(4)));
}

#[test]
fn an_interrupted_supersession_recovers_before_or_after_archiving_the_older_copy() {
    for archived in [false, true] {
        let c = Case::new();
        c.install().unwrap();
        let slot = c.slot();
        let bytes = [NEW, b"-third"].concat();
        let (size, hash) = measure(bytes.as_slice()).unwrap();
        let third = Artifact {
            size,
            sha256: &hash,
        };
        // Simulate death after the successful swap of C with B, on
        // either side of the rename that saves A for manual recovery.
        let pending = slot.join(format!("exchange-{}-{}", c.new, hash));
        fs::rename(&c.app, &pending).unwrap();
        fs::write(&c.app, &bytes).unwrap();
        fs::set_permissions(&c.app, Permissions::from_mode(0o700)).unwrap();
        for n in 2..=3 {
            fs::write(slot.join(format!("retained-{n}")), [n]).unwrap();
        }
        if archived {
            fs::rename(slot.join("previous"), slot.join("retained-1")).unwrap();
        }
        for _ in 0..2 {
            let app = AppImage::open(&c.app).unwrap();
            assert!(app.can_restore(third, c.new_image()));
            assert_eq!(fs::read(slot.join("retained-1")).unwrap(), OLD);
            assert!(!pending.exists());
        }
    }
}

#[test]
fn a_failed_postcheck_keeps_every_copy_and_verifies_the_retry() {
    let c = Case::new();
    c.install().unwrap();
    let bytes = [NEW, b"-third"].concat();
    fs::write(&c.download, &bytes).unwrap();
    let (size, hash) = measure(bytes.as_slice()).unwrap();
    let third = Artifact {
        size,
        sha256: &hash,
    };
    let slot = c.slot();
    let pending = slot.join(format!("exchange-{}-{}", c.new, hash));
    let app = AppImage::open(&c.app).unwrap();
    assert!(app
        .install_if(&c.download, c.new_image(), third, || {
            fs::write(slot.join("incoming"), OLD).unwrap();
            true
        })
        .is_err());
    assert!(app.can_restore(c.new_image(), c.old()));
    drop(app);
    let app = AppImage::open(&c.app).unwrap();
    for _ in 0..4 {
        assert!(app.install(&c.download, c.new_image(), third).is_err());
        assert!(app.can_restore(c.new_image(), c.old()));
        assert_eq!(fs::read(&pending).unwrap(), OLD);
        assert!(!slot.join("retained-1").exists());
    }
    fs::write(&pending, &bytes).unwrap();
    assert!(app
        .install_if(&c.download, c.new_image(), third, || false)
        .is_err());
    assert_eq!(fs::read(&pending).unwrap(), bytes);
    assert!(app.can_restore(c.new_image(), c.old()));
    app.install(&c.download, c.new_image(), third).unwrap();
    assert!(app.can_restore(third, c.new_image()));
    assert_eq!(fs::read(slot.join("retained-1")).unwrap(), OLD);
}
