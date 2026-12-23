// OWNER: auto-update
//
// Installing a checked installer, per platform, behind `Apply` so the
// orchestration is tested with a fake (tests.rs). Only this file differs
// from the validator's model: the validator installs from a separate
// privileged task (SYSTEM / root); Desktop is a per-user app and installs
// as the user, from the app itself.
//
// - Windows: the NSIS per-user installer, silent update mode for the same
//   install folder: `/P /UPDATE /R` ("Restart now": passive progress, then
//   the app starts again) or `/S /UPDATE` (on quit: silent, no relaunch).
//   `/UPDATE` keeps the folder recorded in the registry, skips the
//   uninstall of the old version and the shortcuts; the installer asks for
//   no elevation (`RequestExecutionLevel user`). It is started detached,
//   then the app quits (its web server and engine stop in the normal exit
//   path); the installer's own running-app check waits for that. The
//   installer is atomic only as NSIS is: a failure shows on the next start
//   (machine.rs counts it). The way back runs the previous release's
//   installer, checked the same way, with the same flags.
// - macOS: the disk image is mounted read-only, the app inside is checked
//   (osverify::macos::check_app), copied into the staging folder, checked
//   again, then exchanged with the installed app in one atomic step
//   (`renamex_np` with `RENAME_SWAP`, as the validator), then checked again.
//   The exchange itself preserves the old app for recovery. Interrupted
//   updates from older releases are checked at the next start (`repair`). Not attempted when the app
//   runs from the disk image, from a translocated path, or from a folder
//   it can't write: the user is told to move it to Applications.

use std::path::Path;
#[cfg(any(target_os = "macos", test))]
use std::path::PathBuf;

/// A verified list supplies both files for an AppImage exchange.
pub type Pair<'a> = (updater_6529::Artifact<'a>, updater_6529::Artifact<'a>);

pub trait Apply: Send + Sync {
  /// Whether this installed copy can update itself (where it runs from).
  fn can_install(&self) -> Result<(), String>;
  fn verify_source(&self, _plan: &super::policy::Plan) -> Result<(), String> {
    Ok(())
  }
  /// These two probes only drive the page. Downloads, readiness events,
  /// installation and recovery always check the files independently.
  fn source_status(&self, plan: &super::policy::Plan) -> Result<(), String> {
    self.verify_source(plan)
  }
  fn download_status(&self, path: &Path, ready: &super::machine::Ready) -> bool {
    super::download::still_matches(path, ready.size, &ready.sha256)
  }
  fn verify_running(&self, _running: &super::machine::Ready) -> Result<(), String> {
    Ok(())
  }
  /// A macOS exchange can leave either release at the installed path.
  fn verify_bundle(&self, _version: &str) -> Result<(), String> {
    Ok(())
  }
  fn installation_id(&self) -> Option<String> {
    None
  }
  fn confirmed(&self, _files: Pair<'_>) -> Result<(), String> {
    Ok(())
  }
  /// Installs `installer` (checked) as release `version`; `relaunch`
  /// starts the app again afterwards. On Windows the app must quit right
  /// after this returns Ok.
  fn install(
    &self,
    installer: &Path,
    plan: &super::policy::Plan,
    relaunch: bool,
    permitted: &mut dyn FnMut() -> bool,
  ) -> Result<(), String>;
  /// Puts release `version` back: on Windows from its checked installer
  /// `installer`; on macOS from the app kept by the last install.
  fn go_back(
    &self,
    installer: Option<&Path>,
    version: &str,
    _files: Option<Pair<'_>>,
  ) -> Result<(), String>;
  /// Whether the way back to `version` is at hand.
  fn way_back_at_hand(
    &self,
    installer: Option<&Path>,
    version: &str,
    _files: Option<Pair<'_>>,
  ) -> bool;
  /// At start: removes what an install cut short left behind.
  fn repair(&self) -> Result<(), String> {
    Ok(())
  }
}

/// The installer's command line.
pub fn nsis_args(relaunch: bool) -> &'static [&'static str] {
  if relaunch {
    &["/P", "/UPDATE", "/R"]
  } else {
    &["/S", "/UPDATE"]
  }
}

#[cfg(windows)]
pub struct Nsis;

#[cfg(windows)]
impl Nsis {
  fn spawn(installer: &Path, relaunch: bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let run = |flags: u32| {
      std::process::Command::new(installer)
        .args(nsis_args(relaunch))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(flags)
        .spawn()
    };
    // Out of any job this process is in, so the installer outlives the
    // app; a job that forbids that still runs it.
    run(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
      .or_else(|_| run(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP))
      .map(|_| ())
      .map_err(|e| format!("the installer couldn't start ({e})"))
  }
}

#[cfg(windows)]
impl Apply for Nsis {
  fn can_install(&self) -> Result<(), String> {
    Ok(())
  }

  fn install(
    &self,
    installer: &Path,
    _plan: &super::policy::Plan,
    relaunch: bool,
    permitted: &mut dyn FnMut() -> bool,
  ) -> Result<(), String> {
    if !permitted() {
      return Err("Desktop paused the update".into());
    }
    Self::spawn(installer, relaunch)
  }

  fn go_back(
    &self,
    installer: Option<&Path>,
    _version: &str,
    _files: Option<Pair<'_>>,
  ) -> Result<(), String> {
    let installer = installer.ok_or("the release before has no installer kept")?;
    Self::spawn(installer, true)
  }

  fn way_back_at_hand(
    &self,
    installer: Option<&Path>,
    _version: &str,
    _files: Option<Pair<'_>>,
  ) -> bool {
    installer.is_some_and(Path::is_file)
  }
}

#[cfg(target_os = "macos")]
pub struct MacSwap {
  /// A private local folder of the app's data (the mount point).
  pub staging: PathBuf,
}

#[cfg(target_os = "macos")]
mod mac_rename {
  use std::ffi::CString;
  use std::os::raw::{c_char, c_int, c_uint};
  use std::os::unix::ffi::OsStrExt;
  use std::path::Path;

  extern "C" {
    fn renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int;
  }
  /// `RENAME_SWAP` (sys/stdio.h): exchange the two names atomically.
  const RENAME_SWAP: c_uint = 0x0000_0002;

  /// Exchanges `a` and `b` in one step (both must exist, on one volume),
  /// as the validator's macOS updater does: there is no moment without an
  /// app at either name.
  pub fn exchange(a: &Path, b: &Path) -> Result<(), String> {
    let ca = CString::new(a.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let cb = CString::new(b.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: two NUL-terminated paths that live across the call.
    let rc = unsafe { renamex_np(ca.as_ptr(), cb.as_ptr(), RENAME_SWAP) };
    if rc == 0 {
      Ok(())
    } else {
      Err(format!(
        "the apps couldn't be swapped ({})",
        std::io::Error::last_os_error()
      ))
    }
  }
}

#[cfg(any(target_os = "macos", test))]
const PREVIOUS: &str = ".6529 Desktop previous.app";

/// A replacement can have a different owner. The current app's owner
/// cannot tell us where its predecessor was saved.
#[cfg(any(target_os = "macos", test))]
fn recovery_slot(
  app: &Path,
  private: &Path,
  version: &str,
  mut verified: impl FnMut(&Path, &str) -> bool,
) -> Result<PathBuf, String> {
  let sibling = app.with_file_name(PREVIOUS);
  let private = private.join(PREVIOUS);
  if app == sibling || app == private {
    return Err("Open the installed copy of Desktop.".into());
  }
  match (
    verified(&private, version),
    sibling != private && verified(&sibling, version),
  ) {
    (true, false) => Ok(private),
    (false, true) => Ok(sibling),
    (false, false) => Err(format!(
      "Could not verify a saved copy of Desktop {version}."
    )),
    (true, true) => Err(format!(
      "Two saved copies match Desktop {version}. Reinstall Desktop manually."
    )),
  }
}

#[test]
fn a_mac_update_can_change_owners_without_losing_the_previous_app() {
  let live = Path::new("Applications/6529 Desktop.app");
  let apps = Path::new("work/apps");
  let sibling = live.with_file_name(PREVIOUS);
  let private = apps.join(PREVIOUS);
  let find = |saved: &Path, other: &str| {
    recovery_slot(live, apps, "1.0.0", |path, expected| {
      let got = if path == saved { "1.0.0" } else { other };
      got == expected
    })
  };
  assert_eq!(find(&sibling, "0.9.0").unwrap(), sibling);
  assert_eq!(find(&private, "0.9.0").unwrap(), private);
  assert!(find(&sibling, "1.0.0").is_err());
  assert!(recovery_slot(live, apps, "1.0.0", |_, _| false).is_err());
  assert!(recovery_slot(&sibling, apps, "1.0.0", |_, _| true).is_err());
}

#[cfg(target_os = "macos")]
impl MacSwap {
  const APP: &'static str = "6529 Desktop.app";

  fn installed() -> Result<PathBuf, String> {
    // After an exchange the running executable can be in the recovery slot.
    // Keep the path from startup until a new process takes over.
    static APP: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
    APP
      .get_or_init(|| {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        super::osverify::macos::bundle_of(&exe)
          .ok_or_else(|| "this program is not inside an app".into())
      })
      .clone()
  }

  /// Where the incoming and the kept copies live: the app's private
  /// staging folder (`<staging>/apps`) when it is on the app's volume, so
  /// nothing is left in the app's folder (a hidden copy in /Applications
  /// outlived the app when it was moved to the Trash, and LaunchServices
  /// could still open it for `core6529://` links); beside the app, hidden,
  /// only when the staging folder is on another volume (the exchange needs
  /// one volume) or the installed app belongs to another user (moving a
  /// folder to another parent needs write access to the folder itself;
  /// within its own folder only the folder's parent must be writable).
  fn holder(&self, app: &Path) -> PathBuf {
    use std::os::unix::fs::MetadataExt;
    let apps = self.staging.join("apps");
    let parent = app.parent().map(Path::to_path_buf).unwrap_or_default();
    let ours = std::fs::create_dir_all(&apps).is_ok()
      && match (
        std::fs::metadata(&apps),
        std::fs::metadata(&parent),
        std::fs::metadata(app),
      ) {
        (Ok(a), Ok(p), Ok(b)) => a.dev() == p.dev() && b.uid() == a.uid(),
        _ => false,
      };
    if ours {
      apps
    } else {
      parent
    }
  }

  fn recovery(
    &self,
    app: &Path,
    version: &str,
    check: impl Fn(&Path, &str) -> Result<(), String>,
  ) -> Result<PathBuf, String> {
    use std::os::unix::fs::MetadataExt;
    let volume = std::fs::metadata(app).map_err(|e| e.to_string())?.dev();
    recovery_slot(app, &self.staging.join("apps"), version, |p, expected| {
      std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && m.dev() == volume)
        && check(p, expected).is_ok()
    })
  }

  /// An app's CFBundleShortVersionString.
  fn version_of(app: &Path) -> Option<String> {
    let plist = app.join("Contents").join("Info.plist");
    let o = std::process::Command::new("/usr/bin/defaults")
      .args([
        "read".as_ref(),
        plist.as_os_str(),
        "CFBundleShortVersionString".as_ref(),
      ])
      .stdin(std::process::Stdio::null())
      .output()
      .ok()?;
    let v = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (o.status.success() && !v.is_empty()).then_some(v)
  }

  fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    let o = std::process::Command::new(program)
      .args(args)
      .stdin(std::process::Stdio::null())
      .output()
      .map_err(|e| format!("{program} couldn't run ({e})"))?;
    if o.status.success() {
      Ok(())
    } else {
      // hdiutil and ditto name paths under the user's home: not to the page.
      let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
      let said = super::osverify::without_paths(
        String::from_utf8_lossy(&o.stderr).trim(),
        &[],
        home.as_deref(),
      );
      Err(format!("{program} failed ({said})"))
    }
  }
}

#[cfg(target_os = "macos")]
impl Apply for MacSwap {
  fn verify_bundle(&self, version: &str) -> Result<(), String> {
    super::osverify::macos::check_app(&Self::installed()?, version)
  }

  fn can_install(&self) -> Result<(), String> {
    let app = Self::installed()?;
    let s = app.to_string_lossy();
    if s.contains("/AppTranslocation/") || s.starts_with("/Volumes/") {
      return Err(
        "6529 Desktop runs from its disk image or a temporary copy: move it to Applications to get updates by themselves"
          .into(),
      );
    }
    let parent = app.parent().ok_or("the app has no folder")?;
    let probe = parent.join(format!(".6529-desktop-write-{}", std::process::id()));
    std::fs::create_dir(&probe)
      .and_then(|_| std::fs::remove_dir(&probe))
      .map_err(|_| {
        // The folder's name only: its path can hold the user's name.
        format!(
          "6529 Desktop can't write to the {} folder, so it can't update itself",
          parent
            .file_name()
            .map_or_else(|| "app's".into(), |n| n.to_string_lossy())
        )
      })
  }

  /// Older builds could leave the last working app under the incoming name.
  fn repair(&self) -> Result<(), String> {
    use super::osverify::macos::check_app;
    let app = Self::installed()?;
    let holder = self.holder(&app);
    let incoming = holder.join(".6529 Desktop update.app");
    // A legacy copy must not replace an existing backup or create a
    // second match for the same release in the other folder.
    let previous = holder.join(PREVIOUS);
    if incoming.try_exists().map_err(|e| e.to_string())?
      && !previous.try_exists().map_err(|e| e.to_string())?
      && Self::version_of(&incoming).is_some_and(|v| {
        check_app(&incoming, &v).is_ok() && self.recovery(&app, &v, check_app).is_err()
      })
    {
      std::fs::rename(&incoming, &previous).map_err(|e| e.to_string())?;
    }
    Ok(())
  }

  fn install(
    &self,
    dmg: &Path,
    plan: &super::policy::Plan,
    _relaunch: bool,
    permitted: &mut dyn FnMut() -> bool,
  ) -> Result<(), String> {
    let version = plan.version.as_str();
    use super::osverify::macos::check_app;
    self.can_install()?;
    self.repair()?;
    let app = Self::installed()?;
    // This scratch path never holds a running or recovery app, even after
    // a crash. Older releases used the incoming path for both roles.
    let holder = self.holder(&app);
    let new = holder.join(".6529 Desktop copying.app");
    if new.try_exists().map_err(|e| e.to_string())? {
      std::fs::remove_dir_all(&new).map_err(|e| e.to_string())?;
    }
    // A previous attempt may have left another image mounted. Use a
    // private directory and detach only the image mounted by this call.
    let stamp = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .unwrap_or_default()
      .as_nanos();
    let mnt = self
      .staging
      .join(format!("mount-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&self.staging).map_err(|e| e.to_string())?;
    std::fs::create_dir(&mnt).map_err(|e| e.to_string())?;
    if let Err(error) = Self::run(
      "/usr/bin/hdiutil",
      &[
        "attach".as_ref(),
        "-nobrowse".as_ref(),
        "-readonly".as_ref(),
        "-noautoopen".as_ref(),
        "-mountpoint".as_ref(),
        mnt.as_os_str(),
        dmg.as_os_str(),
      ],
    ) {
      let _ = std::fs::remove_dir(&mnt);
      return Err(error);
    }
    let copied = (|| {
      let inside = mnt.join(Self::APP);
      check_app(&inside, version)?;
      Self::run("/usr/bin/ditto", &[inside.as_os_str(), new.as_os_str()])
    })();
    let prev = holder.join(PREVIOUS);
    stage_mac_copy(
      &mnt,
      &new,
      &prev,
      || Self::run("/usr/bin/hdiutil", &["detach".as_ref(), mnt.as_os_str()]),
      || {
        copied?;
        check_app(&new, version)?;
        self.verify_bundle(&plan.from)?;
        if !permitted() {
          return Err("Desktop paused the update".into());
        }
        Ok(())
      },
    )?;
    checked_swap(
      &app,
      &prev,
      version,
      &plan.from,
      mac_rename::exchange,
      check_app,
    )
  }

  fn go_back(
    &self,
    _installer: Option<&Path>,
    version: &str,
    _files: Option<Pair<'_>>,
  ) -> Result<(), String> {
    use super::osverify::macos::check_app;
    let app = Self::installed()?;
    let prev = self.recovery(&app, version, check_app)?;
    let old = Self::version_of(&app).ok_or("Could not read the installed version")?;
    checked_swap(&app, &prev, version, &old, mac_rename::exchange, check_app)?;
    let _ = std::fs::remove_dir_all(&prev);
    Ok(())
  }

  fn way_back_at_hand(
    &self,
    _installer: Option<&Path>,
    version: &str,
    _files: Option<Pair<'_>>,
  ) -> bool {
    Self::installed()
      .and_then(|app| self.recovery(&app, version, super::osverify::macos::check_app))
      .is_ok()
  }
}

#[cfg(any(target_os = "macos", test))]
fn stage_mac_copy(
  mount: &Path,
  new: &Path,
  prev: &Path,
  mut detach: impl FnMut() -> Result<(), String>,
  verify: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
  // The copy is independent of the read-only image. A busy volume is
  // a cleanup issue and must not use up an installation attempt.
  let detached = detach().or_else(|_| {
    std::thread::sleep(std::time::Duration::from_millis(250));
    detach()
  });
  if detached.is_ok() {
    let _ = std::fs::remove_dir(mount);
  } else {
    eprintln!("[updater] could not eject the update disk image");
  }

  // Put the checked replacement in the recovery slot before the exchange.
  // A crash after the swap leaves the old app at its permanent name.
  verify()
    .and_then(|_| {
      if prev.try_exists().map_err(|e| e.to_string())? {
        std::fs::remove_dir_all(prev).map_err(|e| e.to_string())?;
      }
      std::fs::rename(new, prev).map_err(|e| e.to_string())
    })
    .inspect_err(|_| {
      let _ = std::fs::remove_dir_all(new);
    })
}

#[test]
fn a_busy_mac_volume_does_not_reject_a_copy_or_skip_verification() {
  use std::fs;
  let root = std::env::temp_dir().join(format!("desktop-mac-stage-{}", std::process::id()));
  fs::create_dir(&root).unwrap();
  let mount = root.join("mount");
  let new = root.join("copying.app");
  let prev = root.join(PREVIOUS);
  fs::create_dir(&mount).unwrap();
  fs::create_dir(&new).unwrap();
  fs::write(new.join("version"), "first").unwrap();
  let mut attempts = 0;
  let mut checked = false;
  stage_mac_copy(
    &mount,
    &new,
    &prev,
    || {
      attempts += 1;
      Err("busy".into())
    },
    || {
      checked = true;
      Ok(())
    },
  )
  .unwrap();
  assert_eq!(attempts, 2);
  assert!(checked && mount.is_dir() && !new.exists());

  fs::create_dir(&new).unwrap();
  fs::write(new.join("version"), "second").unwrap();
  let mut attempts = 0;
  let error = stage_mac_copy(
    &mount,
    &new,
    &prev,
    || {
      attempts += 1;
      if attempts == 1 {
        Err("busy".into())
      } else {
        Ok(())
      }
    },
    || Err("installed bundle failed verification".into()),
  )
  .unwrap_err();
  assert_eq!(error, "installed bundle failed verification");
  assert_eq!(attempts, 2);
  assert!(!mount.exists() && !new.exists());
  assert_eq!(fs::read_to_string(prev.join("version")).unwrap(), "first");
  fs::remove_dir_all(root).unwrap();
}

#[cfg(any(target_os = "macos", test))]
fn checked_swap(
  app: &Path,
  other: &Path,
  target: &str,
  original: &str,
  mut exchange: impl FnMut(&Path, &Path) -> Result<(), String>,
  mut check: impl FnMut(&Path, &str) -> Result<(), String>,
) -> Result<(), String> {
  check(other, target)?;
  exchange(other, app)?;
  if let Err(error) = check(app, target) {
    // Both paths must survive even when restoration or verification fails.
    exchange(other, app).map_err(|e| format!("{error}. Could not restore Desktop ({e})"))?;
    check(app, original)
      .map_err(|e| format!("{error}. Could not verify the restored app ({e})"))?;
    return Err(error);
  }
  Ok(())
}

#[test]
fn a_failed_swap_checks_restoration_and_propagates_both_failures() {
  for fail_exchange in [false, true] {
    let mut swaps = 0;
    let mut verified = Vec::new();
    let result = checked_swap(
      Path::new("live"),
      Path::new("kept"),
      "new",
      "old",
      |_, _| {
        swaps += 1;
        if fail_exchange && swaps == 2 {
          Err("busy".into())
        } else {
          Ok(())
        }
      },
      |p, v| {
        verified.push(v.to_string());
        if p == Path::new("live") {
          Err("check failed".into())
        } else {
          Ok(())
        }
      },
    );
    let message = result.unwrap_err();
    assert_eq!(swaps, 2);
    if fail_exchange {
      assert!(message.contains("busy"));
      assert_eq!(verified, ["new", "new"]);
    } else {
      assert!(message.contains("verify the restored app"));
      assert_eq!(verified, ["new", "new", "old"]);
    }
  }
}

/// A platform with no installer applies nothing.
pub struct Unsupported;

impl Apply for Unsupported {
  fn can_install(&self) -> Result<(), String> {
    Err("this system has no automatic updates".into())
  }
  fn install(
    &self,
    _: &Path,
    _: &super::policy::Plan,
    _: bool,
    _: &mut dyn FnMut() -> bool,
  ) -> Result<(), String> {
    self.can_install()
  }
  fn go_back(&self, _: Option<&Path>, _: &str, _files: Option<Pair<'_>>) -> Result<(), String> {
    self.can_install()
  }
  fn way_back_at_hand(&self, _: Option<&Path>, _: &str, _files: Option<Pair<'_>>) -> bool {
    false
  }
}

#[cfg(all(target_os = "macos", test))]
#[path = "macos_qualification.rs"]
mod macos_qualification;
