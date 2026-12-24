// OWNER: auto-update

use super::{still_matches, Ready};
use std::path::{Path, PathBuf};

/// Keep the Windows handles alive until the platform finishes starting NSIS.
/// Authenticode and the launcher both read the file by name.
pub(super) struct Installer {
  path: PathBuf,
  #[cfg(windows)]
  _handles: Vec<std::fs::File>,
}

impl Installer {
  pub(super) fn open(dir: PathBuf, ready: &Ready) -> Result<Self, String> {
    let path = dir.join(&ready.name);
    #[cfg(windows)]
    let handles =
      hold_path(&path).map_err(|_| "Windows couldn't lock the installer for reading")?;
    if !still_matches(&path, ready.size, &ready.sha256) {
      return Err("the download changed since it was checked".into());
    }
    Ok(Self {
      path,
      #[cfg(windows)]
      _handles: handles,
    })
  }

  pub(super) fn path(&self) -> &Path {
    &self.path
  }
}

#[cfg(windows)]
fn hold_path(path: &Path) -> std::io::Result<Vec<std::fs::File>> {
  use std::fs::OpenOptions;
  use std::io::ErrorKind;
  use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
  use std::path::Component;

  const FILE_SHARE_READ: u32 = 1;
  const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
  const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
  const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

  if !path.is_absolute()
    || path.file_name().is_none()
    || path.components().any(|c| c == Component::ParentDir)
  {
    return Err(ErrorKind::InvalidInput.into());
  }

  // Start just below the volume root. Hold each directory before opening
  // the next component so the name stays bound to the file we check.
  let parts: Vec<_> = path.ancestors().collect();
  let mut handles = Vec::new();
  for part in parts.into_iter().rev().skip(1) {
    let directory = part != path;
    let flags = if directory {
      FILE_FLAG_BACKUP_SEMANTICS
    } else {
      0
    };
    let handle = OpenOptions::new()
      .read(true)
      .share_mode(FILE_SHARE_READ)
      .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | flags)
      .open(part)?;
    let metadata = handle.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
      || metadata.is_dir() != directory
      || (!directory && !metadata.is_file())
    {
      return Err(ErrorKind::InvalidData.into());
    }
    handles.push(handle);
  }
  Ok(handles)
}
