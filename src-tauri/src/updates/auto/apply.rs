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
//   (`renamex_np` with `RENAME_SWAP`, as the validator); checked again; only
//   then is the old app kept for the way back. The copies live in the
//   app's private staging folder (same volume), never in Applications. Leftovers of an
//   install cut short are removed at the next start (`repair`). Not attempted when the app
//   runs from the disk image, from a translocated path, or from a folder
//   it can't write: the user is told to move it to Applications.

use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

pub trait Apply: Send + Sync {
  /// Whether this installed copy can update itself (where it runs from).
  fn can_install(&self) -> Result<(), String>;
  /// Installs `installer` (checked) as release `version`; `relaunch`
  /// starts the app again afterwards. On Windows the app must quit right
  /// after this returns Ok.
  fn install(&self, installer: &Path, version: &str, relaunch: bool) -> Result<(), String>;
  /// Puts release `version` back: on Windows from its checked installer
  /// `installer`; on macOS from the app kept by the last install.
  fn go_back(&self, installer: Option<&Path>, version: &str) -> Result<(), String>;
  /// Whether the way back to `version` is at hand.
  fn way_back_at_hand(&self, installer: Option<&Path>, version: &str) -> bool;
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

  fn install(&self, installer: &Path, _version: &str, relaunch: bool) -> Result<(), String> {
    Self::spawn(installer, relaunch)
  }

  fn go_back(&self, installer: Option<&Path>, _version: &str) -> Result<(), String> {
    let installer = installer.ok_or("the release before has no installer kept")?;
    Self::spawn(installer, true)
  }

  fn way_back_at_hand(&self, installer: Option<&Path>, _version: &str) -> bool {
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

#[cfg(target_os = "macos")]
impl MacSwap {
  const APP: &'static str = "6529 Desktop.app";

  fn installed() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    super::osverify::macos::bundle_of(&exe)
      .ok_or_else(|| "this program is not inside an app".into())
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

  /// The release before, kept for the way back.
  fn previous(&self, app: &Path) -> PathBuf {
    self.holder(app).join(".6529 Desktop previous.app")
  }

  /// The new app while it is copied and checked.
  fn incoming(&self, app: &Path) -> PathBuf {
    self.holder(app).join(".6529 Desktop update.app")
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

  /// Removes the incoming copies and a failed app from `dir`.
  fn sweep(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
      for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if (name.starts_with(".6529 Desktop update") || name == ".6529 Desktop failed.app")
          && name.ends_with(".app")
        {
          let _ = std::fs::remove_dir_all(e.path());
        }
      }
    }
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

  /// Removes what an install cut short left in the staging folder and
  /// beside the app: the incoming copy (old per-process names too), a
  /// failed app, and a disk image still attached at the mount point (seen
  /// in the macOS rehearsal after the app was killed while it was
  /// mounted). The kept previous app stays.
  fn repair(&self) -> Result<(), String> {
    let mnt = self.staging.join("mnt");
    if mnt.is_dir() {
      let _ = Self::run(
        "/usr/bin/hdiutil",
        &["detach".as_ref(), "-force".as_ref(), mnt.as_os_str()],
      );
    }
    let app = Self::installed()?;
    // Killed between the exchange and keeping the old app (seen in the
    // macOS rehearsal): the incoming name holds the old app. A complete,
    // valid 6529 app of another version becomes the kept previous app
    // (the way back) when none is kept; anything else is swept below.
    let incoming = self.incoming(&app);
    let previous = self.previous(&app);
    if incoming.is_dir() && !previous.exists() {
      let theirs = Self::version_of(&incoming);
      if theirs.as_deref().is_some_and(|v| {
        Self::version_of(&app).as_deref() != Some(v)
          && super::osverify::macos::check_app(&incoming, v).is_ok()
      }) {
        let _ = std::fs::rename(&incoming, &previous);
      }
    }
    Self::sweep(&self.staging.join("apps"));
    if let Some(parent) = app.parent() {
      Self::sweep(parent);
    }
    Ok(())
  }

  fn install(&self, dmg: &Path, version: &str, _relaunch: bool) -> Result<(), String> {
    use super::osverify::macos::check_app;
    self.can_install()?;
    let _ = self.repair();
    let app = Self::installed()?;
    let mnt = self.staging.join("mnt");
    let _ = Self::run(
      "/usr/bin/hdiutil",
      &["detach".as_ref(), "-force".as_ref(), mnt.as_os_str()],
    );
    std::fs::create_dir_all(&mnt).map_err(|e| e.to_string())?;
    Self::run(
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
    )?;
    let new = self.incoming(&app);
    let copied = (|| {
      let inside = mnt.join(Self::APP);
      check_app(&inside, version)?;
      let _ = std::fs::remove_dir_all(&new);
      Self::run("/usr/bin/ditto", &[inside.as_os_str(), new.as_os_str()])
    })();
    let _ = Self::run("/usr/bin/hdiutil", &["detach".as_ref(), mnt.as_os_str()]);
    if let Err(e) = copied.and_then(|_| check_app(&new, version)) {
      let _ = std::fs::remove_dir_all(&new);
      return Err(e);
    }
    // One atomic exchange: the new app at the app's name, the old one at
    // the incoming name.
    if let Err(e) = mac_rename::exchange(&new, &app) {
      let _ = std::fs::remove_dir_all(&new);
      return Err(e);
    }
    if let Err(e) = check_app(&app, version) {
      // Exchange back: the old app at its name again.
      let _ = mac_rename::exchange(&new, &app);
      let _ = std::fs::remove_dir_all(&new);
      return Err(e);
    }
    // Only now is the older kept copy dropped and the old app kept.
    let prev = self.previous(&app);
    let _ = std::fs::remove_dir_all(&prev);
    std::fs::rename(&new, &prev)
      .map_err(|e| format!("the old app couldn't be kept for going back ({e})"))?;
    Ok(())
  }

  fn go_back(&self, _installer: Option<&Path>, version: &str) -> Result<(), String> {
    use super::osverify::macos::check_app;
    let app = Self::installed()?;
    let prev = self.previous(&app);
    check_app(&prev, version)?;
    mac_rename::exchange(&prev, &app)?;
    // `prev` now holds the release that failed.
    let _ = std::fs::remove_dir_all(&prev);
    Ok(())
  }

  fn way_back_at_hand(&self, _installer: Option<&Path>, version: &str) -> bool {
    Self::installed()
      .map(|app| self.previous(&app))
      .is_ok_and(|p| super::osverify::macos::check_app(&p, version).is_ok())
  }
}

/// A platform with no installer applies nothing.
pub struct Unsupported;

impl Apply for Unsupported {
  fn can_install(&self) -> Result<(), String> {
    Err("this system has no automatic updates".into())
  }
  fn install(&self, _: &Path, _: &str, _: bool) -> Result<(), String> {
    self.can_install()
  }
  fn go_back(&self, _: Option<&Path>, _: &str) -> Result<(), String> {
    self.can_install()
  }
  fn way_back_at_hand(&self, _: Option<&Path>, _: &str) -> bool {
    false
  }
}
