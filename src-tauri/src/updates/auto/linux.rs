//! The outer AppImage stays at the same path. The executable in its
//! mounted image is read only, and changes path on every launch.
use super::apply::{Apply, Pair};
use super::machine::Ready;
use super::policy::Plan;
use crate::updates::feed::ReleaseFile;
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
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

// Keep one result per role for the page. Each query still opens and checks
// the file. Only an unchanged file and release record can reuse a digest.
#[derive(PartialEq, Eq)]
struct StatusKey {
  path: PathBuf,
  record: Ready,
  device: u64,
  inode: u64,
  size: u64,
  modified: (i64, i64),
  changed: (i64, i64),
}

type StatusCache = Mutex<Option<(StatusKey, bool)>>;

fn matches_for_status(
  cache: &StatusCache,
  path: &Path,
  file: &File,
  record: &Ready,
) -> io::Result<bool> {
  let key = || -> io::Result<StatusKey> {
    let m = file.metadata()?;
    Ok(StatusKey {
      path: path.into(),
      record: record.clone(),
      device: m.dev(),
      inode: m.ino(),
      size: m.len(),
      modified: (m.mtime(), m.mtime_nsec()),
      changed: (m.ctime(), m.ctime_nsec()),
    })
  };
  let mut last = cache.lock().unwrap_or_else(|e| e.into_inner());
  let before = key()?;
  if let Some((_, valid)) = last.as_ref().filter(|(old, _)| old == &before) {
    return Ok(*valid);
  }
  let valid = record.artifact().matches(file)?;
  if key()? != before {
    return Ok(false);
  }
  *last = Some((before, valid));
  Ok(valid)
}

fn source(plan: &Plan) -> Result<Ready, String> {
  let current = plan
    .from_file
    .as_ref()
    .ok_or("The release list has no entry for this AppImage. Download the update manually")?;
  Ok(Ready::of(&plan.from, current))
}

fn require_match(result: io::Result<bool>) -> Result<(), String> {
  if !result.map_err(|e| e.to_string())? {
    return Err(
      "This AppImage differs from the signed release list. Download the update manually".into(),
    );
  }
  Ok(())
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
    self.verify_running(&source(plan)?)
  }

  fn verify_running(&self, current: &Ready) -> Result<(), String> {
    let installed = AppImage::inspect(self.path()?).map_err(|e| e.to_string())?;
    require_match(current.artifact().matches(installed))
  }

  fn source_status(&self, plan: &Plan) -> Result<(), String> {
    static LAST: StatusCache = Mutex::new(None);
    let current = source(plan)?;
    let path = self.path()?;
    let file = AppImage::inspect(path).map_err(|e| e.to_string())?;
    require_match(matches_for_status(&LAST, path, &file, &current))
  }

  fn download_status(&self, path: &Path, ready: &Ready) -> bool {
    static LAST: StatusCache = Mutex::new(None);
    appimage::download(path)
      .and_then(|file| matches_for_status(&LAST, path, &file, ready))
      .unwrap_or(false)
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

#[test]
fn status_reuses_only_an_unchanged_file_and_release_record() {
  use std::io::Seek;

  let cache = Mutex::new(None);
  let dir = std::env::temp_dir().join(format!("appimage-status-{}", std::process::id()));
  std::fs::create_dir_all(&dir).unwrap();
  let path = dir.join("Desktop.AppImage");
  let bytes = b"first";
  std::fs::write(&path, bytes).unwrap();
  let (size, sha256) = updater_6529::measure(&bytes[..]).unwrap();
  let record = Ready {
    version: "1.0.0".into(),
    name: "Desktop.AppImage".into(),
    size,
    sha256,
  };
  let check = |file: &File, entry: &Ready| matches_for_status(&cache, &path, file, entry).unwrap();
  let file = File::open(&path).unwrap();
  assert!(check(&file, &record));
  let mut reopened = File::open(&path).unwrap();
  assert!(check(&reopened, &record));
  assert_eq!(reopened.stream_position().unwrap(), 0);

  let modified = file.metadata().unwrap().modified().unwrap();
  let mut different = record.clone();
  different.sha256 = "0".repeat(64);
  assert!(!check(&reopened, &different));
  assert!(check(&File::open(&path).unwrap(), &record));

  // A different inode with the same path, length and modification time.
  let replacement = dir.join("replacement");
  std::fs::write(&replacement, b"other").unwrap();
  File::open(&replacement)
    .unwrap()
    .set_modified(modified)
    .unwrap();
  std::fs::rename(&replacement, &path).unwrap();
  assert!(!check(&File::open(&path).unwrap(), &record));

  // An in-place rewrite must also invalidate the mismatch.
  std::fs::write(&path, bytes).unwrap();
  File::open(&path)
    .unwrap()
    .set_modified(modified - std::time::Duration::from_secs(1))
    .unwrap();
  assert!(check(&File::open(&path).unwrap(), &record));
  std::fs::remove_dir_all(&dir).unwrap();
}
