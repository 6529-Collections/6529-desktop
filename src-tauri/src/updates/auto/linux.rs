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

  fn installation_id(&self) -> Option<String> {
    use sha2::{Digest, Sha256};
    Some(format!(
      "{:x}",
      Sha256::digest(self.path().ok()?.as_os_str().as_encoded_bytes())
    ))
  }

  fn verify_source(&self, plan: &Plan) -> Result<(), String> {
    let current = plan
      .from_file
      .as_ref()
      .ok_or("The release list has no entry for this AppImage. Download the update manually")?;
    self.verify_running(&Ready::of(&plan.from, current))
  }

  fn verify_running(&self, current: &Ready) -> Result<(), String> {
    let installed = AppImage::inspect(self.path()?).map_err(|e| e.to_string())?;
    if !current
      .artifact()
      .matches(installed)
      .map_err(|e| e.to_string())?
    {
      return Err(
        "This AppImage differs from the signed release list. Download the update manually".into(),
      );
    }
    Ok(())
  }

  fn install(
    &self,
    installer: &Path,
    plan: &Plan,
    _relaunch: bool,
    permitted: &mut dyn FnMut() -> bool,
  ) -> Result<(), String> {
    let current = plan
      .from_file
      .as_ref()
      .ok_or("The release list has no entry for this AppImage")?;
    self
      .open()?
      .install_if(installer, record(current), record(&plan.file), permitted)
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
    self
      .open()?
      .restore(current, previous)
      .map_err(|e| e.to_string())
  }

  fn confirmed(&self, (current, previous): Pair<'_>) -> Result<(), String> {
    self
      .open()?
      .confirm(current, previous)
      .map_err(|e| e.to_string())
  }
}
