// Downloads (save image, CSV exports, media) land in the Downloads folder.
//
// - Windows: WebView2's own download handling and download flyout, as
//   before. No handler: one would replace that UI. WebView2 marks the files
//   it downloads itself (Mark of the Web).
// - macOS: WKWebView needs a download delegate, and without a handler wry
//   cancels every download. The handler here saves the main window's own
//   downloads to the Downloads folder without a dialog (Safari's default);
//   `decide` holds the rules:
//   - none at all until `frames_macos` (window.rs) is in front of wry's
//     navigation delegate ([`frame_filter_installed`]): it cancels a frame's
//     `download` links and the responses a frame cannot show, and only then
//     is a `data:` download the main frame's own;
//   - only from the app origin (`http://localhost:<port>`), a `blob:` address
//     the app origin made, or a `data:` address;
//   - at most [`MAX_UNDER_WAY`] at a time, and one per address;
//   - under the suggested name made safe ([`safe_file_name`]). When the name
//     is on disk, wry numbers it first (` (1)`, ` (2)` ... before the first
//     dot, the first free one); the host takes such a number off again and
//     numbers the name itself, before the last extension (or before a
//     `.tar.<ext>` tarball's), counting downloads under way as taken. A name
//     that came with its own number and is free keeps it.
//   When a download ends, its file gets a `com.apple.quarantine` attribute
//   if WebKit did not give it one, so Gatekeeper checks it before it is
//   opened; on success the Dock's Downloads stack bounces
//   (`com.apple.DownloadFileFinished`, as Safari and Chrome post).
//   WebKit reports a refused download as a failure of its address; a failure
//   within [`REFUSAL_REPORT_WINDOW`] of a refusal of that address is matched
//   to the refusal, not to the download under way, and logged (at most
//   [`LOG_LIMIT`] times per run) so a run can show that WebKit reports it.
//   Known limit: macOS reports only the address when a download ends, so a
//   failure for a request that never reached the handler (a second click
//   whose connection fails, a revoked `blob:`) ends the record of the
//   download of that address under way.
// - Linux: unchanged.
//
// A `download` link to another origin does not download into the app.
// WebKit ignores `download` across origins: in the main frame the link is
// then a navigation, which opens in the system browser; in a frame it
// navigates that frame, and a response the frame cannot show is cancelled.
// `check_source` would refuse it anyway. docs/frames.md, "Downloads".

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tauri::webview::DownloadEvent;
use tauri::{AppHandle, Manager, Url, WebviewWindowBuilder};

/// What a nameless download is called.
const FALLBACK_NAME: &str = "download";
/// Longest file name kept, in bytes (macOS allows 255).
const MAX_NAME_BYTES: usize = 200;
/// Most downloads under way at once.
pub const MAX_UNDER_WAY: usize = 16;
/// A download WebKit has not reported as finished or failed after this long
/// no longer counts as under way.
const STALE_AFTER: Duration = Duration::from_secs(6 * 60 * 60);
/// How long after a refusal WebKit's failure report for that address is
/// taken as the refusal's own. WebKit reports it at once (no network work
/// is behind it), so this is short.
const REFUSAL_REPORT_WINDOW: Duration = Duration::from_secs(10);
/// Most refusals remembered for that matching.
const MAX_REFUSALS: usize = 64;
/// Lines of one kind logged per run (cancelled frame downloads, refusal
/// reports); the next one says that later ones are not.
const LOG_LIMIT: u32 = 20;

/// Set once `frames_macos` is in front of wry's navigation delegate. Until
/// then a frame's download could reach the handler, so none is accepted.
static FRAME_FILTER: AtomicBool = AtomicBool::new(false);

/// Frame downloads cancelled this run (for the log limit).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
static FRAME_DOWNLOADS_CANCELLED: AtomicU32 = AtomicU32::new(0);

/// Refusal reports from WebKit this run (for the log limit).
static REFUSAL_REPORTS: AtomicU32 = AtomicU32::new(0);

/// `frames_macos` calls this once it is installed.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn frame_filter_installed() {
  FRAME_FILTER.store(true, Ordering::SeqCst);
}

/// Logs a frame download that `frames_macos` cancelled, at most
/// [`LOG_LIMIT`] times per run (a frame could repeat it without end).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn log_frame_download(app: &AppHandle, origin: &str) {
  let line = format!("frame policy: a frame's download was cancelled: {origin}");
  log_capped(app, &FRAME_DOWNLOADS_CANCELLED, line);
}

/// Logs `line` as the next one counted by `count`, if under the limit.
fn log_capped(app: &AppHandle, count: &AtomicU32, line: String) {
  let n = count.fetch_add(1, Ordering::Relaxed).saturating_add(1);
  if let Some(line) = capped_line(n, line) {
    crate::web_server::log_host(app, &line);
  }
}

/// `line` as the `n`th of its kind this run: as it is up to [`LOG_LIMIT`],
/// with a note that later ones are not logged just after, then nothing.
fn capped_line(n: u32, line: String) -> Option<String> {
  match n {
    0 => None,
    n if n <= LOG_LIMIT => Some(line),
    n if n == LOG_LIMIT + 1 => Some(format!("{line} (later ones this run are not logged)")),
    _ => None,
  }
}

/// Why a download was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
  /// The frame filter is not installed.
  NoFrameFilter,
  /// Not an http(s), `blob:` or `data:` address.
  Scheme,
  /// An http(s) or `blob:` address of another origin than the app's.
  Origin,
  /// [`MAX_UNDER_WAY`] downloads are under way.
  TooMany,
  /// The same address is downloading already.
  AlreadyUnderWay,
  /// No free name in the Downloads folder.
  NoFreeName,
}

impl Refusal {
  fn as_str(self) -> &'static str {
    match self {
      Refusal::NoFrameFilter => "the frame filter is not installed",
      Refusal::Scheme => "address type",
      Refusal::Origin => "not the app's origin",
      Refusal::TooMany => "too many under way",
      Refusal::AlreadyUnderWay => "already downloading",
      Refusal::NoFreeName => "no free file name",
    }
  }
}

/// What [`decide`] needs to know besides the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Situation {
  /// `frames_macos` is installed.
  pub frame_filter: bool,
  /// Downloads under way.
  pub under_way: usize,
  /// The requested address is one of them.
  pub same_url_under_way: bool,
}

/// Whether a download may come from `url`: the app origin's own addresses
/// (http, and `blob:` addresses it made) and `data:` addresses.
pub fn check_source(url: &Url, port: u16) -> Result<(), Refusal> {
  match url.scheme() {
    "http" | "https" if super::is_app_url(url, port) => Ok(()),
    "http" | "https" => Err(Refusal::Origin),
    "blob" => match Url::parse(url.path()) {
      Ok(inner) if super::is_app_url(&inner, port) => Ok(()),
      _ => Err(Refusal::Origin),
    },
    "data" => Ok(()),
    _ => Err(Refusal::Scheme),
  }
}

/// Where a requested download is saved, or why it is refused. `suggested`
/// is the file name wry chose; `taken` says whether a path is in use.
pub fn decide(
  url: &Url,
  port: u16,
  suggested: Option<&str>,
  dir: &Path,
  situation: Situation,
  taken: impl Fn(&Path) -> bool,
) -> Result<PathBuf, Refusal> {
  if !situation.frame_filter {
    return Err(Refusal::NoFrameFilter);
  }
  check_source(url, port)?;
  if situation.under_way >= MAX_UNDER_WAY {
    return Err(Refusal::TooMany);
  }
  if situation.same_url_under_way {
    return Err(Refusal::AlreadyUnderWay);
  }
  let name = safe_file_name(suggested);
  let name = without_wry_number(&name, |n| taken(&dir.join(n)));
  unique_path(dir, &name, taken).ok_or(Refusal::NoFreeName)
}

/// Characters that change how a name reads without being seen: bidi
/// controls and marks, zero-width and other format characters (Unicode
/// category Cf), line and paragraph separators, the combining grapheme
/// joiner, the Hangul fillers and the tag and variation-selector supplement
/// block.
fn is_invisible(c: char) -> bool {
  matches!(
    c as u32,
    0x00AD
      | 0x034F
      | 0x0600..=0x0605
      | 0x061C
      | 0x06DD
      | 0x070F
      | 0x0890..=0x0891
      | 0x08E2
      | 0x115F..=0x1160
      | 0x17B4..=0x17B5
      | 0x180B..=0x180F
      | 0x200B..=0x200F
      | 0x2028..=0x202E
      | 0x2060..=0x206F
      | 0x3164
      | 0xFEFF
      | 0xFFA0
      | 0xFFF9..=0xFFFB
      | 0x110BD
      | 0x110CD
      | 0x13430..=0x1343F
      | 0x1BCA0..=0x1BCA3
      | 0x1D173..=0x1D17A
      | 0xE0000..=0xE0FFF
  )
}

/// A suggested file name made safe for the Downloads folder: its last path
/// component; control characters, `:` and invisible characters
/// ([`is_invisible`]) replaced by `_`; no leading dots or spaces, no
/// trailing dots or spaces; at most [`MAX_NAME_BYTES`] (the extension kept).
pub fn safe_file_name(suggested: Option<&str>) -> String {
  let last = suggested
    .unwrap_or("")
    .rsplit(['/', '\\'])
    .next()
    .unwrap_or("");
  let cleaned: String = last
    .chars()
    .map(|c| {
      if c.is_control() || c == ':' || is_invisible(c) {
        '_'
      } else {
        c
      }
    })
    .collect();
  let trimmed = cleaned
    .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
    .trim_end_matches(|c: char| c == '.' || c.is_whitespace());
  if trimmed.is_empty() {
    return FALLBACK_NAME.to_owned();
  }
  if trimmed.len() <= MAX_NAME_BYTES {
    return trimmed.to_owned();
  }
  let (stem, ext) = split_name(trimmed);
  let ext = if ext.len() <= 16 { ext } else { "" };
  let mut cut = MAX_NAME_BYTES - ext.len();
  while !stem.is_char_boundary(cut.min(stem.len())) {
    cut -= 1;
  }
  format!("{}{ext}", &stem[..cut.min(stem.len())])
}

/// The name before wry numbered it. When a name is on disk, wry tries
/// ` (1)`, ` (2)` ... just before the first dot (or at the end) and keeps
/// the first that is free. So a ` (n)` there is wry's only when the name
/// without it and the same name with every number below `n` are all
/// `taken`; otherwise the name came with its own number and keeps it
/// (`Photo (2017).jpg` stays, even when `Photo.jpg` exists).
fn without_wry_number(name: &str, taken: impl Fn(&str) -> bool) -> String {
  let (head, ext) = match name.find('.') {
    Some(i) if i > 0 => (&name[..i], &name[i..]),
    _ => (name, ""),
  };
  let numbered = head
    .strip_suffix(')')
    .and_then(|h| h.rsplit_once(" ("))
    .filter(|(base, _)| !base.is_empty())
    .and_then(|(base, digits)| {
      let n = digits.parse::<u32>().ok()?;
      // wry writes plain numbers from 1 ("(01)" or "(+1)" are not its own).
      (n.to_string() == digits && (1..1000).contains(&n)).then_some((base, n))
    });
  match numbered {
    Some((base, n))
      if taken(&format!("{base}{ext}")) && (1..n).all(|k| taken(&format!("{base} ({k}){ext}"))) =>
    {
      format!("{base}{ext}")
    }
    _ => name.to_owned(),
  }
}

/// `("photo", ".png")` for `photo.png`, `("archive", ".tar.gz")` for a
/// `.tar.<ext>` tarball; no extension for `photo` or a name whose only dot
/// is the first character.
fn split_name(name: &str) -> (&str, &str) {
  let Some(i) = name.rfind('.').filter(|&i| i > 0) else {
    return (name, "");
  };
  let stem = &name[..i];
  let tarball = name.len() - i <= 5
    && stem.len() > 4
    && stem.as_bytes()[stem.len() - 4..].eq_ignore_ascii_case(b".tar");
  if tarball {
    (&name[..i - 4], &name[i - 4..])
  } else {
    (stem, &name[i..])
  }
}

/// `dir/name`, or `dir/stem (n).ext` with the first `n` up to 999 that is
/// not `taken`; `None` when all are.
pub fn unique_path(dir: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> Option<PathBuf> {
  let first = dir.join(name);
  if !taken(&first) {
    return Some(first);
  }
  let (stem, ext) = split_name(name);
  (1..1000)
    .map(|n| dir.join(format!("{stem} ({n}){ext}")))
    .find(|p| !taken(p))
}

/// Something is at `path`: a file, a folder, or a link (even a broken one).
fn in_use(path: &Path) -> bool {
  std::fs::symlink_metadata(path).is_ok()
}

/// The `com.apple.quarantine` value written for a download, in the form
/// browsers write: flags `0081` (a web download), the time in hexadecimal,
/// the agent (without `;`), and an empty event id.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn quarantine_value(unix_secs: u64, agent: &str) -> String {
  let agent: String = agent
    .chars()
    .filter(|c| *c != ';' && !c.is_control())
    .collect();
  format!("0081;{unix_secs:08x};{agent};")
}

/// A download's address as the records keep it: a 64-bit hash, since a
/// `data:` address can be megabytes long. Requests and end reports carry the
/// same address string (wry reads both from the download's original
/// request).
fn url_key(url: &str) -> u64 {
  use std::hash::{Hash, Hasher};
  let mut hasher = std::collections::hash_map::DefaultHasher::new();
  url.hash(&mut hasher);
  hasher.finish()
}

/// One download under way.
struct Entry {
  key: u64,
  path: PathBuf,
  started: Instant,
}

#[derive(Default)]
struct Lists {
  entries: Vec<Entry>,
  /// Refused requests: their address keys and when.
  refused: Vec<(u64, Instant)>,
}

/// What a report that a download ended belongs to.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
  /// A refused request (WebKit reports the refusal as a failure).
  Refused,
  /// The download under way, saving to this path.
  Download(PathBuf),
  /// Nothing the host knows.
  Unknown,
}

/// Downloads under way and recent refusals. macOS reports only the address
/// when a download ends, so one address may be under way only once, and a
/// failure report for an address refused a moment ago is the refusal's.
#[derive(Default)]
struct InFlight(Mutex<Lists>);

impl InFlight {
  fn lists(&self) -> MutexGuard<'_, Lists> {
    self.0.lock().unwrap_or_else(|e| e.into_inner())
  }

  /// Drops the downloads older than [`STALE_AFTER`] (and returns their
  /// paths) and the refusals older than [`REFUSAL_REPORT_WINDOW`].
  fn prune(&self, now: Instant) -> Vec<PathBuf> {
    let mut lists = self.lists();
    let mut stale = Vec::new();
    lists.entries.retain(|e| {
      let keep = now.saturating_duration_since(e.started) < STALE_AFTER;
      if !keep {
        stale.push(e.path.clone());
      }
      keep
    });
    lists
      .refused
      .retain(|(_, at)| now.saturating_duration_since(*at) < REFUSAL_REPORT_WINDOW);
    stale
  }

  fn situation(&self, url: &str, frame_filter: bool) -> Situation {
    let key = url_key(url);
    let lists = self.lists();
    Situation {
      frame_filter,
      under_way: lists.entries.len(),
      same_url_under_way: lists.entries.iter().any(|e| e.key == key),
    }
  }

  fn add(&self, url: &str, path: PathBuf, now: Instant) {
    self.lists().entries.push(Entry {
      key: url_key(url),
      path,
      started: now,
    });
  }

  fn contains(&self, path: &Path) -> bool {
    self.lists().entries.iter().any(|e| e.path == path)
  }

  /// A request for `url` was refused; WebKit will report it as failed.
  fn refused(&self, url: &str, now: Instant) {
    let mut lists = self.lists();
    if lists.refused.len() >= MAX_REFUSALS {
      lists.refused.remove(0);
    }
    lists.refused.push((url_key(url), now));
  }

  /// WebKit reports that a download of `url` ended. A failure matches a
  /// recent refusal of `url` first, else the download of `url` under way.
  fn ended(&self, url: &str, success: bool, now: Instant) -> Ended {
    let key = url_key(url);
    let mut lists = self.lists();
    lists
      .refused
      .retain(|(_, at)| now.saturating_duration_since(*at) < REFUSAL_REPORT_WINDOW);
    if !success {
      if let Some(at) = lists.refused.iter().position(|(k, _)| *k == key) {
        lists.refused.remove(at);
        return Ended::Refused;
      }
    }
    match lists.entries.iter().position(|e| e.key == key) {
      Some(at) => Ended::Download(lists.entries.remove(at).path),
      None => Ended::Unknown,
    }
  }
}

/// macOS: saves the main window's downloads to the Downloads folder (see
/// the module comment). Elsewhere the builder is unchanged.
pub fn configure<'a>(
  app: &AppHandle,
  port: u16,
  builder: WebviewWindowBuilder<'a, tauri::Wry, AppHandle>,
) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
  if !cfg!(target_os = "macos") {
    return builder;
  }
  app.manage(InFlight::default());
  let app = app.clone();
  builder.on_download(move |_webview, event| on_event(&app, port, event))
}

fn on_event(app: &AppHandle, port: u16, event: DownloadEvent<'_>) -> bool {
  let log = |line: String| crate::web_server::log_host(app, &line);
  let Some(in_flight) = app.try_state::<InFlight>() else {
    return false;
  };
  match event {
    DownloadEvent::Requested { url, destination } => {
      let now = Instant::now();
      let stale = in_flight.prune(now);
      #[cfg(target_os = "macos")]
      for path in &stale {
        mark_quarantine(app, path);
      }
      #[cfg(not(target_os = "macos"))]
      let _ = stale;
      let dir = match app.path().download_dir() {
        Ok(dir) if dir.is_dir() => dir,
        Ok(_) | Err(_) => {
          in_flight.refused(url.as_str(), now);
          log("download refused: no Downloads folder".into());
          return false;
        }
      };
      let situation = in_flight.situation(url.as_str(), FRAME_FILTER.load(Ordering::SeqCst));
      let suggested = destination
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned);
      let taken = |p: &Path| in_use(p) || in_flight.contains(p);
      match decide(&url, port, suggested.as_deref(), &dir, situation, taken) {
        Ok(path) => {
          in_flight.add(url.as_str(), path.clone(), now);
          *destination = path;
          log(format!(
            "download started: {} to the Downloads folder",
            super::log_origin(&url)
          ));
          true
        }
        Err(why) => {
          in_flight.refused(url.as_str(), now);
          log(format!(
            "download refused ({}): {}",
            why.as_str(),
            super::log_origin(&url)
          ));
          false
        }
      }
    }
    DownloadEvent::Finished { url, success, .. } => {
      match in_flight.ended(url.as_str(), success, Instant::now()) {
        // WebKit's report of a refusal. Logged (capped) so a run shows
        // that WebKit reports refusals, which the matching relies on.
        Ended::Refused => log_capped(
          app,
          &REFUSAL_REPORTS,
          format!(
            "download refusal reported by WebKit: {}",
            super::log_origin(&url)
          ),
        ),
        Ended::Download(path) => {
          log(format!(
            "download {}: {}",
            if success { "finished" } else { "failed" },
            super::log_origin(&url)
          ));
          #[cfg(target_os = "macos")]
          {
            mark_quarantine(app, &path);
            if success {
              bounce_downloads_stack(&path);
            }
          }
          #[cfg(not(target_os = "macos"))]
          let _ = path;
        }
        Ended::Unknown => log(format!(
          "download ended, with no record of it: {}",
          super::log_origin(&url)
        )),
      }
      true
    }
    _ => true,
  }
}

/// Gives a downloaded file (if it is there) a quarantine attribute unless it
/// has one, and logs which was the case.
#[cfg(target_os = "macos")]
fn mark_quarantine(app: &AppHandle, path: &Path) {
  if !in_use(path) {
    return;
  }
  let line = match ensure_quarantine(path) {
    Ok(true) => "download: quarantine attribute added".to_owned(),
    Ok(false) => "download: quarantine attribute already set".to_owned(),
    Err(err) => format!("download: could not set the quarantine attribute: {err}"),
  };
  crate::web_server::log_host(app, &line);
}

/// Sets `com.apple.quarantine` on `path` unless it is set. `Ok(true)` when
/// this call set it.
#[cfg(target_os = "macos")]
fn ensure_quarantine(path: &Path) -> std::io::Result<bool> {
  use std::os::unix::ffi::OsStrExt;

  let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
  let name = c"com.apple.quarantine";
  // SAFETY: both strings are NUL-terminated and outlive the call; a null
  // buffer of size 0 only asks for the attribute's size.
  let size = unsafe {
    libc::getxattr(
      c_path.as_ptr(),
      name.as_ptr(),
      std::ptr::null_mut(),
      0,
      0,
      libc::XATTR_NOFOLLOW,
    )
  };
  if size >= 0 {
    return Ok(false);
  }
  let err = std::io::Error::last_os_error();
  if err.raw_os_error() != Some(libc::ENOATTR) {
    return Err(err);
  }
  let now = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_secs())
    .unwrap_or_default();
  let value = quarantine_value(now, super::TITLE);
  // SAFETY: as above; `value` is valid for `value.len()` bytes.
  let rc = unsafe {
    libc::setxattr(
      c_path.as_ptr(),
      name.as_ptr(),
      value.as_ptr().cast(),
      value.len(),
      0,
      libc::XATTR_NOFOLLOW,
    )
  };
  if rc == 0 {
    Ok(true)
  } else {
    Err(std::io::Error::last_os_error())
  }
}

/// Bounces the Dock's Downloads stack for a finished file, as Safari and
/// Chrome do.
#[cfg(target_os = "macos")]
fn bounce_downloads_stack(path: &Path) {
  use objc2::runtime::AnyObject;
  use objc2::{class, msg_send};
  use objc2_foundation::NSString;

  let name = NSString::from_str("com.apple.DownloadFileFinished");
  let file = NSString::from_str(&path.to_string_lossy());
  // SAFETY: +[NSDistributedNotificationCenter defaultCenter] returns the
  // shared centre (never released); -postNotificationName:object: takes an
  // NSString and an object, here both live NSStrings.
  unsafe {
    let center: *mut AnyObject = msg_send![class!(NSDistributedNotificationCenter), defaultCenter];
    if !center.is_null() {
      let _: () = msg_send![center, postNotificationName: &*name, object: &*file];
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const PORT: u16 = 6529;

  fn u(s: &str) -> Url {
    Url::parse(s).unwrap()
  }

  fn ready(under_way: usize, same_url_under_way: bool) -> Situation {
    Situation {
      frame_filter: true,
      under_way,
      same_url_under_way,
    }
  }

  #[test]
  fn only_the_app_origin_and_data_addresses_download() {
    for ok in [
      "http://localhost:6529/api/export.csv",
      "blob:http://localhost:6529/0b5c",
      "data:text/csv,a,b",
    ] {
      assert_eq!(check_source(&u(ok), PORT), Ok(()), "{ok}");
    }
    for other in [
      "https://6529.io/export.csv",
      "http://localhost:6530/x",
      "https://localhost:6529/x",
      "http://127.0.0.1:6529/x",
      "blob:https://www.youtube.com/0b5c",
      "blob:http://localhost:6530/0b5c",
      "blob:null/0b5c",
    ] {
      assert_eq!(
        check_source(&u(other), PORT),
        Err(Refusal::Origin),
        "{other}"
      );
    }
    for no in [
      "file:///etc/passwd",
      "tauri://localhost/index.html",
      "javascript:alert(1)",
      "core6529://x",
    ] {
      assert_eq!(check_source(&u(no), PORT), Err(Refusal::Scheme), "{no}");
    }
  }

  #[test]
  fn the_decision() {
    let dir = Path::new("dl");
    let free = |_: &Path| false;
    let csv = u("blob:http://localhost:6529/1");
    let ok = |s: Situation| decide(&csv, PORT, Some("voters.csv"), dir, s, free);
    assert_eq!(ok(ready(0, false)), Ok(dir.join("voters.csv")));
    // Nothing at all before the frame filter is in place, not even data:.
    let no_filter = Situation {
      frame_filter: false,
      ..ready(0, false)
    };
    assert_eq!(ok(no_filter), Err(Refusal::NoFrameFilter));
    assert_eq!(
      decide(&u("data:,x"), PORT, Some("x"), dir, no_filter, free),
      Err(Refusal::NoFrameFilter)
    );
    // Another origin, another scheme.
    assert_eq!(
      decide(
        &u("https://example.com/a.zip"),
        PORT,
        Some("a.zip"),
        dir,
        ready(0, false),
        free
      ),
      Err(Refusal::Origin)
    );
    assert_eq!(
      decide(&u("file:///a"), PORT, Some("a"), dir, ready(0, false), free),
      Err(Refusal::Scheme)
    );
    // The limit, and the same address twice.
    assert_eq!(ok(ready(MAX_UNDER_WAY, false)), Err(Refusal::TooMany));
    assert!(ok(ready(MAX_UNDER_WAY - 1, false)).is_ok());
    assert_eq!(ok(ready(1, true)), Err(Refusal::AlreadyUnderWay));
    // Every name taken.
    assert_eq!(
      decide(
        &csv,
        PORT,
        Some("voters.csv"),
        dir,
        ready(0, false),
        |_: &Path| true
      ),
      Err(Refusal::NoFreeName)
    );
    // The suggested name is made safe.
    assert_eq!(
      decide(&csv, PORT, Some("../../.zshrc"), dir, ready(0, false), free),
      Ok(dir.join("zshrc"))
    );
  }

  #[test]
  fn names_are_made_safe() {
    assert_eq!(safe_file_name(Some("voters.csv")), "voters.csv");
    assert_eq!(safe_file_name(Some("The Memes #1.png")), "The Memes #1.png");
    assert_eq!(safe_file_name(Some("Ré sumé 日本.pdf")), "Ré sumé 日本.pdf");
    assert_eq!(safe_file_name(Some("../../.zshrc")), "zshrc");
    assert_eq!(safe_file_name(Some("/etc/passwd")), "passwd");
    assert_eq!(safe_file_name(Some("a\\b\\c.txt")), "c.txt");
    assert_eq!(safe_file_name(Some(".hidden")), "hidden");
    assert_eq!(safe_file_name(Some("...dots...")), "dots");
    assert_eq!(safe_file_name(Some("con:fig\u{7}.txt")), "con_fig_.txt");
    assert_eq!(safe_file_name(Some("  name.png.. ")), "name.png");
    assert_eq!(safe_file_name(Some("name.png \u{3000}")), "name.png");
    for empty in [
      None,
      Some(""),
      Some(".."),
      Some("."),
      Some("dir/"),
      Some("   "),
    ] {
      assert_eq!(safe_file_name(empty), FALLBACK_NAME, "{empty:?}");
    }
    let long = format!("{}.png", "é".repeat(300));
    let safe = safe_file_name(Some(&long));
    assert!(safe.len() <= MAX_NAME_BYTES, "{}", safe.len());
    assert!(safe.ends_with(".png"));
  }

  #[test]
  fn names_cannot_hide_their_real_extension() {
    // Right-to-left override: Finder would show "invoicednammoc.jpg".
    assert_eq!(
      safe_file_name(Some("invoice\u{202E}gpj.command")),
      "invoice_gpj.command"
    );
    // The other bidi controls and marks.
    for c in [
      '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
      '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
    ] {
      assert_eq!(
        safe_file_name(Some(&format!("a{c}b.txt"))),
        "a_b.txt",
        "{c:?}"
      );
    }
    // Zero-width and other format characters.
    for c in [
      '\u{00AD}',
      '\u{200B}',
      '\u{200C}',
      '\u{200D}',
      '\u{2060}',
      '\u{FEFF}',
      '\u{180E}',
      '\u{2028}',
      '\u{3164}',
      '\u{E0041}',
    ] {
      assert_eq!(
        safe_file_name(Some(&format!("a{c}b.txt"))),
        "a_b.txt",
        "{c:?}"
      );
    }
    // A leading invisible character does not hide a dot file's dot.
    assert_eq!(safe_file_name(Some("\u{200B}.bashrc")), "_.bashrc");
    // Emoji keep their presentation selector.
    assert_eq!(
      safe_file_name(Some("\u{2764}\u{FE0F}.png")),
      "\u{2764}\u{FE0F}.png"
    );
  }

  fn taken_in(names: &'static [&'static str]) -> impl Fn(&Path) -> bool {
    move |p: &Path| names.iter().any(|n| p == Path::new("dl").join(n))
  }

  #[test]
  fn taken_names_get_a_number() {
    let dir = Path::new("dl");
    assert_eq!(
      unique_path(dir, "a.png", taken_in(&[])),
      Some(dir.join("a.png"))
    );
    assert_eq!(
      unique_path(dir, "a.png", taken_in(&["a.png", "a (1).png"])),
      Some(dir.join("a (2).png"))
    );
    // Before the whole `.tar.<ext>` of a tarball, before the last extension
    // otherwise.
    assert_eq!(
      unique_path(dir, "archive.tar.gz", taken_in(&["archive.tar.gz"])),
      Some(dir.join("archive (1).tar.gz"))
    );
    assert_eq!(
      unique_path(dir, "v1.2.3.zip", taken_in(&["v1.2.3.zip"])),
      Some(dir.join("v1.2.3 (1).zip"))
    );
    assert_eq!(
      unique_path(dir, "README", taken_in(&["README"])),
      Some(dir.join("README (1)"))
    );
    assert_eq!(unique_path(dir, "a.png", |_: &Path| true), None);
  }

  /// wry numbers a name that is on disk before the host sees it (before the
  /// first dot); the host numbers it once, its own way.
  #[test]
  fn names_are_numbered_once() {
    let dir = Path::new("dl");
    let name = |suggested: &str, taken: &'static [&'static str]| {
      decide(
        &u("data:,x"),
        PORT,
        Some(suggested),
        dir,
        ready(0, false),
        taken_in(taken),
      )
      .unwrap()
    };
    // a.png is on disk, wry offers "a (1).png", which another download is
    // writing: "a (2).png", not "a (1) (1).png".
    assert_eq!(
      name("a (1).png", &["a.png", "a (1).png"]),
      dir.join("a (2).png")
    );
    // wry's first-dot numbering is replaced by the usual one.
    assert_eq!(
      name("v1 (1).2.3.zip", &["v1.2.3.zip"]),
      dir.join("v1.2.3 (1).zip")
    );
    assert_eq!(
      name("archive (1).tar.gz", &["archive.tar.gz"]),
      dir.join("archive (1).tar.gz")
    );
    // wry's ` (2)` means the name and ` (1)` were both on disk.
    assert_eq!(
      name("Report (2).pdf", &["Report.pdf", "Report (1).pdf"]),
      dir.join("Report (2).pdf")
    );
    assert_eq!(
      name(
        "Report (2).pdf",
        &["Report.pdf", "Report (1).pdf", "Report (2).pdf"]
      ),
      dir.join("Report (3).pdf")
    );
    // A name with its own number keeps it while it is free, even when the
    // name without the number exists: wry would have chosen ` (1)`.
    assert_eq!(
      name("Photo (2017).jpg", &["Photo.jpg"]),
      dir.join("Photo (2017).jpg")
    );
    assert_eq!(
      name("Report (2).pdf", &["Report.pdf"]),
      dir.join("Report (2).pdf")
    );
    assert_eq!(name("Report (2).pdf", &[]), dir.join("Report (2).pdf"));
    assert_eq!(name("Photo (2017)", &[]), dir.join("Photo (2017)"));
    assert_eq!(name("x (y).png", &["x.png"]), dir.join("x (y).png"));
    assert_eq!(name("a (01).png", &["a.png"]), dir.join("a (01).png"));
    assert_eq!(name("a (0).png", &["a.png"]), dir.join("a (0).png"));
    // Taken itself: numbered from its own name, as any taken name.
    assert_eq!(
      name("Photo (2017).jpg", &["Photo.jpg", "Photo (2017).jpg"]),
      dir.join("Photo (2017) (1).jpg")
    );
  }

  #[test]
  fn anything_at_a_path_is_in_use() {
    let dir = std::env::temp_dir().join(format!("desktop-downloads-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.txt");
    std::fs::write(&file, "x").unwrap();
    assert!(in_use(&file));
    assert!(in_use(&dir));
    assert!(!in_use(&dir.join("missing.txt")));
    // A broken link is in use too: a download must not be written through it.
    #[cfg(unix)]
    {
      let link = dir.join("link.txt");
      std::os::unix::fs::symlink(dir.join("nowhere"), &link).unwrap();
      assert!(!link.exists());
      assert!(in_use(&link));
    }
    std::fs::remove_dir_all(&dir).unwrap();
  }

  #[test]
  fn quarantine_value_has_the_browsers_form() {
    assert_eq!(
      quarantine_value(0x5f5e_1000, "6529 Desktop"),
      "0081;5f5e1000;6529 Desktop;"
    );
    // At least 8 hex digits, lower case; a `;` in the agent cannot add a field.
    assert_eq!(quarantine_value(0xab, "a;b\nc"), "0081;000000ab;abc;");
    let value = quarantine_value(1_796_627_979, crate::window::TITLE);
    let fields: Vec<&str> = value.split(';').collect();
    assert_eq!(fields.len(), 4, "{value}");
    assert_eq!(fields[0], "0081");
    assert_eq!(u64::from_str_radix(fields[1], 16).unwrap(), 1_796_627_979);
    assert_eq!(fields[2], "6529 Desktop");
    assert_eq!(fields[3], "");
  }

  #[test]
  fn downloads_under_way_are_matched_and_expire() {
    let list = InFlight::default();
    let t0 = Instant::now();
    list.add("blob:a", PathBuf::from("one"), t0);
    list.add("blob:b", PathBuf::from("two"), t0 + STALE_AFTER);
    assert!(list.contains(Path::new("two")));
    assert_eq!(list.prune(t0 + STALE_AFTER), vec![PathBuf::from("one")]);
    assert_eq!(list.situation("blob:b", true), ready(1, true));
    assert_eq!(list.situation("blob:a", true), ready(1, false));
    let later = t0 + STALE_AFTER;
    assert_eq!(list.ended("blob:a", true, later), Ended::Unknown);
    assert_eq!(
      list.ended("blob:b", true, later),
      Ended::Download(PathBuf::from("two"))
    );
    assert!(!list.contains(Path::new("two")));
  }

  /// A double-click on a slow download: the second request is refused,
  /// WebKit reports that refusal as a failure of the same address, and the
  /// first download keeps its record (its quarantine and Dock bounce).
  #[test]
  fn a_refused_duplicate_does_not_end_the_first_download() {
    let list = InFlight::default();
    let t0 = Instant::now();
    let url = "http://localhost:6529/api/export.csv";
    list.add(url, PathBuf::from("export.csv"), t0);
    let second = t0 + Duration::from_millis(300);
    let situation = list.situation(url, true);
    assert_eq!(
      decide(
        &u(url),
        PORT,
        Some("export.csv"),
        Path::new("dl"),
        situation,
        |_: &Path| false
      ),
      Err(Refusal::AlreadyUnderWay)
    );
    list.refused(url, second);
    assert_eq!(list.ended(url, false, second), Ended::Refused);
    assert!(list.contains(Path::new("export.csv")));
    assert_eq!(
      list.ended(url, true, t0 + Duration::from_secs(600)),
      Ended::Download(PathBuf::from("export.csv"))
    );
    // A failure long after a refusal is the download's own.
    list.add(url, PathBuf::from("again.csv"), t0);
    list.refused(url, t0);
    assert_eq!(
      list.ended(url, false, t0 + REFUSAL_REPORT_WINDOW),
      Ended::Download(PathBuf::from("again.csv"))
    );
    // A success never matches a refusal.
    list.add(url, PathBuf::from("third.csv"), t0);
    list.refused(url, t0);
    assert_eq!(
      list.ended(url, true, t0),
      Ended::Download(PathBuf::from("third.csv"))
    );
  }

  #[test]
  fn refusals_are_bounded() {
    let list = InFlight::default();
    let t0 = Instant::now();
    for n in 0..MAX_REFUSALS + 10 {
      list.refused(&format!("data:,{n}"), t0);
    }
    assert_eq!(list.lists().refused.len(), MAX_REFUSALS);
    assert_eq!(list.ended("data:,0", false, t0), Ended::Unknown);
    assert_eq!(list.ended("data:,10", false, t0), Ended::Refused);
  }

  #[test]
  fn logging_stops_after_the_limit() {
    let lines: Vec<Option<String>> = (1..=LOG_LIMIT + 3)
      .map(|n| capped_line(n, "a line".to_owned()))
      .collect();
    let limit = LOG_LIMIT as usize;
    assert!(lines[..limit]
      .iter()
      .all(|l| l.as_deref() == Some("a line")));
    assert_eq!(
      lines[limit].as_deref(),
      Some("a line (later ones this run are not logged)")
    );
    assert!(lines[limit + 1..].iter().all(Option::is_none));
    assert_eq!(capped_line(0, "x".to_owned()), None);
  }

  #[test]
  fn records_keep_a_key_not_the_address() {
    let big = format!("data:image/png;base64,{}", "A".repeat(1 << 20));
    assert_eq!(url_key(&big), url_key(&big.clone()));
    assert_ne!(url_key(&big), url_key(&format!("{big}A")));
    assert_ne!(url_key("blob:a"), url_key("blob:b"));
    let list = InFlight::default();
    let t0 = Instant::now();
    list.add(&big, PathBuf::from("image.png"), t0);
    assert_eq!(list.situation(&big, true), ready(1, true));
    assert_eq!(
      list.ended(&big, true, t0),
      Ended::Download(PathBuf::from("image.png"))
    );
  }

  /// macOS only (a download handler on Windows would replace WebView2's own
  /// download UI), given the app's port, and the frame filter reports itself
  /// once it is installed.
  #[test]
  fn handler_is_macos_only_and_wired() {
    let me = include_str!("downloads.rs");
    let gate = ["if !cfg!(target_os = \"macos\")", " {"].concat();
    assert_eq!(me.matches(&gate).count(), 1);
    let window = include_str!("../window.rs");
    let configure = ["downloads::", "configure(app, port, builder)"].concat();
    assert_eq!(window.matches(&configure).count(), 1);
    let installed = ["downloads::", "frame_filter_installed();"].concat();
    let delegate = ["webview.", "setNavigationDelegate("].concat();
    let at = window
      .find(&installed)
      .expect("frame filter reports itself");
    assert!(
      window.find(&delegate).unwrap() < at,
      "after the delegate is set"
    );
    let logged = ["downloads::", "log_frame_download("].concat();
    assert_eq!(window.matches(&logged).count(), 1);
  }
}
