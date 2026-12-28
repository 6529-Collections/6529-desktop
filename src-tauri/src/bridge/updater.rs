// OWNER: bridge-misc (automatic updates: auto-update lane)
//
// window.updater (bridge-js/24-updater.js): checkUpdates, downloadUpdate,
// installUpdate, getState, setSettings and the update-* listeners, with
// Electron's event names, so the website's update notice drives this app as
// it drove the Electron app (docs/updates.md, section 9, "Website
// contract").
//
// Three builds:
// - no feature (dev builds): a check answers `update-not-available` with
//   the running version; download reports `update-error`; install does
//   nothing; getInfo says `supportsInAppUpdates: false`.
// - `update-feed`: a check reads the signed release list and announces a
//   newer release and its download page (src/updates.rs).
// - `auto-install` (production packaging): automatic updates on the
//   validator's model (src/updates/auto.rs): checks on a schedule, downloads
//   after a random wait, checks the file, installs at quit or on "Restart
//   to update", watches the new release and goes back if it does not run.
//   getInfo checks whether this installation supports in-app updates.

#[cfg(not(feature = "auto-install"))]
use serde_json::json;
use tauri::AppHandle;
#[cfg(any(feature = "update-feed", not(feature = "auto-install")))]
use tauri::Emitter;

pub const NOT_AVAILABLE_MESSAGE: &str = "In-app updates are not available in 6529 Desktop yet.";

/// `window.updater.checkUpdates()`.
#[cfg(not(feature = "update-feed"))]
#[tauri::command]
pub fn updater_check(app: AppHandle) -> Result<(), String> {
  let version = app.package_info().version.to_string();
  app
    .emit(
      "update-not-available",
      json!({ "version": version, "files": [] }),
    )
    .map_err(|e| e.to_string())
}

/// One check of the signed list through the gate (one at a time, one fetch
/// per 10 minutes at most), its answer sent to the page when `emit`.
#[cfg(feature = "update-feed")]
fn check_list(
  app: &AppHandle,
  emit: bool,
) -> Result<crate::updates::check::Verdict, crate::updates::Error> {
  use crate::updates::gate::{checked, Gate};
  use crate::updates::notice::notice;
  use crate::updates::{channel, feed_url, fetch, Error, Trust};
  use std::sync::Mutex;
  use tauri::Manager;
  static GATE: Mutex<Gate> = Mutex::new(Gate::new());
  let answer = checked(&GATE, std::time::Instant::now, |previous| {
    let current = app.package_info().version.to_string();
    let dir = app
      .path()
      .app_data_dir()
      .map_err(|_| Error::Storage("no data folder"))?;
    let trust = Trust::desktop();
    if let Some(previous) = previous {
      return fetch::check_saved(&dir, &trust, &current, channel(), unix_now(), previous);
    }
    LAST_FETCH.store(unix_now(), std::sync::atomic::Ordering::Relaxed);
    fetch::check_now(
      &dir,
      feed_url(),
      &trust,
      &current,
      channel(),
      unix_now,
      &|line| crate::web_server::log_host(app, &format!("updates: {line}")),
    )
  });
  if emit {
    #[cfg(feature = "auto-install")]
    let n = auto::with_updater(app, |u| u.notice(&answer)).unwrap_or_else(|| notice(&answer));
    #[cfg(not(feature = "auto-install"))]
    let n = notice(&answer);
    if let Err(e) = app.emit(n.event, n.payload) {
      eprintln!("[updater] could not send the answer: {e}");
    }
  }
  answer
}

/// When the list was last really fetched (Unix seconds; 0: not yet). A
/// check inside the gate's interval uses the list on disk, so "Checked ..."
/// says this time, not the time of the request (seen in the macOS
/// rehearsal: "Check now" showed the click's time for a list read minutes
/// before).
#[cfg(feature = "update-feed")]
static LAST_FETCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "auto-install")]
fn last_fetch() -> Option<u64> {
  Some(LAST_FETCH.load(std::sync::atomic::Ordering::Relaxed)).filter(|t| *t > 0)
}

#[cfg(feature = "update-feed")]
pub fn unix_now() -> u64 {
  std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_secs())
    .unwrap_or(0)
}

/// `window.updater.checkUpdates()` with the signed release list. The check
/// runs off the main thread and answers with Electron's events
/// (src/updates/notice.rs). With `auto-install`, a verified list then
/// drives the automatic update (and the page gets `update-state`).
#[cfg(feature = "update-feed")]
#[tauri::command]
pub fn updater_check(app: AppHandle) -> Result<(), String> {
  tauri::async_runtime::spawn_blocking(move || {
    let answer = check_list(&app, true);
    #[cfg(feature = "auto-install")]
    let _ = auto::after_check(&app, &answer, false);
    #[cfg(not(feature = "auto-install"))]
    let _ = answer;
  });
  Ok(())
}

/// `window.updater.downloadUpdate()` ("Update now").
#[cfg(not(feature = "auto-install"))]
#[tauri::command]
pub fn updater_download(app: AppHandle) -> Result<(), String> {
  app
    .emit("update-error", json!({ "message": NOT_AVAILABLE_MESSAGE }))
    .map_err(|e| e.to_string())
}

/// `window.updater.installUpdate()`. Nothing to install.
#[cfg(not(feature = "auto-install"))]
#[tauri::command]
pub fn updater_install() -> Result<(), String> {
  Ok(())
}

/// `window.updater.getState()`: without automatic updates, none.
#[cfg(not(feature = "auto-install"))]
#[tauri::command]
pub fn updater_state() -> Result<serde_json::Value, String> {
  Ok(serde_json::Value::Null)
}

/// `window.updater.setSettings()`: without automatic updates, refused.
#[cfg(not(feature = "auto-install"))]
#[tauri::command]
pub fn updater_set_settings(
  check: Option<bool>,
  auto: Option<bool>,
) -> Result<serde_json::Value, String> {
  let _ = (check, auto);
  Err(NOT_AVAILABLE_MESSAGE.into())
}

/// `window.updater.setBusy(busy, reason)`: without automatic updates there
/// is no install to hold back.
#[cfg(not(feature = "auto-install"))]
#[tauri::command]
pub fn updater_set_busy(busy: bool, reason: Option<String>) -> Result<(), String> {
  let _ = (busy, reason);
  Ok(())
}

#[cfg(feature = "auto-install")]
pub use auto::*;

#[cfg(feature = "auto-install")]
mod consent;

/// Start scheduled checks only when the regular bridge starts.
pub fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  #[cfg(feature = "auto-install")]
  auto::schedule(app.clone());
  #[cfg(not(feature = "auto-install"))]
  let _ = app;
  Ok(())
}

// A server response alone says nothing about the page. The bundled site
// registers its navigation listeners from a React effect, sometimes before
// the webview reports the end of the load.
#[derive(Default)]
struct PageHealth {
  loaded: bool,
  interactive: bool,
  generation: u64,
}

impl PageHealth {
  fn ready(&self) -> bool {
    self.loaded && self.interactive
  }

  fn observe(&mut self, signal: PageSignal) -> bool {
    let was_ready = self.ready();
    match signal {
      PageSignal::Started => {
        self.generation = self.generation.wrapping_add(1);
        self.loaded = false;
        self.interactive = false;
      }
      PageSignal::Loaded => self.loaded = true,
      PageSignal::Interactive => self.interactive = true,
    }
    !was_ready && self.ready()
  }
}

pub enum PageSignal {
  Started,
  Loaded,
  Interactive,
}

static PAGE: std::sync::Mutex<PageHealth> = std::sync::Mutex::new(PageHealth {
  loaded: false,
  interactive: false,
  generation: 0,
});

pub fn page_signal(app: &AppHandle, signal: PageSignal) {
  let mut page = PAGE.lock().unwrap_or_else(|e| e.into_inner());
  if page.observe(signal) {
    crate::web_server::log_startup(app, "main page ready");
    #[cfg(feature = "auto-install")]
    auto::web_ready(app, page.generation);
  }
}

#[test]
fn recovery_requires_both_signals_from_the_same_page() {
  use PageSignal::*;
  let mut page = PageHealth::default();
  assert!(!page.observe(Loaded));
  assert!(!page.observe(Started));
  assert!(!page.observe(Interactive));
  assert!(page.observe(Loaded));
  assert!(!page.observe(Interactive));
  assert!(!page.observe(Started));
  assert!(!page.ready());
  assert!(!page.observe(Loaded));
  assert!(page.observe(Interactive));
}

/// The app is quitting (lib.rs, RunEvent::Exit, after the web server and
/// the engine stopped): a clean quit ends the probation; a ready update
/// installs now unless automatic updates are off or the vote hold is on.
pub fn on_exit(app: &AppHandle) {
  #[cfg(feature = "auto-install")]
  auto::on_exit(app);
  #[cfg(not(feature = "auto-install"))]
  let _ = app;
}

/// Unpacked binaries and shared or read-only folders use the download page.
pub fn supports_in_app_updates() -> bool {
  #[cfg(all(feature = "auto-install", target_os = "linux", target_arch = "x86_64"))]
  {
    crate::updates::auto::linux::running()
      .is_ok_and(|path| updater_6529::appimage::AppImage::inspect(&path).is_ok())
  }
  #[cfg(not(all(feature = "auto-install", target_os = "linux", target_arch = "x86_64")))]
  {
    cfg!(all(
      feature = "auto-install",
      any(windows, target_os = "macos")
    ))
  }
}

#[cfg(feature = "auto-install")]
mod auto {
  use crate::updates::auto::apply::Apply;
  use crate::updates::auto::download::Downloader;
  use crate::updates::auto::machine::HEALTHY_SECS;
  use crate::updates::auto::osverify::Os;
  use crate::updates::auto::policy::Platform;
  use crate::updates::auto::run::{Outcome, Updater};
  use crate::updates::auto::status;
  use crate::updates::check::{download_feed, Held};
  use crate::updates::fetch::{held_error_line, load_held, read_held};
  use crate::updates::{feed_url, pq, Trust};
  use serde_json::{json, Value};
  use std::sync::atomic::{AtomicBool, Ordering};
  use std::sync::{Arc, Mutex};
  use std::time::{Duration, Instant};
  use tauri::{AppHandle, Emitter, Manager};

  use super::{check_list, unix_now};

  /// Page actions ("Update now", "Restart to update", settings) closer
  /// together than this are refused (review findings 4 and 8).
  const USER_GAP: Duration = Duration::from_secs(5);
  /// `update-state` from a download at most this often.
  const STATE_EVERY: Duration = Duration::from_secs(1);

  /// The last check: its result and when.
  type LastCheck = (Option<Result<(), crate::updates::Error>>, Option<u64>);

  /// What the running app knows besides the saved state.
  #[derive(Default)]
  struct Rt {
    busy: AtomicBool,
    downloading: Mutex<Option<(u64, u64)>>,
    last: Mutex<LastCheck>,
    last_user: Mutex<Option<Instant>>,
    settings: Mutex<()>,
    work: Arc<Mutex<Work>>,
  }

  /// A wallet request can be reading its profile before it appears in
  /// the forwarder's status. Reserve the whole call, including that read.
  #[derive(Default)]
  struct Work {
    page: Option<String>,
    wallet: usize,
    restarting: bool,
  }

  impl Work {
    fn can_restart(&self, relaunch: bool) -> Result<(), String> {
      if self.restarting {
        return Err("Desktop is already installing an update.".into());
      }
      if self.wallet > 0 {
        return Err("Finish or cancel the wallet request before restarting Desktop.".into());
      }
      if relaunch {
        if let Some(why) = &self.page {
          return Err(format!("{why}. Finish it, then restart to update."));
        }
      }
      Ok(())
    }

    fn reserve(&mut self, relaunch: bool) -> Result<(), String> {
      self.can_restart(relaunch)?;
      self.restarting = true;
      Ok(())
    }
  }

  struct WalletCall(Arc<Mutex<Work>>);

  impl WalletCall {
    fn begin(work: &Arc<Mutex<Work>>) -> Option<Self> {
      let mut state = work.lock().unwrap_or_else(|p| p.into_inner());
      if state.restarting {
        return None;
      }
      state.wallet += 1;
      Some(Self(work.clone()))
    }
  }

  impl Drop for WalletCall {
    fn drop(&mut self) {
      self.0.lock().unwrap_or_else(|p| p.into_inner()).wallet -= 1;
    }
  }

  pub(crate) fn wallet_call<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<impl Send + 'static> {
    WalletCall::begin(&app.try_state::<Rt>()?.work)
  }

  #[cfg(test)]
  pub(crate) fn test_wallet_reservation() -> (impl Send + 'static, impl Fn() -> bool) {
    let work = Arc::new(Mutex::new(Work::default()));
    let call = WalletCall::begin(&work).unwrap();
    (call, move || work.lock().unwrap().can_restart(true).is_ok())
  }

  #[test]
  fn restart_and_wallet_admission_exclude_each_other() {
    let work = Arc::new(Mutex::new(Work::default()));
    let call = WalletCall::begin(&work).unwrap();
    assert!(work.lock().unwrap().reserve(true).is_err());
    assert!(work.lock().unwrap().reserve(false).is_err());
    drop(call);
    work.lock().unwrap().page = Some("Uploading".into());
    assert!(work.lock().unwrap().reserve(true).is_err());
    work.lock().unwrap().page = None;
    work.lock().unwrap().reserve(true).unwrap();
    assert!(WalletCall::begin(&work).is_none());
    work.lock().unwrap().restarting = false;
    assert!(WalletCall::begin(&work).is_some());
  }

  fn rt(app: &AppHandle) -> Option<tauri::State<'_, Rt>> {
    app.try_state::<Rt>()
  }

  /// Refuses a page action that follows the last one too closely.
  fn user_gap(app: &AppHandle) -> Result<(), String> {
    let r = rt(app).ok_or("not ready")?;
    let mut last = r.last_user.lock().unwrap_or_else(|p| p.into_inner());
    if last.is_some_and(|t| t.elapsed() < USER_GAP) {
      return Err("Please wait a moment and try again.".into());
    }
    *last = Some(Instant::now());
    Ok(())
  }

  /// A random number in `0..n` (jitter only; not for secrets).
  fn rng(n: u64) -> u64 {
    use sha2::Digest;
    use std::sync::atomic::AtomicU64;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    if n == 0 {
      return 0;
    }
    let mut h = sha2::Sha256::new();
    let t = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .map(|d| d.as_nanos())
      .unwrap_or(0);
    h.update(t.to_be_bytes());
    h.update(COUNTER.fetch_add(1, Ordering::Relaxed).to_be_bytes());
    h.update(std::process::id().to_be_bytes());
    let d = h.finalize();
    u64::from_be_bytes(d[..8].try_into().unwrap_or([0; 8])) % n
  }

  fn applier(app: &AppHandle) -> Box<dyn Apply> {
    #[cfg(windows)]
    {
      let _ = app;
      Box::new(crate::updates::auto::apply::Nsis)
    }
    #[cfg(target_os = "macos")]
    {
      use crate::updates::auto::apply::{MacSwap, Unsupported};
      match app.path().app_local_data_dir() {
        Ok(dir) => Box::new(MacSwap {
          staging: dir.join("update").join("mac"),
        }),
        Err(_) => Box::new(Unsupported),
      }
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
      use crate::updates::auto::linux::{running, LinuxSwap};
      let _ = app;
      Box::new(LinuxSwap(running()))
    }
    #[cfg(not(any(
      windows,
      target_os = "macos",
      all(target_os = "linux", target_arch = "x86_64")
    )))]
    {
      let _ = app;
      Box::new(crate::updates::auto::apply::Unsupported)
    }
  }

  static OS: Os = Os;

  /// Runs `f` with this app's updater.
  pub(super) fn with_updater<T>(app: &AppHandle, f: impl FnOnce(&Updater<'_>) -> T) -> Option<T> {
    let dir = app.path().app_data_dir().ok()?;
    let local = app.path().app_local_data_dir().ok()?;
    let apply = applier(app);
    let app2 = app.clone();
    let log_line = move |line: &str| log(&app2, line);
    let u = Updater {
      data_dir: dir,
      stage_dir: local,
      list_url: feed_url().to_string(),
      running: app.package_info().version.to_string(),
      channel: crate::updates::channel(),
      platform: Platform::current(),
      check: &OS,
      apply: apply.as_ref(),
      downloader: Downloader::RELEASE,
      log: &log_line,
    };
    Some(f(&u))
  }

  /// The list held, verified again (fetch::load_held).
  fn held_list(app: &AppHandle) -> Option<Held> {
    let dir = app.path().app_data_dir().ok()?;
    load_held(&dir, &Trust::desktop())
  }

  fn held_feed(app: &AppHandle) -> Option<crate::updates::feed::Feed> {
    held_list(app).map(|h| h.feed)
  }

  /// Says in the log, when an install starts, the key that verified the
  /// post-quantum co-signature of the list it installs from (updates::pq: a
  /// list is held only with one). A quit or a press that installs nothing
  /// says nothing.
  fn pq_said(app: &AppHandle, held: &Held) {
    log(
      app,
      &pq::check(&held.json, Trust::desktop().pq_keys).line(held.feed.sequence),
    );
  }

  /// The list held at start, verified again. One that is there but isn't
  /// taken (from rc.6: a list an earlier release kept without a
  /// post-quantum co-signature) is said once in the log. A disk error also
  /// blocks replacements until the floor can be read.
  fn held_at_start(app: &AppHandle) -> Option<crate::updates::feed::Feed> {
    let dir = app.path().app_data_dir().ok()?;
    match read_held(&dir, &Trust::desktop()) {
      Ok(held) => held.map(|h| h.feed),
      Err(e) => {
        log(app, &held_error_line(&e));
        None
      }
    }
  }

  /// The state (U1 to U15) as the page shows it.
  fn state_now(app: &AppHandle) -> Value {
    let feed = held_feed(app);
    let (last, at, dl) = match rt(app) {
      Some(r) => {
        let l = r.last.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let d = *r.downloading.lock().unwrap_or_else(|p| p.into_inner());
        (l.0, l.1, d)
      }
      None => (None, None, None),
    };
    let now = unix_now();
    with_updater(app, |u| {
      let f = u.facts(feed.as_ref(), last, at, dl, now);
      status::state(&u.load(), &f, now)
    })
    .unwrap_or(Value::Null)
  }

  fn emit_state(app: &AppHandle) {
    let _ = app.emit("update-state", state_now(app));
  }

  fn log(app: &AppHandle, line: &str) {
    crate::web_server::log_host(app, &format!("updates: {line}"));
  }

  /// The earliest download time a check outside the schedule found (Unix
  /// seconds; `u64::MAX`: none): the schedule wakes at it (seen in the
  /// macOS rehearsal: a release found by "Check now" waited for the next
  /// hourly check while U6 showed its time).
  static WAKE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

  /// After a check: the automatic update's step. `user`: "Update now".
  /// Some(t): a download is due at `t` (Unix seconds), so the schedule
  /// checks again then rather than at its next hourly check.
  pub fn after_check(
    app: &AppHandle,
    answer: &Result<crate::updates::check::Verdict, crate::updates::Error>,
    user: bool,
  ) -> Option<u64> {
    if let Some(r) = rt(app) {
      *r.last.lock().unwrap_or_else(|p| p.into_inner()) = (
        Some(answer.as_ref().map(|_| ()).map_err(Clone::clone)),
        Some(super::last_fetch().unwrap_or_else(unix_now)),
      );
    }
    let Some(feed) = download_feed(answer, held_feed(app)) else {
      emit_state(app);
      return None;
    };
    let r = rt(app)?;
    if r.busy.swap(true, Ordering::SeqCst) {
      return None;
    }
    let mut last_pct = u64::MAX;
    let mut last_state: Option<Instant> = None;
    let app2 = app.clone();
    let mut progress = move |have: u64, total: u64| {
      if let Some(r) = rt(&app2) {
        *r.downloading.lock().unwrap_or_else(|p| p.into_inner()) = Some((have, total));
      }
      let pct = (have * 100).checked_div(total).unwrap_or(0);
      if pct != last_pct {
        last_pct = pct;
        let _ = app2.emit(
          "update-progress",
          json!({ "percent": pct as f64, "transferred": have, "total": total }),
        );
      }
      if last_state.is_none_or(|t| t.elapsed() >= STATE_EVERY) {
        last_state = Some(Instant::now());
        emit_state(&app2);
      }
    };
    let out = with_updater(app, |u| {
      u.on_list(&feed, unix_now(), user, &mut rng, &mut progress)
    });
    *r.downloading.lock().unwrap_or_else(|p| p.into_inner()) = None;
    r.busy.store(false, Ordering::SeqCst);
    let due = match &out {
      Some(Outcome::Waiting(t)) => Some(*t),
      _ => None,
    };
    if let Some(t) = due {
      WAKE.fetch_min(t, Ordering::SeqCst);
    }
    match out {
      Some(Outcome::Ready(ready)) => {
        log(app, &format!("{} downloaded and checked", ready.version));
        let notes = feed
          .releases
          .iter()
          .find(|x| x.version == ready.version)
          .map(|x| x.notes.clone());
        let _ = app.emit(
          "update-downloaded",
          json!({ "version": ready.version, "releaseNotes": notes, "files": [] }),
        );
      }
      Some(Outcome::Failed(why)) => {
        log(app, &format!("download failed: {why}"));
        let _ = app.emit(
          "update-error",
          json!({ "message": why, "kind": "download" }),
        );
      }
      Some(Outcome::Waiting(t)) => log(app, &format!("download due at {t}")),
      Some(Outcome::Nothing(why)) if user => {
        // The check already reported a locally refused file or a list error.
        let reported = with_updater(app, |u| {
          u.notice(answer).event == crate::updates::notice::ERROR
        });
        if reported != Some(true) {
          let _ = app.emit("update-error", json!({ "message": why, "kind": "refused" }));
        }
      }
      Some(Outcome::Nothing(_)) => {}
      None => {}
    }
    emit_state(app);
    due
  }

  /// The schedule: once 15 to 75 s after start, then once an hour at a
  /// random second, after a failure again in 5 to 15 minutes, three times
  /// (the validator's, R39). With "Check for new releases" off the list is
  /// still fetched quietly, so an unsafe release or a minimum version still
  /// shows (U12, U5); nothing is announced or downloaded (review finding 4;
  /// the validator fetches nothing then). A download due before the next
  /// check wakes the schedule at its time (an urgent release downloads
  /// within 30 minutes, not at the next hourly check).
  pub(super) fn schedule(app: AppHandle) {
    std::thread::Builder::new()
      .name("updates".into())
      .spawn(move || {
        std::thread::sleep(Duration::from_secs(15 + rng(61)));
        let mut failures = 0u32;
        loop {
          WAKE.store(u64::MAX, Ordering::SeqCst);
          let on = with_updater(&app, |u| u.load().check).unwrap_or(true);
          let mut wait = 3600 - unix_now() % 3600 + rng(3600);
          let answer = check_list(&app, on);
          if answer.is_err() && failures < 3 {
            failures += 1;
            wait = 300 + rng(601);
          } else if answer.is_ok() {
            failures = 0;
          }
          if let Some(due) = after_check(&app, &answer, false) {
            wait = crate::updates::auto::machine::wake_for(wait, due, unix_now());
          }
          // Sleep until the next check, or earlier when a check the page
          // started found a download due sooner (WAKE).
          let until = unix_now().saturating_add(wait);
          loop {
            let target = until.min(WAKE.load(Ordering::SeqCst));
            let now = unix_now();
            if now >= target {
              break;
            }
            std::thread::sleep(Duration::from_secs((target - now).min(30)));
          }
        }
      })
      .ok();
  }

  /// Run before opening profiles, accepting wallet requests or starting
  /// services. Only a successful rollback hands startup to another release.
  pub(crate) fn recover(app: &AppHandle) -> bool {
    app.manage(Rt::default());
    #[cfg(feature = "rehearsal")]
    log(app, crate::updates::REHEARSAL_MARK);
    // The probation: what this start means for an install under way,
    // checked against the list held now.
    let feed = held_at_start(app);
    let started = with_updater(app, |u| u.at_start(feed.as_ref(), unix_now()));
    // Rehearsal builds only (hooks.rs): this start fails on purpose, before
    // the web server is ready, unless it is going back.
    if crate::updates::auto::hooks::fail_start(&app.package_info().version.to_string())
      && !matches!(started, Some(Ok(true)))
    {
      log(
        app,
        "rehearsal: this start fails on purpose (DESKTOP_REHEARSAL_FAIL_START)",
      );
      std::process::exit(3);
    }
    finish_recovery(&app.state::<Rt>().work, started, |line| log(app, line))
  }

  fn finish_recovery(
    work: &Mutex<Work>,
    started: Option<Result<bool, String>>,
    log: impl Fn(&str),
  ) -> bool {
    match started {
      Some(Ok(true)) => {
        work.lock().unwrap_or_else(|p| p.into_inner()).restarting = true;
        log("the new release did not run properly: going back");
        true
      }
      Some(Err(e)) => {
        log(&format!("going back failed: {e}"));
        false
      }
      _ => false,
    }
  }

  #[test]
  fn only_a_successful_rollback_blocks_new_work_at_startup() {
    for (started, restored) in [
      (None, false),
      (Some(Ok(false)), false),
      (Some(Err("could not restore".into())), false),
      (Some(Ok(true)), true),
    ] {
      let work = Arc::new(Mutex::new(Work::default()));
      assert_eq!(finish_recovery(&work, started, |_| {}), restored);
      assert_eq!(WalletCall::begin(&work).is_none(), restored);
      assert_eq!(work.lock().unwrap().can_restart(true).is_err(), restored);
    }
  }

  pub fn web_ready(app: &AppHandle, generation: u64) {
    let now = unix_now();
    with_updater(app, |u| u.web_ready(now));
    let app2 = app.clone();
    std::thread::spawn(move || {
      std::thread::sleep(Duration::from_secs(HEALTHY_SECS + 1));
      let page = super::PAGE.lock().unwrap_or_else(|e| e.into_inner());
      if !page.ready() || page.generation != generation || !crate::window::main_window_at_app(&app2)
      {
        return;
      }
      let healthy = with_updater(&app2, |u| u.healthy(unix_now(), false));
      drop(page);
      if healthy == Some(true) {
        log(&app2, "the running release passed its startup check");
        emit_state(&app2);
      }
      // By now an installer that started this app has finished.
      with_updater(&app2, |u| u.tidy());
    });
  }

  pub fn on_exit(app: &AppHandle) {
    let now = unix_now();
    with_updater(app, |u| {
      if super::PAGE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ready()
      {
        u.healthy(now, true);
      }
      if u.load().installs_by_itself(now) {
        if let Some(held) = held_list(app) {
          match install(app, u, &held, now, false) {
            Ok(v) => {
              pq_said(app, &held);
              log(app, &format!("installing {v} at quit"));
            }
            Err(e) => log(app, &format!("not installed at quit: {e}")),
          }
        }
      }
    });
  }

  /// Windows: quit so the installer can replace the app (it starts it
  /// again). On macOS and Linux the new program already occupies the old path.
  ///
  /// Windows, if the quit is slow or stuck (6529bot review of PR #2): the
  /// installer (`/P` here, `/S` at quit) does not wait for it. Tauri's NSIS
  /// script checks the app with the Restart Manager before it copies a file
  /// and, in passive and silent mode, ends it at once (`RmShutdown`,
  /// `RmForceShutdown`; no prompt); Node and the engine run in job objects
  /// that end with the app. The installer is started first and the quit
  /// follows 300 ms later only so the page gets this command's answer.
  fn quit_for_install(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    app.restart();
    #[cfg(target_os = "linux")]
    app.exit(tauri::RESTART_EXIT_CODE);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    app.exit(0);
  }

  /// `window.updater.downloadUpdate()` ("Update now"). Off the main thread.
  #[tauri::command(async)]
  pub fn updater_download(app: AppHandle) -> Result<(), String> {
    user_gap(&app)?;
    // After a failed download "Update now" waits (machine::USER_RETRY): say
    // so to the page instead of doing nothing.
    let now = unix_now();
    if let Some(f) = with_updater(&app, |u| u.load().failed_at).flatten() {
      let at = f.saturating_add(crate::updates::auto::machine::USER_RETRY);
      if now < at {
        return Err(format!(
          "The last download failed. Try again after {}.",
          status::utc(at + 59)
        ));
      }
    }
    tauri::async_runtime::spawn_blocking(move || {
      let answer = check_list(&app, true);
      let _ = after_check(&app, &answer, true);
    });
    Ok(())
  }

  fn install(
    app: &AppHandle,
    u: &Updater<'_>,
    held: &Held,
    now: u64,
    relaunch: bool,
  ) -> Result<String, String> {
    let r = rt(app).ok_or("Desktop is still starting")?;
    let work = || r.work.lock().unwrap_or_else(|p| p.into_inner());
    work().can_restart(relaunch)?;
    if crate::bridge::wallet::signature_pending(app) {
      return Err(
        "A signature request is open. Finish or cancel it, then restart to update.".into(),
      );
    }
    let mut reserved = false;
    let result = u.install_if(
      &held.feed,
      now,
      relaunch,
      || {
        let latest = held_list(app)
          .ok_or("Desktop could not verify the release list. Check for updates again.")?;
        if latest.json != held.json {
          return Err("The release list changed. Check for updates again.".into());
        }
        Ok((latest.feed, unix_now()))
      },
      || {
        work().reserve(relaunch)?;
        reserved = true;
        Ok(())
      },
    );
    if reserved && result.is_err() {
      work().restarting = false;
    }
    result
  }

  /// Keep new wallet requests out until the host quits after installation.
  #[tauri::command(async)]
  pub fn updater_install(app: AppHandle) -> Result<(), String> {
    user_gap(&app)?;
    let held = held_list(&app).ok_or("no release list is held")?;
    let out =
      with_updater(&app, |u| install(&app, u, &held, unix_now(), true)).ok_or("no data folder")?;
    match out {
      Ok(v) => {
        pq_said(&app, &held);
        log(&app, &format!("installing {v} on Restart to update"));
        let app2 = app.clone();
        std::thread::spawn(move || {
          std::thread::sleep(Duration::from_millis(300));
          quit_for_install(&app2);
        });
        Ok(())
      }
      Err(e) => {
        let _ = app.emit("update-error", json!({ "message": e, "kind": "install" }));
        emit_state(&app);
        Err(e)
      }
    }
  }

  /// `window.updater.setBusy(busy, reason)`: the page has work in flight (an
  /// upload, an unsent drop): "Restart to update" is refused with the
  /// reason until it says it is done. Not throttled; installs at quit are
  /// not affected (the page is closing then).
  #[tauri::command]
  pub fn updater_set_busy(
    app: AppHandle,
    busy: bool,
    reason: Option<String>,
  ) -> Result<(), String> {
    let r = rt(&app).ok_or("not ready")?;
    let why = busy.then(|| busy_reason(reason.as_deref()));
    let mut work = r.work.lock().unwrap_or_else(|p| p.into_inner());
    if busy && work.restarting {
      return Err("Desktop is installing an update. Wait for it to restart.".into());
    }
    work.page = why;
    Ok(())
  }

  /// The page's reason, one plain line of at most 120 characters, or a
  /// standard one.
  pub fn busy_reason(reason: Option<&str>) -> String {
    let clean: String = reason
      .unwrap_or("")
      .chars()
      .filter(|c| !c.is_control())
      .take(120)
      .collect();
    let clean = clean.trim();
    if clean.is_empty() {
      "Something is still in progress in 6529 Desktop".into()
    } else {
      clean.to_string()
    }
  }

  /// `window.updater.getState()`: the state, U1 to U15. Off the main thread.
  #[tauri::command(async)]
  pub fn updater_state(app: AppHandle) -> Result<Value, String> {
    Ok(state_now(&app))
  }

  /// `window.updater.setSettings({ check, auto })`: "Check for new
  /// releases" and "Install updates automatically" (R42, R43), at once and
  /// logged. Off the main thread.
  #[tauri::command]
  pub async fn updater_set_settings(
    app: AppHandle,
    locale: Option<String>,
    check: Option<bool>,
    auto: Option<bool>,
  ) -> Result<Value, String> {
    user_gap(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
      let r = rt(&app).ok_or("not ready")?;
      super::consent::apply(
        &r.settings,
        check,
        auto,
        |message| {
          #[cfg(feature = "rehearsal")]
          if crate::updates::auto::hooks::settings_fixture(&app.package_info().version.to_string())
          {
            return true;
          }
          crate::bridge::confirmation::ask(&app, message, locale.as_deref())
        },
        || with_updater(&app, |u| u.set_switches(check, auto)).ok_or("no data folder")?,
      )?;
      let v = state_now(&app);
      let _ = app.emit("update-state", v.clone());
      Ok(v)
    })
    .await
    .map_err(|_| "Could not change the update settings.")?
  }
}
