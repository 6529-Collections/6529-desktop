// OWNER: auto-update
//
// Downloading one installer the verified list names, the validator's way
// (its `validator::download`, release/0.1.0-rc.21):
//
// - From the site's download route `<list folder>/download/<version>/<file>`
//   (`https://6529.io/desktop/download/...`), which answers with a redirect
//   to a short-lived storage link. Redirects are followed by hand: at most
//   `MAX_REDIRECTS`, each to an https address (the validator allows any
//   https host and trusts only the SHA-256: so does Desktop).
// - Into `<staging>/<name>.part`, described by `partial.json`; an
//   interrupted download resumes with `Range: bytes=<n>-` (a 200 answer
//   starts over, a 416 starts over from byte 0).
// - Never more than the listed size: a longer answer is refused.
// - Attempts: an attempt adds bytes or counts as one of `IDLE_ATTEMPTS`
//   with pauses of 10 s and then 30 s; each attempt has a deadline.
// - When complete, size and SHA-256 must equal the list; a mismatch
//   downloads once more from byte 0, then gives up and deletes the file.
// - The checked file is renamed into place. Nothing is executed or opened
//   here; the OS signature check (osverify.rs) comes after.

use crate::updates::feed::ReleaseFile;
use serde::{Deserialize, Serialize};
use std::fs::File;
#[cfg(not(target_os = "linux"))]
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const MAX_REDIRECTS: u32 = 3;
/// Attempts in a row that add nothing before the download fails (the
/// validator's 3, paused 10 s then 30 s).
pub const IDLE_ATTEMPTS: u32 = 3;
pub const PAUSES: [Duration; 2] = [Duration::from_secs(10), Duration::from_secs(30)];
/// One attempt's deadline (the validator's `ATTEMPT_TIMEOUT`).
pub const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// How long to wait for an answer's headers (the validator's `STALL`; ureq
/// has no idle limit inside a body, so a body that stalls is bounded by
/// `ATTEMPT_TIMEOUT` alone).
pub const STALL: Duration = Duration::from_secs(2 * 60);
/// All attempts of one download, whatever they add.
pub const MAX_ATTEMPTS: u32 = 12;

const PARTIAL: &str = "partial.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DlError {
  /// The address or a redirect is not allowed (not https, too many hops).
  NotAllowed(String),
  /// Network, HTTP status, deadline: try again later.
  Network(String),
  /// More bytes than the list's size.
  TooLarge,
  /// Size or SHA-256 differ from the list, twice.
  Mismatch,
  /// The staging folder could not be used.
  Disk(String),
}

impl std::fmt::Display for DlError {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      DlError::NotAllowed(w) => write!(f, "the download address is not allowed: {w}"),
      DlError::Network(w) => write!(f, "the download failed: {w}"),
      DlError::TooLarge => f.write_str("the download is larger than the release list says"),
      DlError::Mismatch => f.write_str("the download does not match the release list's SHA-256"),
      DlError::Disk(w) => write!(f, "the download could not be saved: {w}"),
    }
  }
}

/// The partial download in progress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Partial {
  name: String,
  size: u64,
  sha256: String,
}

/// How downloads are made. [`Downloader::RELEASE`] is the app's; tests use
/// plain http to 127.0.0.1 and short pauses.
#[derive(Clone, Debug)]
pub struct Downloader {
  /// Only https addresses (and redirects).
  pub https_only: bool,
  pub pauses: [Duration; 2],
  pub attempt_timeout: Duration,
  pub stall: Duration,
}

impl Downloader {
  /// https only; a rehearsal build also downloads from
  /// `http://127.0.0.1:<port>/` (hooks::LOOPBACK_HTTP).
  pub const RELEASE: Downloader = Downloader {
    https_only: !super::hooks::LOOPBACK_HTTP,
    pauses: PAUSES,
    attempt_timeout: ATTEMPT_TIMEOUT,
    stall: STALL,
  };

  fn allowed(&self, url: &str) -> bool {
    let https = url
      .strip_prefix("https://")
      .is_some_and(|r| !r.is_empty() && !r.starts_with('/'));
    let local_http = !self.https_only && url.starts_with("http://127.0.0.1:");
    (https || local_http) && !url.contains(char::is_whitespace)
  }

  /// Downloads `file` from `url` into `dir`: the path of the checked file.
  /// `progress(have, total)` is called as bytes arrive.
  pub fn fetch(
    &self,
    url: &str,
    dir: &Path,
    file: &ReleaseFile,
    progress: &mut dyn FnMut(u64, u64),
  ) -> Result<PathBuf, DlError> {
    if !self.allowed(url) {
      return Err(DlError::NotAllowed(url.to_string()));
    }
    if !safe_name(&file.name) {
      return Err(DlError::NotAllowed(format!("file name {:?}", file.name)));
    }
    private_dir(dir)?;
    let part = dir.join(format!("{}.part", file.name));
    let record = dir.join(PARTIAL);
    let want = Partial {
      name: file.name.clone(),
      size: file.size,
      sha256: file.sha256.clone(),
    };
    // A partial file of another download is stale.
    let same = std::fs::read(&record)
      .ok()
      .and_then(|b| serde_json::from_slice::<Partial>(&b).ok())
      .is_some_and(|p| p == want);
    if !same {
      let _ = std::fs::remove_file(&part);
      write_atomic(&record, &serde_json::to_vec(&want).unwrap_or_default())?;
    }
    let mut mismatches = 0;
    loop {
      self.fill(url, &part, file.size, progress)?;
      if file_size(&part) == file.size && sha256_file(&part)? == file.sha256 {
        break;
      }
      let _ = std::fs::remove_file(&part);
      mismatches += 1;
      if mismatches >= 2 {
        let _ = std::fs::remove_file(&record);
        return Err(DlError::Mismatch);
      }
    }
    let done = dir.join(&file.name);
    let _ = std::fs::remove_file(&done);
    std::fs::rename(&part, &done).map_err(|e| DlError::Disk(e.to_string()))?;
    let _ = std::fs::remove_file(&record);
    Ok(done)
  }

  /// Attempts until `part` holds `size` bytes.
  fn fill(
    &self,
    url: &str,
    part: &Path,
    size: u64,
    progress: &mut dyn FnMut(u64, u64),
  ) -> Result<(), DlError> {
    let mut idle = 0;
    let mut last_err = String::new();
    for _ in 0..MAX_ATTEMPTS {
      #[cfg(target_os = "linux")]
      updater_6529::appimage::open_partial(part).map_err(|e| DlError::Disk(e.to_string()))?;
      let before = file_size(part);
      if before > size {
        let _ = std::fs::remove_file(part);
        return Err(DlError::TooLarge);
      }
      if before == size {
        return Ok(());
      }
      match self.attempt(url, part, before, size, progress) {
        Ok(()) => {}
        Err(DlError::Network(w)) => last_err = w,
        Err(other) => return Err(other),
      }
      let after = file_size(part);
      if after == size {
        return Ok(());
      }
      if after > before {
        idle = 0;
      } else {
        idle += 1;
        if idle >= IDLE_ATTEMPTS {
          return Err(DlError::Network(last_err));
        }
        std::thread::sleep(self.pauses[(idle as usize - 1).min(1)]);
      }
    }
    Err(DlError::Network(last_err))
  }

  /// One request (with its redirects), appending to `part` from `have`.
  fn attempt(
    &self,
    url: &str,
    part: &Path,
    have: u64,
    size: u64,
    progress: &mut dyn FnMut(u64, u64),
  ) -> Result<(), DlError> {
    let started = Instant::now();
    let agent: ureq::Agent = ureq::Agent::config_builder()
      .https_only(self.https_only)
      .max_redirects(0)
      .max_redirects_will_error(false)
      .http_status_as_error(false)
      .timeout_connect(Some(Duration::from_secs(30)))
      .timeout_recv_response(Some(self.stall))
      .timeout_global(Some(self.attempt_timeout))
      .user_agent(concat!("6529-desktop/", env!("CARGO_PKG_VERSION")))
      .build()
      .into();
    let mut at = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
      let mut req = agent.get(&at);
      if have > 0 {
        req = req.header("Range", &format!("bytes={have}-"));
      }
      let mut resp = req.call().map_err(|e| {
        DlError::Network(match e {
          ureq::Error::Timeout(_) => "timed out".into(),
          _ => "network error".into(),
        })
      })?;
      let status = resp.status().as_u16();
      match status {
        301 | 302 | 303 | 307 | 308 => {
          let next = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| DlError::Network("a redirect without an address".into()))?;
          let next = resolve(&at, next);
          if !self.allowed(&next) {
            return Err(DlError::NotAllowed(redact(&next)));
          }
          at = next;
          continue;
        }
        200 | 206 => {
          let append = status == 206 && have > 0;
          if append && !content_range_starts(&resp, have) {
            // Not where we are: start over.
            let _ = std::fs::remove_file(part);
            return Err(DlError::Network("an answer for another range".into()));
          }
          #[cfg(target_os = "linux")]
          let mut out = {
            use std::io::Seek;
            let disk = |e: std::io::Error| DlError::Disk(e.to_string());
            let mut out = updater_6529::appimage::open_partial(part).map_err(disk)?;
            if append {
              if out.seek(std::io::SeekFrom::End(0)).map_err(disk)? != have {
                return Err(DlError::Disk("the partial download changed".into()));
              }
            } else {
              out.set_len(0).map_err(disk)?;
            }
            out
          };
          #[cfg(not(target_os = "linux"))]
          let mut out = if append {
            OpenOptions::new().append(true).open(part)
          } else {
            File::create(part)
          }
          .map_err(|e| DlError::Disk(e.to_string()))?;
          let mut got = if append { have } else { 0 };
          let mut reader = resp.body_mut().as_reader();
          let mut buf = vec![0u8; 64 * 1024];
          loop {
            if started.elapsed() > self.attempt_timeout {
              return Err(DlError::Network("timed out".into()));
            }
            let n = match reader.read(&mut buf) {
              Ok(0) => break,
              Ok(n) => n,
              Err(_) => {
                let _ = out.flush();
                return Err(DlError::Network("the connection broke".into()));
              }
            };
            if got + n as u64 > size {
              drop(out);
              let _ = std::fs::remove_file(part);
              return Err(DlError::TooLarge);
            }
            out
              .write_all(&buf[..n])
              .map_err(|e| DlError::Disk(e.to_string()))?;
            got += n as u64;
            progress(got, size);
          }
          out.flush().map_err(|e| DlError::Disk(e.to_string()))?;
          out.sync_all().map_err(|e| DlError::Disk(e.to_string()))?;
          return Ok(());
        }
        416 => {
          let _ = std::fs::remove_file(part);
          return Err(DlError::Network("HTTP 416".into()));
        }
        other => return Err(DlError::Network(format!("HTTP {other}"))),
      }
    }
    Err(DlError::NotAllowed(format!(
      "more than {MAX_REDIRECTS} redirects"
    )))
  }
}

/// A storage link carries a signature in its query: never logged.
fn redact(url: &str) -> String {
  url.split('?').next().unwrap_or(url).to_string()
}

fn content_range_starts(resp: &ureq::http::Response<ureq::Body>, have: u64) -> bool {
  resp
    .headers()
    .get("content-range")
    .and_then(|v| v.to_str().ok())
    .and_then(|v| v.strip_prefix("bytes "))
    .and_then(|v| v.split('-').next())
    .and_then(|v| v.trim().parse::<u64>().ok())
    == Some(have)
}

/// `next` against `base`: absolute, scheme-relative or a path.
pub fn resolve(base: &str, next: &str) -> String {
  if next.contains("://") {
    return next.to_string();
  }
  let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
  if let Some(n) = next.strip_prefix("//") {
    return format!("{scheme}://{n}");
  }
  let host = rest.split('/').next().unwrap_or("");
  if next.starts_with('/') {
    format!("{scheme}://{host}{next}")
  } else {
    let dir = base.rsplit_once('/').map_or(base, |(d, _)| d);
    format!("{dir}/{next}")
  }
}

/// A plain file name: letters, digits and `._+-`, not starting with a dot.
pub fn safe_name(name: &str) -> bool {
  !name.is_empty()
    && name.len() <= 128
    && !name.starts_with('.')
    && name
      .bytes()
      .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

/// The site's download route for a file of `version`: the list's folder
/// plus `download/<version>/<name>` (the validator's form).
pub fn download_url(list_url: &str, version: &str, name: &str) -> Option<String> {
  let folder = list_url.rsplit_once('/')?.0;
  (safe_name(name) && crate::updates::version::Version::parse(version).is_ok())
    .then(|| format!("{folder}/download/{version}/{name}"))
}

pub fn file_size(p: &Path) -> u64 {
  std::fs::metadata(p).map_or(0, |m| m.len())
}

pub fn sha256_file(p: &Path) -> Result<String, DlError> {
  File::open(p)
    .and_then(updater_6529::measure)
    .map(|(_, digest)| digest)
    .map_err(|e| DlError::Disk(e.to_string()))
}

/// Size and SHA-256 of a file already downloaded, against the list again
/// (before it is installed).
pub fn still_matches(p: &Path, size: u64, sha256: &str) -> bool {
  file_size(p) == size && sha256_file(p).is_ok_and(|h| h == sha256)
}

/// Creates `dir` readable by this user only. On Windows the per-user data
/// folder is already private to the user (its inherited access list); on
/// Unix the folder is set to 0700.
pub fn private_dir(dir: &Path) -> Result<(), DlError> {
  std::fs::create_dir_all(dir).map_err(|e| DlError::Disk(e.to_string()))?;
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
      .map_err(|e| DlError::Disk(e.to_string()))?;
  }
  Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), DlError> {
  let tmp = path.with_extension("tmp");
  let fail = |e: std::io::Error| DlError::Disk(e.to_string());
  {
    let mut f = File::create(&tmp).map_err(fail)?;
    f.write_all(bytes).map_err(fail)?;
    f.sync_all().map_err(fail)?;
  }
  std::fs::rename(&tmp, path).map_err(fail)
}

/// Keeps only `keep` (names) in `dir`: old downloads go.
pub fn sweep(dir: &Path, keep: &[&str]) {
  if let Ok(entries) = std::fs::read_dir(dir) {
    for e in entries.flatten() {
      let name = e.file_name().to_string_lossy().to_string();
      let keep_it = keep
        .iter()
        .any(|k| name == *k || name == format!("{k}.part"))
        || name == PARTIAL;
      if !keep_it && e.path().is_file() {
        let _ = std::fs::remove_file(e.path());
      }
    }
  }
}
