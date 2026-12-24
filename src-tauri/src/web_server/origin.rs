//! Keep the local origin across restarts. Only a new installation may pick
//! another port. The old file remains readable by earlier Desktop releases.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

pub const PREFERRED_PORT: u16 = 6529;
pub const FALLBACK_PORTS: std::ops::RangeInclusive<u16> = 3000..=8000;
const PORT_FILE: &str = "web-port";
const PIN_FILE: &str = "web-port.v1";
const STAGING_PREFIX: &str = ".web-port.tmp-";
pub(crate) const ERROR_DATA_DIR: &str = "startup-error";

pub(super) const UNREADABLE: &str = "6529 Desktop can't read its settings. Nothing has been deleted. Restart your computer, then open 6529 Desktop again.";
const MISSING: &str = "A 6529 Desktop setting is missing, so it stopped to protect your chats. Don't uninstall 6529 Desktop or delete its files. Send the logs below to the 6529 team.";
const INVALID: &str = "A 6529 Desktop setting is damaged, so it stopped to protect your chats. Don't uninstall 6529 Desktop or delete its files. Send the logs below to the 6529 team.";
const DISK_FULL: &str = "6529 Desktop can't save its settings. Check that your disk isn't full, then open 6529 Desktop again.";
const SAVE_PREFIX: &str = "6529 Desktop can't save its settings in ";
const SAVE_ADVICE: &str =
  ". Check that you can write to that folder, then open 6529 Desktop again.";
const NO_PORT: &str = "No connection is free for 6529 Desktop to start on. Restart your computer, then open 6529 Desktop again.";

fn write_error(folder: &Path, error: io::Error) -> String {
  #[cfg(windows)]
  let full = {
    use windows_sys::Win32::Foundation::{ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL};
    matches!(
      error.raw_os_error().map(|code| code as u32),
      Some(ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL)
    )
  };
  #[cfg(unix)]
  let full = error.raw_os_error() == Some(libc::ENOSPC);
  if full {
    DISK_FULL.into()
  } else {
    format!("{SAVE_PREFIX}{}{SAVE_ADVICE}", folder.display())
  }
}

pub(super) fn busy(port: u16) -> String {
  format!(
    "Another program is using the connection 6529 Desktop needs (port {port}). Nothing has been deleted. Close that program or restart your computer, then open 6529 Desktop again."
  )
}

fn reserved(port: u16) -> String {
  format!("Your computer won't let 6529 Desktop use port {port}. Restart your computer, then open 6529 Desktop again.")
}

pub(super) fn unavailable(port: u16, kind: io::ErrorKind, log: impl Fn(&str)) -> String {
  log(&format!("cannot bind local port {port}: {kind:?}"));
  if kind == io::ErrorKind::AddrInUse {
    busy(port)
  } else {
    reserved(port)
  }
}

// Keep diagnostic text in the host log. Only fixed page names cross into the webview.
pub(crate) fn error_page(port: Option<u16>, reason: &str) -> &'static str {
  match reason {
    UNREADABLE => return "error.html?unreadable",
    MISSING => return "error.html?missing",
    INVALID => return "error.html?invalid",
    DISK_FULL => return "error.html?disk-full",
    NO_PORT => return "error.html?no-port",
    _ => {}
  }
  if reason
    .strip_prefix(SAVE_PREFIX)
    .and_then(|s| s.strip_suffix(SAVE_ADVICE))
    .is_some_and(|folder| !folder.is_empty())
  {
    return "error.html?save";
  }
  // Before setup finishes, the saved port is available only in the diagnostic.
  // Match the entire instruction for that port before selecting the page.
  let port = port.or_else(|| {
    let (_, number) = reason.split_once("port ")?;
    number.split(['.', ')']).next()?.parse().ok()
  });
  if let Some(port) = port.filter(|p| FALLBACK_PORTS.contains(p)) {
    if reason == busy(port) {
      return "error.html?busy";
    }
    if reason == reserved(port) {
      return "error.html?reserved";
    }
  }
  "error.html"
}

fn read_port(path: &Path) -> Result<Option<u16>, &'static str> {
  match fs::symlink_metadata(path) {
    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
    Err(_) => return Err(UNREADABLE),
    Ok(info) if !info.is_file() || info.len() > 16 => return Err(INVALID),
    Ok(_) => {}
  }
  let mut raw = Vec::new();
  File::open(path)
    .and_then(|f| f.take(17).read_to_end(&mut raw))
    .map_err(|_| UNREADABLE)?;
  let text = std::str::from_utf8(&raw).map_err(|_| INVALID)?;
  // Earlier releases could leave a newline in web-port. The v1 pin has
  // always been exactly the decimal digits.
  let text = if path.ends_with(PORT_FILE) {
    text.trim()
  } else {
    text
  };
  let port = text.parse::<u16>().map_err(|_| INVALID)?;
  if raw.len() > 16 || !FALLBACK_PORTS.contains(&port) || text != port.to_string() {
    return Err(INVALID);
  }
  Ok(Some(port))
}

// A failed write or sync must never leave a partial record at its final name.
// Stage in the same directory so both link and rename are atomic.
fn stage(path: &Path, port: u16, publish: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
  let temp = path.with_file_name(format!("{STAGING_PREFIX}{:016x}", super::seed()));
  let mut file = OpenOptions::new()
    .create_new(true)
    .write(true)
    .open(&temp)?;
  let result = (|| {
    file.write_all(port.to_string().as_bytes())?;
    file.sync_all()?;
    drop(file);
    publish(&temp)
  })();
  let _ = fs::remove_file(temp);
  result?;
  // Persist the new directory entry on Unix. Some removable and network
  // volumes cannot fsync a directory. Windows has no portable directory sync.
  #[cfg(unix)]
  if let Some(dir) = path.parent() {
    if let Err(e) = File::open(dir).and_then(|f| f.sync_all()) {
      if e.kind() != io::ErrorKind::Unsupported && e.raw_os_error() != Some(libc::EINVAL) {
        return Err(e);
      }
    }
  }
  Ok(())
}

// std::fs::rename can replace an existing destination, including on Windows.
// If the filesystem cannot link, use an exclusive rename of the synced file.
#[cfg(windows)]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
  use std::os::windows::ffi::OsStrExt;

  #[link(name = "kernel32")]
  unsafe extern "system" {
    fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
  }

  fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
    if units.contains(&0) {
      return Err(io::ErrorKind::InvalidInput.into());
    }
    units.push(0);
    Ok(units)
  }
  let from = wide(from)?;
  let to = wide(to)?;
  // SAFETY: both strings remain live and NUL-terminated for the call.
  // Request write-through without permitting replacement or cross-volume copies.
  const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
  if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
    return Err(io::Error::last_os_error());
  }
  Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
  use std::ffi::CString;
  use std::os::unix::ffi::OsStrExt;

  let from = CString::new(from.as_os_str().as_bytes())?;
  let to = CString::new(to.as_os_str().as_bytes())?;
  // SAFETY: these C strings live through the call. The exclusive flags
  // make the destination check and the move a single filesystem operation.
  let result = unsafe {
    #[cfg(target_os = "linux")]
    {
      libc::renameat2(
        libc::AT_FDCWD,
        from.as_ptr(),
        libc::AT_FDCWD,
        to.as_ptr(),
        libc::RENAME_NOREPLACE,
      )
    }
    #[cfg(target_os = "macos")]
    {
      libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL)
    }
  };
  if result != 0 {
    return Err(io::Error::last_os_error());
  }
  Ok(())
}

fn link_unsupported(error: &io::Error) -> bool {
  if error.kind() == io::ErrorKind::Unsupported {
    return true;
  }
  #[cfg(windows)]
  {
    use windows_sys::Win32::Foundation::{
      ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED,
    };
    matches!(
      error.raw_os_error().map(|code| code as u32),
      Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED | ERROR_CALL_NOT_IMPLEMENTED)
    )
  }
  #[cfg(unix)]
  {
    // Linux link(2) also returns EPERM for filesystems without hard links.
    let code = error.raw_os_error();
    code == Some(libc::ENOTSUP)
      || code == Some(libc::EOPNOTSUPP)
      || code == Some(libc::ENOSYS)
      || (cfg!(target_os = "linux") && code == Some(libc::EPERM))
  }
}

type Link = fn(&Path, &Path) -> io::Result<()>;

fn hard_link(from: &Path, to: &Path) -> io::Result<()> {
  fs::hard_link(from, to)
}

fn publish_new(tmp: &Path, path: &Path, link: Link) -> io::Result<()> {
  match link(tmp, path) {
    Err(error) if link_unsupported(&error) => rename_new(tmp, path),
    result => result,
  }
}

fn remember(path: &Path, port: u16, link: Link) -> io::Result<()> {
  stage(path, port, |tmp| publish_new(tmp, path, link))
}

fn is_empty_file(path: &Path) -> bool {
  fs::symlink_metadata(path).is_ok_and(|info| info.is_file() && info.len() == 0)
}

fn recover_empty_pin(path: &Path, port: u16, link: Link) -> io::Result<()> {
  stage(path, port, |tmp| {
    // Only a failed first start can take this path. Serialize retries on
    // the empty file and recheck the name after acquiring the lock.
    let empty = OpenOptions::new().write(true).open(path)?;
    empty.try_lock()?;
    if !is_empty_file(path) {
      return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::remove_file(path)?;
    drop(empty);
    publish_new(tmp, path, link)
  })
}

fn has_data(dir: &Path, ignore_empty_pin: bool) -> io::Result<bool> {
  let entries = match fs::read_dir(dir) {
    Ok(entries) => entries,
    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
    Err(e) => return Err(e),
  };
  for entry in entries {
    // Logging and the updater run before the first window opens. Count all
    // other app state, including WebView2 and WebKitGTK, without reading it.
    let entry = entry?;
    let name = entry.file_name();
    match name.to_str() {
      Some("logs" | "update" | ".DS_Store" | "desktop.ini") => continue,
      Some(ERROR_DATA_DIR) if entry.file_type()?.is_dir() => continue,
      Some(PIN_FILE) if ignore_empty_pin && is_empty_file(&entry.path()) => continue,
      Some(name)
        if name
          .strip_prefix(STAGING_PREFIX)
          .is_some_and(|id| id.len() == 16 && id.bytes().all(|c| c.is_ascii_hexdigit()))
          && entry.file_type()?.is_file() =>
      {
        continue
      }
      _ => return Ok(true),
    }
  }
  Ok(false)
}

pub(super) fn resolve(
  data: &Path,
  local: &Path,
  webkit: Option<&Path>,
  seed: u64,
  is_free: impl Fn(u16) -> Result<(), io::ErrorKind>,
  log: impl Fn(&str),
) -> Result<u16, String> {
  resolve_with_link(data, local, webkit, seed, is_free, log, hard_link)
}

fn resolve_with_link(
  data: &Path,
  local: &Path,
  webkit: Option<&Path>,
  seed: u64,
  is_free: impl Fn(u16) -> Result<(), io::ErrorKind>,
  log: impl Fn(&str),
  link: Link,
) -> Result<u16, String> {
  let save_failed = |error| write_error(data, error);
  fs::create_dir_all(data).map_err(save_failed)?;
  let legacy = data.join(PORT_FILE);
  let pin = data.join(PIN_FILE);
  let old = read_port(&legacy)?;
  let empty_pin = old.is_none() && is_empty_file(&pin);
  let saved = if empty_pin { None } else { read_port(&pin)? };
  let port = if let Some(port) = saved.or(old) {
    is_free(port).map_err(|kind| unavailable(port, kind, &log))?;
    port
  } else {
    let prior = has_data(data, empty_pin).map_err(|_| UNREADABLE)?
      || (local != data && has_data(local, false).map_err(|_| UNREADABLE)?)
      || webkit
        .map(Path::try_exists)
        .transpose()
        .map_err(|_| UNREADABLE)?
        .unwrap_or(false);
    if prior {
      return Err(if empty_pin { INVALID } else { MISSING }.into());
    }
    let mut last_failure = None;
    pick_port(None, seed, |port| match is_free(port) {
      Ok(()) => true,
      Err(kind) => {
        last_failure = Some((port, kind));
        false
      }
    })
    .ok_or_else(|| {
      if let Some((port, kind)) = last_failure {
        log(&format!(
          "no free port, last bind failed on port {port}: {kind:?}"
        ));
      }
      NO_PORT
    })?
  };
  if empty_pin {
    recover_empty_pin(&pin, port, link).map_err(save_failed)?;
  } else if saved.is_none() {
    remember(&pin, port, link).map_err(save_failed)?;
  }
  match old {
    None => remember(&legacy, port, link).map_err(save_failed)?,
    Some(previous) if previous != port => {
      // Older versions could move web-port. Only repair a still-valid
      // legacy record from the immutable pin, never the reverse.
      stage(&legacy, port, |tmp| {
        if read_port(&legacy) != Ok(Some(previous)) || read_port(&pin) != Ok(Some(port)) {
          return Err(io::ErrorKind::InvalidData.into());
        }
        fs::rename(tmp, &legacy)
      })
      .map_err(save_failed)?;
    }
    _ => {}
  }
  Ok(port)
}

/// Probe just the saved port, or choose a free port on the first run.
pub fn pick_port(
  remembered: Option<u16>,
  seed: u64,
  mut is_free: impl FnMut(u16) -> bool,
) -> Option<u16> {
  if let Some(port) = remembered {
    return (FALLBACK_PORTS.contains(&port) && is_free(port)).then_some(port);
  }
  let span = u64::from(FALLBACK_PORTS.end() - FALLBACK_PORTS.start()) + 1;
  let mut x = seed | 1;
  let random = (0..200).map(move |_| {
    // xorshift64
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    FALLBACK_PORTS.start() + (x % span) as u16
  });
  std::iter::once(PREFERRED_PORT)
    .chain(random)
    .chain(FALLBACK_PORTS)
    .find(|&p| is_free(p))
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::sync::atomic::{AtomicUsize, Ordering};

  fn with_dirs(test: impl FnOnce(&Path, &Path)) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("desktop-origin-{}-{id}", super::super::seed()));
    fs::create_dir(&dir).unwrap();
    let data = dir.join("data");
    fs::create_dir(&data).unwrap();
    test(&data, &dir.join("local"));
    fs::remove_dir_all(dir).unwrap();
  }

  fn with_probe(
    data: &Path,
    local: &Path,
    webkit: Option<&Path>,
    seed: u64,
    is_free: impl Fn(u16) -> bool,
  ) -> Result<u16, String> {
    resolve(
      data,
      local,
      webkit,
      seed,
      |port| is_free(port).then_some(()).ok_or(io::ErrorKind::AddrInUse),
      |_| {},
    )
  }

  #[test]
  fn no_hard_links_still_publishes_both_records_even_after_a_failed_first_start() {
    for empty in [false, true] {
      with_dirs(|data, local| {
        if empty {
          fs::write(data.join(PIN_FILE), []).unwrap();
        }
        let port = resolve_with_link(
          data,
          local,
          None,
          1,
          |_| Ok(()),
          |_| {},
          |tmp, _| {
            assert_eq!(fs::read_to_string(tmp).unwrap(), PREFERRED_PORT.to_string());
            #[cfg(windows)]
            let code = windows_sys::Win32::Foundation::ERROR_INVALID_FUNCTION as i32;
            #[cfg(unix)]
            let code = libc::EOPNOTSUPP;
            Err(io::Error::from_raw_os_error(code))
          },
        )
        .unwrap();
        assert_eq!(port, PREFERRED_PORT);
        for name in [PIN_FILE, PORT_FILE] {
          let path = data.join(name);
          assert_eq!(read_port(&path).unwrap(), Some(port));
          assert!(remember(&path, 4321, |_, _| Err(io::ErrorKind::Unsupported.into())).is_err());
          assert_eq!(read_port(&path).unwrap(), Some(port));
        }
        assert_eq!(fs::read_dir(data).unwrap().count(), 2);
      });
    }
  }

  #[test]
  fn exclusive_rename_preserves_a_competing_record_even_during_empty_pin_recovery() {
    fn competing_writer(_: &Path, dest: &Path) -> io::Result<()> {
      assert!(!dest.exists());
      fs::write(dest, "4321")?;
      Err(io::ErrorKind::Unsupported.into())
    }
    with_dirs(|data, _| {
      let pin = data.join(PIN_FILE);
      fs::write(&pin, []).unwrap();
      assert!(recover_empty_pin(&pin, PREFERRED_PORT, competing_writer).is_err());
      assert_eq!(fs::read(&pin).unwrap(), b"4321");
      let legacy = data.join(PORT_FILE);
      assert!(remember(&legacy, PREFERRED_PORT, competing_writer).is_err());
      assert_eq!(fs::read(&legacy).unwrap(), b"4321");
      assert_eq!(fs::read_dir(data).unwrap().count(), 2);
    });
  }

  #[test]
  fn only_disk_full_uses_the_space_message_and_other_errors_do_not_retry() {
    #[cfg(windows)]
    let full_codes = {
      use windows_sys::Win32::Foundation::{ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL};
      [ERROR_DISK_FULL as i32, ERROR_HANDLE_DISK_FULL as i32]
    };
    #[cfg(unix)]
    let full_codes = [libc::ENOSPC];
    with_dirs(|data, local| {
      for code in full_codes {
        assert_eq!(
          write_error(data, io::Error::from_raw_os_error(code)),
          DISK_FULL
        );
      }
      let result = resolve_with_link(
        data,
        local,
        None,
        1,
        |_| Ok(()),
        |_| {},
        |_, _| Err(io::ErrorKind::PermissionDenied.into()),
      );
      let message = result.unwrap_err();
      assert_eq!(message, format!("6529 Desktop can't save its settings in {}. Check that you can write to that folder, then open 6529 Desktop again.", data.display()));
      assert_eq!(error_page(None, &message), "error.html?save");
      assert_eq!(
        error_page(Some(PREFERRED_PORT), &format!("{message} unrelated")),
        "error.html"
      );
      assert_eq!(fs::read_dir(data).unwrap().count(), 0);
    });
  }

  #[test]
  fn fresh_install_chooses_once_and_can_restore_either_record() {
    with_dirs(|data, local| {
      fs::create_dir_all(local.join("logs")).unwrap();
      fs::create_dir_all(data.join("update")).unwrap();
      fs::write(local.join("logs/web-server.log"), "").unwrap();
      fs::write(data.join("update/auto.json"), "{}").unwrap();
      let port = with_probe(data, local, None, 1, |p| p != PREFERRED_PORT).unwrap();
      assert_ne!(port, PREFERRED_PORT);
      for name in [PORT_FILE, PIN_FILE] {
        let record = data.join(name);
        fs::remove_file(&record).unwrap();
        assert_eq!(with_probe(data, local, None, 2, |_| true).unwrap(), port);
        assert_eq!(read_port(&record).unwrap(), Some(port));
      }
    });
  }

  #[test]
  fn failed_first_write_can_retry_only_without_user_data() {
    with_dirs(|data, local| {
      let pin = data.join(PIN_FILE);
      fs::write(&pin, []).unwrap();
      fs::create_dir_all(local.join("EBWebView")).unwrap();
      assert_eq!(
        with_probe(data, local, None, 1, |_| panic!()).unwrap_err(),
        INVALID
      );
      assert!(is_empty_file(&pin));
      fs::remove_dir(local.join("EBWebView")).unwrap();
      assert_eq!(
        with_probe(data, local, None, 1, |_| true).unwrap(),
        PREFERRED_PORT
      );
      assert_eq!(read_port(&pin).unwrap(), Some(PREFERRED_PORT));
      assert_eq!(
        read_port(&data.join(PORT_FILE)).unwrap(),
        Some(PREFERRED_PORT)
      );
    });
  }

  #[test]
  fn only_the_startup_error_window_can_leave_a_webview_on_first_run() {
    with_dirs(|data, local| {
      fs::create_dir_all(local.join(ERROR_DATA_DIR).join("EBWebView")).unwrap();
      assert_eq!(
        with_probe(data, local, None, 1, |_| true).unwrap(),
        PREFERRED_PORT
      );
    });
  }

  #[test]
  fn interrupted_writes_never_publish_or_replace_partial_records() {
    with_dirs(|data, local| {
      for name in [PIN_FILE, PORT_FILE] {
        let path = data.join(name);
        let result = stage(&path, 4321, |tmp| {
          assert!(!path.exists());
          assert_eq!(fs::read(tmp).unwrap(), b"4321");
          Err(io::ErrorKind::Interrupted.into())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read_dir(data).unwrap().count(), 0);
      }
      // A process that died before cleanup may leave a staged file.
      fs::write(data.join(".web-port.tmp-0123456789abcdef"), "4").unwrap();
      assert_eq!(
        with_probe(data, local, None, 1, |_| true).unwrap(),
        PREFERRED_PORT
      );
      for name in [PIN_FILE, PORT_FILE] {
        let path = data.join(name);
        assert!(remember(&path, 4321, hard_link).is_err());
        assert_eq!(read_port(&path).unwrap(), Some(PREFERRED_PORT));
      }
    });
  }

  #[test]
  fn concurrent_first_start_cannot_overwrite_a_new_pin_during_empty_recovery() {
    with_dirs(|data, local| {
      let pin = data.join(PIN_FILE);
      fs::write(&pin, []).unwrap();
      let result = with_probe(data, local, None, 1, |_| {
        fs::write(&pin, "4321").unwrap();
        true
      });
      assert_eq!(
        result.unwrap_err(),
        write_error(data, io::ErrorKind::AlreadyExists.into())
      );
      assert_eq!(fs::read(&pin).unwrap(), b"4321");
      assert!(!data.join(PORT_FILE).exists());
    });
  }

  #[test]
  fn nonempty_damage_or_a_zero_byte_pin_with_legacy_data_is_never_repaired() {
    with_dirs(|data, local| {
      let pin = data.join(PIN_FILE);
      for bad in [
        " ", "\t\n", "4321\n", " 4321", "0", "42", "8001", "04321", "bad",
      ] {
        fs::write(&pin, bad).unwrap();
        assert_eq!(
          with_probe(data, local, None, 1, |_| panic!()).unwrap_err(),
          INVALID
        );
        assert_eq!(fs::read_to_string(&pin).unwrap(), bad);
      }
      fs::write(&pin, []).unwrap();
      fs::write(data.join(PORT_FILE), "4321").unwrap();
      assert_eq!(
        with_probe(data, local, None, 1, |_| panic!()).unwrap_err(),
        INVALID
      );
      assert!(is_empty_file(&pin));
    });
  }

  #[test]
  fn valid_pin_repairs_a_different_valid_legacy_port() {
    with_dirs(|data, local| {
      let pin = data.join(PIN_FILE);
      let legacy = data.join(PORT_FILE);
      fs::write(&pin, "4321").unwrap();
      fs::write(&legacy, "5555").unwrap();
      let port = with_probe(data, local, None, 1, |p| {
        assert_eq!(p, 4321);
        true
      })
      .unwrap();
      assert_eq!(port, 4321);
      assert_eq!(fs::read(&pin).unwrap(), b"4321");
      assert_eq!(fs::read(&legacy).unwrap(), b"4321");
    });
  }

  #[test]
  fn reserved_port_names_the_bind_error_in_the_log_only() {
    with_dirs(|data, local| {
      fs::write(data.join(PIN_FILE), "4321").unwrap();
      let line = std::cell::RefCell::new(String::new());
      let reason = resolve(
        data,
        local,
        None,
        1,
        |port| {
          assert_eq!(port, 4321);
          Err(io::ErrorKind::PermissionDenied)
        },
        |s| line.borrow_mut().push_str(s),
      )
      .unwrap_err();
      assert_eq!(reason, "Your computer won't let 6529 Desktop use port 4321. Restart your computer, then open 6529 Desktop again.");
      assert!(line.borrow().contains("PermissionDenied") && line.borrow().contains("4321"));
      assert!(!data.join(PORT_FILE).exists());
    });
  }

  #[test]
  fn only_exact_origin_messages_hide_the_general_startup_advice() {
    for (reason, page) in [
      (UNREADABLE, "error.html?unreadable"),
      (MISSING, "error.html?missing"),
      (INVALID, "error.html?invalid"),
      (DISK_FULL, "error.html?disk-full"),
      (NO_PORT, "error.html?no-port"),
      (busy(4321).as_str(), "error.html?busy"),
      (reserved(4321).as_str(), "error.html?reserved"),
    ] {
      for port in [None, Some(4321)] {
        assert_eq!(error_page(port, reason), page);
        let longer = format!("{reason} additional detail");
        let wrapped = format!("web server: {reason}");
        assert_eq!(error_page(port, &longer), "error.html");
        assert_eq!(error_page(port, &wrapped), "error.html");
      }
    }
    assert_eq!(error_page(Some(4321), &busy(4322)), "error.html");
    assert_eq!(error_page(Some(4321), "port 4321"), "error.html");
    let reason = "the web server stopped working";
    assert_eq!(error_page(Some(4321), reason), "error.html");
  }

  #[test]
  fn no_available_port_leaves_a_fresh_install_ready_to_retry() {
    with_dirs(|data, _| {
      fs::create_dir_all(data.join("logs")).unwrap();
      fs::create_dir_all(data.join("update")).unwrap();
      assert_eq!(
        with_probe(data, data, None, 7, |_| false).unwrap_err(),
        NO_PORT
      );
      assert!(!data.join(PORT_FILE).exists() && !data.join(PIN_FILE).exists());
      assert_eq!(
        with_probe(data, data, None, 7, |_| true).unwrap(),
        PREFERRED_PORT
      );
    });
  }

  #[test]
  fn a_surviving_pin_cannot_be_bypassed_by_a_missing_or_damaged_legacy_file() {
    with_dirs(|data, local| {
      let pin = data.join(PIN_FILE);
      let old = data.join(PORT_FILE);
      fs::write(&pin, "4321").unwrap();
      let reason = with_probe(data, local, None, 7, |p| p != 4321).unwrap_err();
      assert_eq!(reason, busy(4321));
      assert!(!old.exists());
      fs::write(&old, [0xff]).unwrap();
      assert_eq!(
        with_probe(data, local, None, 7, |_| panic!()).unwrap_err(),
        INVALID
      );
      assert_eq!(fs::read(&old).unwrap(), [0xff]);
      assert_eq!(read_port(&pin).unwrap(), Some(4321));
    });
  }

  #[test]
  fn upgrade_keeps_the_original_port_even_when_busy_then_retries_it() {
    with_dirs(|data, local| {
      let old = data.join(PORT_FILE);
      fs::write(&old, "4321\n").unwrap();
      fs::write(data.join("desktop-profiles.json"), "").unwrap();
      for _ in 0..2 {
        let reason = with_probe(data, local, None, 1, |p| p != 4321).unwrap_err();
        assert_eq!(reason, busy(4321));
        assert_eq!(fs::read(&old).unwrap(), b"4321\n");
        assert_eq!(with_probe(data, local, None, 1, |_| true).unwrap(), 4321);
        assert_eq!(read_port(&data.join(PIN_FILE)).unwrap(), Some(4321));
      }
    });
  }

  #[test]
  fn missing_records_never_reset_an_existing_webview_or_profile() {
    with_dirs(|data, local| {
      fs::create_dir(local).unwrap();
      for path in [
        local.join("EBWebView"),
        local.join("cookies"),
        data.join("desktop-profiles.json"),
        data.join("store.json"),
        data.join("window-titlebar"),
        data.join("engine"),
      ] {
        fs::write(&path, "").unwrap();
        assert_eq!(
          with_probe(data, local, None, 1, |_| panic!()).unwrap_err(),
          MISSING
        );
        fs::remove_file(path).unwrap();
      }
      let webkit = local.parent().unwrap().join("WebKit");
      fs::create_dir(&webkit).unwrap();
      assert_eq!(
        with_probe(data, local, Some(&webkit), 1, |_| panic!()).unwrap_err(),
        MISSING
      );
      assert!(!data.join(PORT_FILE).exists() && !data.join(PIN_FILE).exists());
    });
  }

  #[test]
  fn stale_damaged_or_unreadable_records_never_choose_a_new_port() {
    with_dirs(|data, local| {
      let old = data.join(PORT_FILE);
      let pin = data.join(PIN_FILE);
      for bad in [
        "",
        "0",
        "80",
        "8001",
        "65536",
        "3000 6529",
        "04321",
        "+4321",
        "12345678901234567",
      ] {
        fs::write(&old, bad).unwrap();
        assert_eq!(
          with_probe(data, local, None, 1, |_| panic!()).unwrap_err(),
          INVALID
        );
        assert_eq!(fs::read_to_string(&old).unwrap(), bad);
      }
      fs::write(&old, "6529").unwrap();
      fs::create_dir(&pin).unwrap();
      assert_eq!(
        with_probe(data, local, None, 1, |_| panic!()).unwrap_err(),
        INVALID
      );
      fs::remove_dir(&pin).unwrap();
      fs::write(&pin, "4321").unwrap();
      assert!(remember(&pin, 6529, hard_link).is_err());
      assert_eq!(read_port(&pin).unwrap(), Some(4321));
    });
  }
}
