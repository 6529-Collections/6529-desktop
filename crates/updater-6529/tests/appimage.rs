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
