// OWNER: engine
//
// 6529 Core (the Rust engine from the 6529-client repo) as a supervised,
// long-running child process: `c6529 --data-dir <app data dir>/engine serve`,
// an authenticated loopback API (6529-client docs/serve.md; docs/engine.md
// here).
//
// - Binary: env DESKTOP_ENGINE (debug builds only), else
//   `<resource dir>/engine/c6529(.exe)` (bundled). `client-signer(.exe)` sits
//   next to it, as c6529 expects. A missing or too old engine is a status,
//   never a start-up failure.
// - Start-up (background thread): `c6529 --version` (bounded probe); a build
//   without a version has no serve mode and is reported unavailable. Then the
//   supervisor (engine/supervisor.rs) runs `serve`, reads its ready line
//   (engine/ready.rs), polls `/v1/health` through the one API client
//   (engine/client.rs), and restarts it with capped backoff.
// - The token stays in this process's memory (zeroed on drop). The page gets
//   only `EngineStatus` (`window.api.getEngineStatus()` and the
//   `engine-status` event): never the token, the port or a path.
// - Every engine process runs in a `ChildTree` (job object on Windows, process
//   group plus watchdog on unix) and gets DESKTOP_STDIN_LIFELINE=1 with a stdin
//   pipe; `shutdown` (first thing on app exit) closes stdin, then kills the tree.

pub mod client;
pub mod ready;
pub mod supervisor;
#[cfg(test)]
mod tests_real;

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};

use crate::web_server::{log_host, ChildTree};
use client::EngineClient;
use supervisor::Shared;

/// Dev override: the path of a `c6529` binary. Ignored in release builds.
pub const ENV_ENGINE: &str = "DESKTOP_ENGINE";
/// Layout inside the bundled resource dir (packaging lane).
pub const RESOURCE_ENGINE_DIR: &str = "engine";
/// The engine's profile directory, under the app data dir.
pub const DATA_DIR: &str = "engine";
pub const ENGINE_BIN: &str = if cfg!(windows) { "c6529.exe" } else { "c6529" };
pub const SIGNER_BIN: &str = if cfg!(windows) {
  "client-signer.exe"
} else {
  "client-signer"
};
/// Host event sent to the page with the new `EngineStatus` when it changes.
pub const STATUS_EVENT: &str = "engine-status";
/// Per probe. Generous: the first start of a new binary on Windows may wait
/// for an antivirus scan.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `engine_status` waits for the first status.
const STATUS_WAIT: Duration = Duration::from_secs(25);
/// Bytes kept from each of a probe's stdout and stderr.
const OUTPUT_LIMIT: u64 = 16 * 1024;

/// Host environment variables passed to the engine. Everything else is dropped.
#[cfg(windows)]
const PASSTHROUGH_ENV: &[&str] = &["SystemRoot", "windir", "SystemDrive", "TEMP", "TMP"];
#[cfg(not(windows))]
const PASSTHROUGH_ENV: &[&str] = &["TMPDIR", "LANG", "LC_ALL"];

/// What the page sees. Never the token, the port or a path.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
  /// The engine binary is present and can run the serve mode.
  pub available: bool,
  /// The version it reports (`0.1.0+g<commit>`), if known.
  pub version: Option<String>,
  /// The API version from `/v1/version`, once it has answered.
  pub api_version: Option<u64>,
  /// The engine is up and answering.
  pub running: bool,
  /// How many times the host has restarted it since the app started.
  pub restarts: u32,
  /// Why it is unavailable or not running, or null.
  pub error: Option<String>,
}

impl EngineStatus {
  fn unavailable(why: String) -> Self {
    Self {
      available: false,
      version: None,
      api_version: None,
      running: false,
      restarts: 0,
      error: Some(why),
    }
  }
}

/// Managed state.
pub struct Engine {
  /// `None` until the first status is known.
  status: Mutex<Option<EngineStatus>>,
  changed: Condvar,
  shared: Arc<Shared>,
}

/// The client for the engine API, while the engine is running. Later host
/// features call the engine through this, never from the page.
pub fn client<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<Arc<EngineClient>> {
  app.try_state::<Engine>()?.shared.client()
}

struct AppHost(AppHandle);

impl supervisor::Host for AppHost {
  fn log(&self, line: &str) {
    log_host(&self.0, line);
  }

  fn publish(&self, status: &EngineStatus) {
    let state = self.0.state::<Engine>();
    let changed = match state.status.lock() {
      Ok(mut s) => {
        let changed = s.as_ref() != Some(status);
        *s = Some(status.clone());
        changed
      }
      Err(_) => false,
    };
    state.changed.notify_all();
    if changed {
      let _ = self.0.emit(STATUS_EVENT, status);
    }
  }
}

/// Registers the state and starts the engine on a background thread. Never
/// fails because of the engine itself.
pub fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  let shared = Arc::new(Shared::default());
  app.manage(Engine {
    status: Mutex::new(None),
    changed: Condvar::new(),
    shared: shared.clone(),
  });
  let app_for_selftest = app.clone();
  let app = app.clone();
  std::thread::Builder::new()
    .name("engine".into())
    .spawn(move || {
      let host: Arc<dyn supervisor::Host> = Arc::new(AppHost(app.clone()));
      match prepare(&app, &shared) {
        Ok(settings) => supervisor::run(&settings, &shared, host),
        Err(status) => {
          host.log(&format!("engine: {status:?}"));
          host.publish(&status);
        }
      }
    })?;
  if (cfg!(debug_assertions) || cfg!(feature = "selftest"))
    && std::env::var_os(ENV_SELFTEST).is_some()
  {
    spawn_selftest(app_for_selftest);
  }
  Ok(())
}

/// Finds the binary, checks that it has the serve mode, and builds the
/// supervisor's settings.
fn prepare(app: &AppHandle, shared: &Shared) -> Result<supervisor::Settings, EngineStatus> {
  let dev = if cfg!(debug_assertions) {
    std::env::var_os(ENV_ENGINE).map(PathBuf::from)
  } else {
    None
  };
  let resources = app.path().resource_dir().ok();
  let exe = locate(dev, resources.as_deref()).map_err(EngineStatus::unavailable)?;
  log_host(app, &format!("engine: probing {}", exe.display()));
  let version = probe_version(&exe, shared)?;
  let data_dir = app
    .path()
    .app_data_dir()
    .map_err(|e| EngineStatus::unavailable(format!("no app data directory: {e}")))?
    .join(DATA_DIR);
  log_host(
    app,
    &format!("engine: {version}, profile {}", data_dir.display()),
  );
  Ok(supervisor::Settings::new(
    serve_command(exe, data_dir),
    version,
  ))
}

/// `c6529 --data-dir <dir> serve`, built fresh for every start.
pub fn serve_command(exe: PathBuf, data_dir: PathBuf) -> Box<dyn Fn() -> Command + Send + Sync> {
  Box::new(move || {
    engine_command(
      &exe,
      [
        OsStr::new("--data-dir"),
        data_dir.as_os_str(),
        OsStr::new("serve"),
      ],
    )
  })
}

/// `c6529 --version`: `Ok(version)` for a build with the serve mode, else the
/// page's status. Builds from before `serve` have no `--version` (they answer
/// `c6529: --version needs a value`).
fn probe_version(exe: &Path, shared: &Shared) -> Result<String, EngineStatus> {
  let out = run_bounded(
    engine_command(exe, ["--version"]),
    PROBE_TIMEOUT,
    &shared.child,
    &shared.stop,
  );
  version_from_probe(out)
}

pub fn version_from_probe(out: Result<ProbeOutput, ProbeError>) -> Result<String, EngineStatus> {
  let out = out.map_err(|e| EngineStatus::unavailable(e.describe("the engine")))?;
  if out.success {
    if let Some(version) = parse_version(&out.stdout, "c6529") {
      return Ok(version);
    }
  }
  // c6529 prefixes its own errors with "c6529: ", so that answer proves its
  // main ran: an older build.
  if out.success || out.stderr.trim_start().starts_with("c6529: ") {
    return Err(EngineStatus::unavailable(
      "this engine build is too old: it has no serve mode".into(),
    ));
  }
  Err(EngineStatus::unavailable(format!(
    "the engine exited ({}){}",
    exit_text(out.code),
    first_line(&out.stderr)
  )))
}

/// Debug builds (and release builds with the `selftest` feature, used for
/// packaged test builds): with this variable set, the host makes the loaded page
/// call `window.api.getEngineStatus()` itself, print the answer at the bottom
/// of the page (`#engine-selftest`), and the host reads it back into its log
/// (`engine selftest: {...}`). For WebViews without a DevTools port (WKWebView).
/// `DESKTOP_ENGINE_SELFTEST=watch` keeps reporting every status change.
pub const ENV_SELFTEST: &str = "DESKTOP_ENGINE_SELFTEST";

const SELFTEST_JS: &str = r#"(function () {
  if (location.hostname !== "localhost" || document.getElementById("engine-selftest")) return;
  var pre = document.createElement("pre");
  pre.id = "engine-selftest";
  document.body.appendChild(pre);
  var show = function (status) {
    pre.textContent = "";
    pre.textContent = "engine selftest: " + JSON.stringify({
      api: typeof window.api,
      origin: location.origin,
      title: document.title,
      text: (document.body.innerText || "").length,
      status: status
    });
  };
  if (!window.api || typeof window.api.getEngineStatus !== "function") return show("getEngineStatus missing");
  window.api.getEngineStatus().then(show, function (e) { show("error: " + e); });
  if (typeof window.api.onEngineStatusChange === "function") {
    window.api.onEngineStatusChange(show);
  }
})();"#;

/// The self-test's answer once it is there, else null.
const SELFTEST_READ_JS: &str = r#"(function () {
  var pre = document.getElementById("engine-selftest");
  return pre && pre.textContent ? pre.textContent : null;
})()"#;

fn spawn_selftest(app: AppHandle) {
  let watch = std::env::var(ENV_SELFTEST).is_ok_and(|v| v == "watch");
  let _ = std::thread::Builder::new()
    .name("engine-selftest".into())
    .spawn(move || {
      // Wait for the page, then try a few times: the script does nothing
      // before the app origin has loaded, and nothing once it has run.
      for _ in 0..240 {
        if crate::web_server::status(&app) == crate::web_server::Status::Ready {
          break;
        }
        std::thread::sleep(Duration::from_millis(250));
      }
      let last = Arc::new(Mutex::new(String::new()));
      let rounds = if watch { 600 } else { 20 };
      for _ in 0..rounds {
        std::thread::sleep(Duration::from_secs(1));
        if !watch && !last.lock().map(|l| l.is_empty()).unwrap_or(true) {
          return;
        }
        let Some(window) = crate::main_window(&app) else {
          continue;
        };
        let _ = window.eval(SELFTEST_JS);
        let (app, last) = (app.clone(), last.clone());
        let _ = window.eval_with_callback(SELFTEST_READ_JS, move |text| {
          // `text` is the expression's value as JSON: a string or null.
          if let Ok(Some(line)) = serde_json::from_str::<Option<String>>(&text) {
            if let Ok(mut last) = last.lock() {
              if *last != line {
                log_host(&app, &line);
                *last = line;
              }
            }
          }
        });
      }
      if last.lock().map(|l| l.is_empty()).unwrap_or(true) {
        log_host(&app, "engine selftest: no answer from the page");
      }
    });
}

/// Stops the engine and its process tree: closes its stdin, waits briefly,
/// kills the tree. Safe to call more than once.
pub fn shutdown<R: tauri::Runtime>(app: &AppHandle<R>) {
  if let Some(state) = app.try_state::<Engine>() {
    state.shared.shutdown();
  }
}

/// `window.api.getEngineStatus()`. Waits for the first status if there is
/// none yet.
#[tauri::command]
pub async fn engine_status(app: AppHandle) -> EngineStatus {
  tauri::async_runtime::spawn_blocking(move || wait_for_status(&app, STATUS_WAIT))
    .await
    .unwrap_or_else(|e| EngineStatus::unavailable(format!("engine status: {e}")))
}

fn wait_for_status(app: &AppHandle, limit: Duration) -> EngineStatus {
  let still_starting = || EngineStatus::unavailable("the engine is still starting".into());
  let state = app.state::<Engine>();
  let Ok(guard) = state.status.lock() else {
    return still_starting();
  };
  let status = match state
    .changed
    .wait_timeout_while(guard, limit, |s| s.is_none())
  {
    Ok((s, _)) => s.clone().unwrap_or_else(still_starting),
    Err(_) => still_starting(),
  };
  #[allow(clippy::let_and_return)] // the guard must drop before `state`
  status
}

/// Finds the `c6529` binary: the dev override if given (it must name a file),
/// else the bundled one.
pub fn locate(
  dev_override: Option<PathBuf>,
  resource_dir: Option<&Path>,
) -> Result<PathBuf, String> {
  if let Some(path) = dev_override {
    if !path.is_file() {
      return Err(format!("{ENV_ENGINE} does not name a file"));
    }
    return std::path::absolute(&path).map_err(|e| format!("{ENV_ENGINE}: {e}"));
  }
  let bundled = resource_dir
    .map(|r| r.join(RESOURCE_ENGINE_DIR).join(ENGINE_BIN))
    .filter(|p| p.is_file());
  bundled.ok_or_else(|| "the engine is not bundled with this build".into())
}

/// An engine command with a minimal environment and the engine's own
/// directory as the working directory. Stdio is the caller's choice.
pub fn engine_command<I, S>(exe: &Path, args: I) -> Command
where
  I: IntoIterator<Item = S>,
  S: AsRef<OsStr>,
{
  let mut cmd = Command::new(exe);
  #[cfg(target_os = "linux")]
  if exe.to_str().is_none() {
    use std::os::unix::process::CommandExt;
    cmd.arg0(ENGINE_BIN);
  }
  cmd.args(args).env_clear();
  for key in PASSTHROUGH_ENV {
    if let Some(value) = std::env::var_os(key) {
      cmd.env(key, value);
    }
  }
  if let Some(dir) = exe.parent() {
    cmd.current_dir(dir);
  }
  cmd
}

/// What a finished probe printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOutput {
  pub success: bool,
  /// `None` when killed by a signal.
  pub code: Option<i32>,
  pub stdout: String,
  pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
  Spawn(String),
  Timeout(Duration),
  Stopped,
  Wait(String),
}

impl ProbeError {
  fn describe(&self, what: &str) -> String {
    match self {
      ProbeError::Spawn(e) => format!("could not start {what}: {e}"),
      ProbeError::Timeout(t) => format!("{what} did not answer within {} s", t.as_secs()),
      ProbeError::Stopped => "the app is shutting down".into(),
      ProbeError::Wait(e) => format!("{what}: {e}"),
    }
  }
}

/// Runs `cmd` as a `ChildTree` parked in `slot` (so a concurrent shutdown can
/// kill it), with no stdin, waits at most `timeout`, then kills whatever is
/// left of the tree and returns the captured output.
pub fn run_bounded(
  mut cmd: Command,
  timeout: Duration,
  slot: &Mutex<Option<ChildTree>>,
  stop: &AtomicBool,
) -> Result<ProbeOutput, ProbeError> {
  if stop.load(Ordering::SeqCst) {
    return Err(ProbeError::Stopped);
  }
  cmd
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  let mut tree = ChildTree::spawn(cmd).map_err(|e| ProbeError::Spawn(e.to_string()))?;
  let (tx, rx) = mpsc::channel::<(usize, String)>();
  let readers: [Option<Box<dyn Read + Send>>; 2] = [
    tree
      .child_mut()
      .stdout
      .take()
      .map(|p| Box::new(p) as Box<dyn Read + Send>),
    tree
      .child_mut()
      .stderr
      .take()
      .map(|p| Box::new(p) as Box<dyn Read + Send>),
  ];
  for (i, reader) in readers.into_iter().enumerate() {
    let tx = tx.clone();
    // If the thread cannot start, its sender drops with it and that stream
    // is simply reported empty.
    let _ = std::thread::Builder::new()
      .name("engine-probe-io".into())
      .spawn(move || {
        let mut buf = Vec::new();
        if let Some(r) = reader {
          let _ = r.take(OUTPUT_LIMIT).read_to_end(&mut buf);
        }
        let _ = tx.send((i, String::from_utf8_lossy(&buf).into_owned()));
      });
  }
  drop(tx);
  match slot.lock() {
    // Checked under the lock, so a shutdown either takes the tree or is seen.
    Ok(mut s) if !stop.load(Ordering::SeqCst) => *s = Some(tree),
    Ok(_) => {
      tree.kill();
      return Err(ProbeError::Stopped);
    }
    Err(_) => {
      tree.kill();
      return Err(ProbeError::Wait("engine state poisoned".into()));
    }
  }
  let take_and_kill = || {
    if let Some(mut tree) = slot.lock().ok().and_then(|mut s| s.take()) {
      tree.kill();
    }
  };

  let deadline = Instant::now() + timeout;
  let status = loop {
    if stop.load(Ordering::SeqCst) {
      take_and_kill();
      return Err(ProbeError::Stopped);
    }
    let polled = match slot.lock() {
      Ok(mut s) => match s.as_mut() {
        Some(tree) => tree.child_mut().try_wait(),
        None => return Err(ProbeError::Stopped),
      },
      Err(_) => return Err(ProbeError::Wait("engine state poisoned".into())),
    };
    match polled {
      Ok(Some(status)) => {
        // Reap the direct child and end anything it left running.
        take_and_kill();
        break status;
      }
      Ok(None) if Instant::now() >= deadline => {
        take_and_kill();
        return Err(ProbeError::Timeout(timeout));
      }
      Ok(None) => std::thread::sleep(Duration::from_millis(20)),
      Err(e) => {
        take_and_kill();
        return Err(ProbeError::Wait(e.to_string()));
      }
    }
  };

  let mut out = [String::new(), String::new()];
  let collect_until = Instant::now() + Duration::from_secs(2);
  for _ in 0..2 {
    let left = collect_until.saturating_duration_since(Instant::now());
    match rx.recv_timeout(left) {
      Ok((i, text)) => out[i] = text,
      Err(_) => break,
    }
  }
  let [stdout, stderr] = out;
  Ok(ProbeOutput {
    success: status.success(),
    code: status.code(),
    stdout,
    stderr,
  })
}

/// `"<name> <version>"` on the first line of `stdout`, with a plain version
/// token (digits first; letters, digits, `.`, `+`, `-`; at most 64 chars).
pub fn parse_version(stdout: &str, name: &str) -> Option<String> {
  let line = stdout.lines().next()?.trim();
  let version = line.strip_prefix(name)?.strip_prefix(' ')?.trim();
  let plain = version
    .bytes()
    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'));
  let starts_with_digit = version.bytes().next().is_some_and(|b| b.is_ascii_digit());
  (plain && starts_with_digit && version.len() <= 64).then(|| version.to_string())
}

fn exit_text(code: Option<i32>) -> String {
  code.map_or_else(|| "killed by a signal".into(), |c| format!("code {c}"))
}

fn first_line(text: &str) -> String {
  match text.lines().map(str::trim).find(|l| !l.is_empty()) {
    Some(line) => format!(": {}", line.chars().take(200).collect::<String>()),
    None => String::new(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn out(success: bool, code: i32, stdout: &str, stderr: &str) -> Result<ProbeOutput, ProbeError> {
    Ok(ProbeOutput {
      success,
      code: Some(code),
      stdout: stdout.into(),
      stderr: stderr.into(),
    })
  }

  pub(super) fn temp_dir(name: &str) -> PathBuf {
    let dir =
      std::env::temp_dir().join(format!("desktop-6529-engine-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
  }

  #[test]
  fn locate_prefers_dev_override_then_bundle() {
    let dir = temp_dir("locate");
    let engine_dir = dir.join(RESOURCE_ENGINE_DIR);
    std::fs::create_dir_all(&engine_dir).unwrap();
    assert_eq!(
      locate(None, Some(&dir)).unwrap_err(),
      "the engine is not bundled with this build"
    );
    assert!(locate(None, None).is_err());
    std::fs::write(engine_dir.join(ENGINE_BIN), "").unwrap();
    assert_eq!(
      locate(None, Some(&dir)).unwrap(),
      engine_dir.join(ENGINE_BIN)
    );
    let dev = dir.join("dev-c6529");
    assert!(locate(Some(dev.clone()), Some(&dir))
      .unwrap_err()
      .contains(ENV_ENGINE));
    std::fs::write(&dev, "").unwrap();
    assert_eq!(locate(Some(dev.clone()), Some(&dir)).unwrap(), dev);
    assert!(
      locate(Some(dir.clone()), None).is_err(),
      "a directory is not a binary"
    );
    std::fs::remove_dir_all(&dir).unwrap();
  }

  #[test]
  fn versions() {
    assert_eq!(
      parse_version("client-signer 0.1.0\n", "client-signer").as_deref(),
      Some("0.1.0")
    );
    assert_eq!(
      parse_version("c6529 1.2.3-rc.1+g62aa12e\r\nmore", "c6529").as_deref(),
      Some("1.2.3-rc.1+g62aa12e")
    );
    assert_eq!(parse_version("client-signer 0.1.0", "c6529"), None);
    assert_eq!(parse_version("c65290.1.0", "c6529"), None);
    assert_eq!(parse_version("c6529 <script>", "c6529"), None);
    assert_eq!(parse_version("c6529 v1", "c6529"), None);
    assert_eq!(parse_version("", "c6529"), None);
    assert_eq!(
      parse_version(&format!("c6529 1{}", "0".repeat(64)), "c6529"),
      None
    );
  }

  #[test]
  fn probe_accepts_a_serve_capable_build() {
    assert_eq!(
      version_from_probe(out(true, 0, "c6529 0.1.0+g4d2198cd53d0\n", "")).as_deref(),
      Ok("0.1.0+g4d2198cd53d0")
    );
  }

  #[test]
  fn probe_reports_old_builds_unavailable() {
    // What c6529 printed before `--version` and `serve` existed.
    let s = version_from_probe(out(false, 1, "", "c6529: --version needs a value\n")).unwrap_err();
    assert_eq!(
      s,
      EngineStatus::unavailable("this engine build is too old: it has no serve mode".into())
    );
    let s = version_from_probe(out(true, 0, "usage: ...\n", "")).unwrap_err();
    assert!(s.error.unwrap().contains("too old"));
  }

  #[test]
  fn probe_failures_are_unavailable() {
    let s = version_from_probe(Err(ProbeError::Timeout(PROBE_TIMEOUT))).unwrap_err();
    assert_eq!(
      s.error.as_deref(),
      Some("the engine did not answer within 10 s")
    );
    let s = version_from_probe(Err(ProbeError::Spawn("denied".into()))).unwrap_err();
    assert_eq!(
      s.error.as_deref(),
      Some("could not start the engine: denied")
    );
    let s = version_from_probe(out(false, -1073741515, "", "")).unwrap_err();
    assert!(!s.available && !s.running);
    assert_eq!(
      s.error.as_deref(),
      Some("the engine exited (code -1073741515)")
    );
    let s = version_from_probe(out(false, 101, "", "\n thread main panicked\n")).unwrap_err();
    assert_eq!(
      s.error.as_deref(),
      Some("the engine exited (code 101): thread main panicked")
    );
  }

  #[test]
  fn status_serializes_for_the_page() {
    // Backward compatible: the three original fields keep their names.
    let json = serde_json::to_value(EngineStatus::unavailable("x".into())).unwrap();
    assert_eq!(
      json,
      serde_json::json!({
        "available": false, "version": null, "apiVersion": null,
        "running": false, "restarts": 0, "error": "x"
      })
    );
  }

  fn shell(script: &str) -> Command {
    if cfg!(windows) {
      let mut c = Command::new("cmd");
      c.args(["/C", script]);
      c
    } else {
      let mut c = Command::new("sh");
      c.args(["-c", script]);
      c
    }
  }

  fn sleeper() -> Command {
    // A shell with a child of its own, so the whole tree must be killed.
    shell(if cfg!(windows) {
      "ping -n 30 127.0.0.1 >NUL"
    } else {
      "sleep 30; true"
    })
  }

  #[test]
  fn run_bounded_captures_output() {
    let slot = Mutex::new(None);
    let stop = AtomicBool::new(false);
    let script = if cfg!(windows) {
      "echo c6529 9.9.9& echo oops 1>&2& exit 3"
    } else {
      "echo c6529 9.9.9; echo oops >&2; exit 3"
    };
    let o = run_bounded(shell(script), PROBE_TIMEOUT, &slot, &stop).unwrap();
    assert!(!o.success);
    assert_eq!(o.code, Some(3));
    assert_eq!(parse_version(&o.stdout, "c6529").as_deref(), Some("9.9.9"));
    assert_eq!(o.stderr.trim(), "oops");
    assert!(slot.lock().unwrap().is_none(), "the slot is emptied");
  }

  #[test]
  fn run_bounded_times_out_and_kills() {
    let slot = Mutex::new(None);
    let stop = AtomicBool::new(false);
    let started = Instant::now();
    let r = run_bounded(sleeper(), Duration::from_millis(400), &slot, &stop);
    assert_eq!(r, Err(ProbeError::Timeout(Duration::from_millis(400))));
    // The kill also closed the pipes held by the grandchild, or this would
    // have waited for it.
    assert!(
      started.elapsed() < Duration::from_secs(8),
      "{:?}",
      started.elapsed()
    );
    assert!(slot.lock().unwrap().is_none());
  }

  #[test]
  fn run_bounded_stops_on_shutdown() {
    let slot = Mutex::new(None);
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
      s.spawn(|| {
        std::thread::sleep(Duration::from_millis(300));
        stop.store(true, Ordering::SeqCst);
      });
      let r = run_bounded(sleeper(), PROBE_TIMEOUT, &slot, &stop);
      assert_eq!(r, Err(ProbeError::Stopped));
    });
    assert!(slot.lock().unwrap().is_none());
  }

  #[test]
  fn run_bounded_missing_binary() {
    let slot = Mutex::new(None);
    let stop = AtomicBool::new(false);
    let missing = temp_dir("missing").join(ENGINE_BIN);
    let r = run_bounded(
      engine_command(&missing, ["--version"]),
      PROBE_TIMEOUT,
      &slot,
      &stop,
    );
    assert!(matches!(r, Err(ProbeError::Spawn(_))), "{r:?}");
  }
}
