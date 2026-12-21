//! The outer AppImage stays at the same path. The executable in its
//! mounted image is read only, and changes path on every launch.
use super::apply::{Apply, Pair};
use super::machine::Ready;
use super::policy::Plan;
use crate::updates::feed::ReleaseFile;
use std::path::{Path, PathBuf};
use updater_6529::{appimage, appimage::AppImage, Artifact};

pub fn running() -> Result<PathBuf, String> {
  appimage::running(Path::new("usr/bin/desktop-6529")).map_err(|e| e.to_string())
}

pub struct LinuxSwap(pub Result<PathBuf, String>);

fn record(f: &ReleaseFile) -> Artifact<'_> {
  Artifact {
    size: f.size,
    sha256: &f.sha256,
  }
}

impl LinuxSwap {
  fn path(&self) -> Result<&Path, String> {
    self.0.as_deref().map_err(Clone::clone)
  }

  fn open(&self) -> Result<AppImage, String> {
    AppImage::open(self.path()?).map_err(|e| e.to_string())
  }
}

impl Apply for LinuxSwap {
  fn can_install(&self) -> Result<(), String> {
    self.open().map(|_| ())
  }

  fn verify_source(&self, plan: &Plan) -> Result<(), String> {
    let current = plan
      .from_file
      .as_ref()
      .ok_or("The release list has no entry for this AppImage")?;
    let installed = AppImage::inspect(self.path()?).map_err(|e| e.to_string())?;
    if !record(current)
      .matches(installed)
      .map_err(|e| e.to_string())?
    {
      return Err("The running AppImage differs from the signed release list".into());
    }
    Ok(())
  }

  fn install(&self, installer: &Path, plan: &Plan, _relaunch: bool) -> Result<(), String> {
    let current = plan
      .from_file
      .as_ref()
      .ok_or("The release list has no entry for this AppImage")?;
    self
      .open()?
      .install(installer, record(current), record(&plan.file))
      .map_err(|e| e.to_string())
  }

  fn way_back_at_hand(&self, _: Option<&Path>, _: &str, files: Option<Pair<'_>>) -> bool {
    files.is_some_and(|(current, previous)| {
      self
        .open()
        .is_ok_and(|app| app.can_restore(current, previous))
    })
  }

  fn go_back(&self, _: Option<&Path>, _: &str, files: Option<Pair<'_>>) -> Result<(), String> {
    let (current, previous) = files.ok_or("The signed release list must name both AppImages")?;
    let app = self.open()?;
    app.restore(current, previous).map_err(|e| e.to_string())?;
    // A cleanup error must not turn a completed rollback into a failed restart.
    let _ = app.confirm(previous, current);
    Ok(())
  }

  fn confirmed(&self, sha256: &str, previous: &Ready) -> Result<(), String> {
    let app = self.open()?;
    let size = AppImage::inspect(self.path()?)
      .and_then(|f| f.metadata())
      .map_err(|e| e.to_string())?
      .len();
    app
      .confirm(
        Artifact { size, sha256 },
        Artifact {
          size: previous.size,
          sha256: &previous.sha256,
        },
      )
      .map_err(|e| e.to_string())
  }
}
