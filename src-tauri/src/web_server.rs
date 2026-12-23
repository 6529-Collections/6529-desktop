// OWNER: scaffold.
//
// Runs the website's Next.js production server as a supervised child process:
//
//   <node> <web dir>/server.js     with PORT=<port>, HOSTNAME=127.0.0.1
//
// - Web dir: env DESKTOP_WEB_DIR, else `<resource dir>/web` (bundled).
// - Node:    env DESKTOP_NODE, else `<resource dir>/node/node(.exe)` (bundled),
//            else (debug builds only) `node` on PATH.
// - Port:    a new installation chooses 6529 or a free port in 3000-8000.
//            Reuse it for sign-in and chat keys at http://localhost:<port>.
// - The child gets a minimal environment, its output goes to
//   `<app log dir>/web-server.log`, and it must announce the port on its own
//   stdout after binding every available loopback. The host checks those HTTP paths.
// - On exit the whole process tree is killed: a Windows job object with
//   KILL_ON_JOB_CLOSE (also fires if the host crashes), a process group on unix.
// - The child must not outlive the host, even when the host is killed with
//   SIGKILL or crashes (docs/child-lifeline.md): on unix every `ChildTree` has
//   a watchdog that kills the child's process group when the host's end of a
//   pipe closes, and the Node child gets a stdin pipe with
//   DESKTOP_STDIN_LIFELINE=1, whose EOF tells `server.js` to exit at once.
//   SIGTERM/SIGINT/SIGHUP to the host run the normal quit path (signals.rs).
// - If anything fails, the main window shows the built-in error page.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Manager};

pub(crate) mod exit_notice;
mod origin;
mod readiness;
pub(crate) use origin::ERROR_DATA_DIR;
pub use origin::{pick_port, FALLBACK_PORTS, PREFERRED_PORT};
use readiness::Listeners;
pub const ENTRY_FILE: &str = "server.js";
pub const ENV_WEB_DIR: &str = "DESKTOP_WEB_DIR";
pub const ENV_NODE: &str = "DESKTOP_NODE";
/// Layout inside the bundled resource dir (packaging and web-bundle lanes).
pub const RESOURCE_WEB_DIR: &str = "web";
pub const RESOURCE_NODE: &str = if cfg!(windows) {
  "node/node.exe"
} else {
  "node/bin/node"
};
const LOG_FILE: &str = "web-server.log";
const PREVIOUS_LOG_FILE: &str = "web-server.previous.log";
const READY_TIMEOUT: Duration = Duration::from_secs(60);
/// Connect timeout of the readiness probe. Windows reports a refused loopback
/// connection only after about 2 s (it retries the SYN), so every probe made
/// before the server listens costs the whole timeout; with 500 ms the window
/// learnt that the server was up up to 650 ms late. A listening loopback
/// socket accepts at once (in the kernel), so a short timeout is enough; a
/// probe that times out is simply repeated.
const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_millis(100);
/// Pause between readiness probes.
const PROBE_INTERVAL: Duration = Duration::from_millis(50);
/// Tells `server.js` that stdin is the host's lifeline: exit on EOF
/// (docs/child-lifeline.md).
pub const ENV_STDIN_LIFELINE: &str = "DESKTOP_STDIN_LIFELINE";

/// Host environment variables passed through to the Node child. Everything
/// else is dropped.
#[cfg(windows)]
const PASSTHROUGH_ENV: &[&str] = &[
  "SystemRoot",
  "windir",
  "SystemDrive",
  "TEMP",
  "TMP",
  "USERPROFILE",
  "APPDATA",
  "LOCALAPPDATA",
  "ProgramData",
  "NUMBER_OF_PROCESSORS",
  "PROCESSOR_ARCHITECTURE",
];
#[cfg(not(windows))]
const PASSTHROUGH_ENV: &[&str] = &["HOME", "TMPDIR", "LANG", "LC_ALL", "TZ"];

/// Fixed environment for the child. The web-bundle lane may add entries here.
const CHILD_ENV: &[(&str, &str)] = &[("NODE_ENV", "production"), ("NEXT_TELEMETRY_DISABLED", "1")];

/// Where the web server is in its life.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "camelCase")]
pub enum Status {
  Starting,
  Ready,
  Failed(String),
  Stopped,
}

/// Managed state. Other modules read the port with [`port`].
pub struct WebServer {
  port: u16,
  status: Mutex<Status>,
  child: Mutex<Option<ChildTree>>,
  #[cfg(target_os = "linux")]
  startup_page_loaded: AtomicBool,
  shutting_down: AtomicBool,
  exit_signal: Mutex<exit_notice::Interrupt>,
}

/// The port chosen for http://localhost:<port>. Panics if called before setup.
pub fn port<R: tauri::Runtime>(app: &AppHandle<R>) -> u16 {
  app.state::<WebServer>().port
}

pub fn status<R: tauri::Runtime>(app: &AppHandle<R>) -> Status {
  let state = app.state::<WebServer>();
  let status = state
    .status
    .lock()
    .map(|s| s.clone())
    .unwrap_or(Status::Stopped);
  #[allow(clippy::let_and_return)] // the guard must drop before `state`
  status
}

/// Chooses and remembers the port and registers the managed state. Fast; call
/// from setup before building the window.
pub fn init(app: &AppHandle) -> Result<u16, String> {
  let data = app.path().app_data_dir().map_err(|_| origin::UNREADABLE)?;
  let local = app
    .path()
    .app_local_data_dir()
    .map_err(|_| origin::UNREADABLE)?;
  // WKWebView keeps its storage outside the app data folder.
  #[cfg(target_os = "macos")]
  let webkit = Some(
    app
      .path()
      .home_dir()
      .map_err(|_| origin::UNREADABLE)?
      .join("Library/WebKit")
      .join(&app.config().identifier),
  );
  #[cfg(not(target_os = "macos"))]
  let webkit: Option<PathBuf> = None;
  let port = origin::resolve(
    &data,
    &local,
    webkit.as_deref(),
    seed(),
    port_is_free,
    |line| log_host(app, line),
  )?;
  app.manage(WebServer {
    port,
    status: Mutex::new(Status::Starting),
    child: Mutex::new(None),
    #[cfg(target_os = "linux")]
    startup_page_loaded: AtomicBool::new(false),
    shutting_down: AtomicBool::new(false),
    exit_signal: Mutex::default(),
  });
  Ok(port)
}

/// How long the web server thread waits for the main window to exist before
/// it gives up pointing it anywhere (the window is built right after the
/// server thread starts, in the same setup call).
const WINDOW_WAIT: Duration = Duration::from_secs(30);

/// Starts the web server on a background thread, then points the main window
/// at it, or at the built-in error page if it fails. May be called before the
/// main window is built: the thread waits for the window (see [`WINDOW_WAIT`]).
pub fn start_in_background(app: AppHandle) {
  std::thread::Builder::new()
    .name("web-server".into())
    .spawn(move || {
      let port = port(&app);
      let started = start(&app, port).and_then(|()| {
        let window = wait_for_main_window(&app).ok_or("the main window did not open")?;
        #[cfg(target_os = "linux")]
        wait_for_startup_page(&app)?;
        child_running(&app, &app.state::<WebServer>())?;
        Ok(window)
      });
      match started {
        Ok(window) => {
          set_status(&app, Status::Ready);
          log_host(&app, &format!("ready at http://localhost:{port}/"));
          log_startup(&app, "web server answering");
          if window
            .navigate(crate::window::app_origin_url(port))
            .is_err()
          {
            return fail(&app, "The main page could not open");
          }
          supervise(&app);
        }
        Err(err) => {
          let _ = wait_for_main_window(&app);
          fail(&app, &err);
        }
      }
    })
    .expect("spawn web-server thread");
}

/// The main window, once setup has built it (polled; `None` after
/// [`WINDOW_WAIT`] or when the app is shutting down).
fn wait_for_main_window(app: &AppHandle) -> Option<tauri::WebviewWindow> {
  let deadline = Instant::now() + WINDOW_WAIT;
  loop {
    if let Some(window) = crate::main_window(app) {
      return Some(window);
    }
    if Instant::now() >= deadline
      || app
        .state::<WebServer>()
        .shutting_down
        .load(Ordering::SeqCst)
    {
      return None;
    }
    std::thread::sleep(Duration::from_millis(10));
  }
}

// WebKitGTK can leave the startup page on screen if a fast local server
// triggers a second navigation while the first one is still pending.
// Wait on the server thread. The UI thread delivers the load event.
#[cfg(target_os = "linux")]
pub(crate) fn startup_page_loaded(app: &AppHandle) {
  let state = app.state::<WebServer>();
  if !state.startup_page_loaded.swap(true, Ordering::Release) {
    log_startup(app, "startup page loaded");
  }
}

#[cfg(target_os = "linux")]
fn wait_for_startup_page(app: &AppHandle) -> Result<(), &'static str> {
  let state = app.state::<WebServer>();
  let deadline = Instant::now() + WINDOW_WAIT;
  while !state.startup_page_loaded.load(Ordering::Acquire) {
    if Instant::now() >= deadline || state.shutting_down.load(Ordering::SeqCst) {
      return Err("The startup page did not load");
    }
    std::thread::sleep(Duration::from_millis(10));
  }
  Ok(())
}

/// Kills the web server's whole process tree. Safe to call more than once.
pub fn shutdown<R: tauri::Runtime>(app: &AppHandle<R>) {
  let Some(state) = app.try_state::<WebServer>() else {
    return;
  };
  state.shutting_down.store(true, Ordering::SeqCst);
  if let Ok(signal) = state.exit_signal.lock() {
    exit_notice::interrupt(&signal);
  }
  if let Ok(mut child) = state.child.lock() {
    if let Some(mut tree) = child.take() {
      tree.kill();
    }
  }
  if let Ok(mut status) = state.status.lock() {
    *status = Status::Stopped;
  };
}

/// Starts this run's log: the previous run's `web-server.log` becomes
/// `web-server.previous.log`. Call first in setup, before anything logs, so
/// the start-up lines (credential service, API endpoint, title bar mode, deep
/// links) land in this run's log. (They used to be written to the old log and
/// then moved away with it when the web server thread rotated the log.)
pub fn start_log<R: tauri::Runtime>(app: &AppHandle<R>) {
  if let Ok(dir) = app.path().app_log_dir() {
    let _ = fs::create_dir_all(&dir);
    let _ = fs::rename(dir.join(LOG_FILE), dir.join(PREVIOUS_LOG_FILE));
  }
}

/// When the host process started its `run()`, for the start-up timings.
static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Records the start of the app. Call once, first thing in `run()`.
pub fn mark_process_start() {
  let _ = STARTED.set(Instant::now());
}

/// Logs a start-up milestone with the milliseconds since `run()` began, e.g.
/// `startup: window shown +412 ms` (docs/dev.md "Start-up timings").
pub fn log_startup<R: tauri::Runtime>(app: &AppHandle<R>, milestone: &str) {
  let ms = STARTED.get().map_or(0, |t| t.elapsed().as_millis());
  log_host(app, &format!("startup: {milestone} +{ms} ms"));
}

// Host lines and both child pipes share one limit. Keep draining the pipes
// when the file fills so logging cannot stall the server.
struct LimitedLog(fs::File);

const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;
impl Write for LimitedLog {
  fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let left = MAX_LOG_BYTES.saturating_sub(self.0.metadata()?.len()) as usize;
    self.0.write_all(&bytes[..left.min(bytes.len())])?;
    Ok(bytes.len())
  }
  fn flush(&mut self) -> std::io::Result<()> {
    self.0.flush()
  }
}

#[test]
fn log_limit_still_accepts_child_output() {
  let path = std::env::temp_dir().join(format!("desktop-log-limit-{}", std::process::id()));
  let mut log = LimitedLog(
    OpenOptions::new()
      .create(true)
      .append(true)
      .open(&path)
      .unwrap(),
  );
  log.write_all(&vec![0; MAX_LOG_BYTES as usize - 1]).unwrap();
  log.write_all(b"more").unwrap();
  assert_eq!(log.0.metadata().unwrap().len(), MAX_LOG_BYTES);
  drop(log);
  fs::remove_file(path).unwrap();
}

/// Appends a host line to the web server log (and stderr in debug builds).
pub fn log_host<R: tauri::Runtime>(app: &AppHandle<R>, line: &str) {
  if cfg!(debug_assertions) {
    eprintln!("[6529 Desktop] {line}");
  }
  if let Ok(dir) = app.path().app_log_dir() {
    if let Ok(file) = OpenOptions::new()
      .create(true)
      .append(true)
      .open(dir.join(LOG_FILE))
    {
      let _ = LimitedLog(file).write_all(format!("[desktop {}] {line}\n", unix_secs()).as_bytes());
    }
  }
}

fn set_status(app: &AppHandle, status: Status) {
  if let Ok(mut s) = app.state::<WebServer>().status.lock() {
    *s = status;
  }
}

fn fail(app: &AppHandle, err: &str) {
  crate::bridge::updater::page_signal(app, crate::bridge::updater::PageSignal::Started);
  log_host(app, &format!("web server failed: {err}"));
  set_status(app, Status::Failed(err.to_string()));
  shutdown_child_only(app);
  let logs = app
    .path()
    .app_log_dir()
    .map(|d| d.display().to_string())
    .unwrap_or_default();
  crate::window::show_error(
    app,
    &format!("{err}\n\nLogs: {logs}"),
    origin::is_port_error(port(app), err),
  );
}

fn shutdown_child_only(app: &AppHandle) {
  if let Ok(mut child) = app.state::<WebServer>().child.lock() {
    if let Some(mut tree) = child.take() {
      tree.kill();
    }
  }
}

/// Watches the child after it is ready and reports an unexpected exit.
fn supervise(app: &AppHandle) {
  let state = app.state::<WebServer>();
  // Register while the slot owns the unreaped child, then release the
  // lock before waiting. No separate waiter survives a restart.
  let Some(mut observer) = state.child.lock().ok().and_then(|slot| {
    slot
      .as_ref()
      .map(|tree| exit_notice::Observer::new(&tree.child))
  }) else {
    return;
  };
  *state.exit_signal.lock().unwrap_or_else(|e| e.into_inner()) = observer.signal();
  while !state.shutting_down.load(Ordering::SeqCst) {
    if !observer.wait(Duration::from_secs(1)) {
      std::thread::sleep(Duration::from_millis(500));
    }
    if state.shutting_down.load(Ordering::SeqCst) {
      return;
    }
    let exited = match state.child.lock() {
      Ok(mut guard) => match guard.as_mut() {
        Some(tree) => tree.child.try_wait().ok().flatten(),
        None => return,
      },
      Err(_) => return,
    };
    if let Some(code) = exited {
      if !state.shutting_down.load(Ordering::SeqCst) {
        fail(
          app,
          &format!("the web server stopped unexpectedly ({code})"),
        );
      }
      return;
    }
  }
}

/// Paths the child needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebPaths {
  pub web_dir: PathBuf,
  pub entry: PathBuf,
  pub node: PathBuf,
}

/// Finds the web bundle and Node binary (see the module comment).
pub fn locate(app: &AppHandle) -> Result<WebPaths, String> {
  let resources = app.path().resource_dir().ok();
  let web_dir = match std::env::var_os(ENV_WEB_DIR) {
    Some(dir) => PathBuf::from(dir),
    None => resources
      .as_ref()
      .map(|r| r.join(RESOURCE_WEB_DIR))
      .ok_or("no resource directory for the web bundle")?,
  };
  let entry = entry_in(&web_dir)?;
  let node = match std::env::var_os(ENV_NODE) {
    Some(node) => PathBuf::from(node),
    None => {
      let bundled = resources.as_ref().map(|r| r.join(RESOURCE_NODE));
      match bundled {
        Some(path) if path.is_file() => path,
        _ if cfg!(debug_assertions) => {
          PathBuf::from(if cfg!(windows) { "node.exe" } else { "node" })
        }
        _ => return Err("the bundled Node runtime is missing".into()),
      }
    }
  };
  let web_dir = std::path::absolute(&web_dir).map_err(|e| format!("web bundle directory: {e}"))?;
  Ok(WebPaths {
    web_dir,
    entry,
    node,
  })
}

/// Path guard: `<dir>/server.js` must exist and resolve (after symlinks)
/// inside `dir`. Returns the absolute, non-canonical path (Windows verbatim
/// paths from `canonicalize` confuse Node's `__dirname`).
pub fn entry_in(dir: &Path) -> Result<PathBuf, String> {
  let root = fs::canonicalize(dir)
    .map_err(|e| format!("the web bundle is missing ({}: {e})", dir.display()))?;
  let entry = fs::canonicalize(root.join(ENTRY_FILE))
    .map_err(|e| format!("the web bundle has no {ENTRY_FILE} ({e})"))?;
  if !entry.starts_with(&root) || !entry.is_file() {
    return Err(format!(
      "{ENTRY_FILE} must be a file inside the web bundle directory"
    ));
  }
  std::path::absolute(dir.join(ENTRY_FILE)).map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
fn linux_node_paths(cmd: &mut Command, paths: &mut WebPaths) {
  use std::os::unix::process::CommandExt;

  // Node decodes argv as UTF-8.
  let raw = paths.entry.to_str().is_none();
  if raw
    || paths
      .entry
      .canonicalize()
      .is_ok_and(|entry| entry.to_str().is_none())
  {
    cmd
      .arg0("node")
      .args(["--preserve-symlinks", "--preserve-symlinks-main"]);
    if raw {
      paths.web_dir = PathBuf::from("/proc/self/cwd");
      paths.entry = paths.web_dir.join(ENTRY_FILE);
    }
  }
}

fn start(app: &AppHandle, port: u16) -> Result<(), String> {
  let paths = locate(app)?;
  let log_dir = app.path().app_log_dir().map_err(|e| e.to_string())?;
  fs::create_dir_all(&log_dir).map_err(|e| format!("log directory: {e}"))?;
  let log_path = log_dir.join(LOG_FILE);
  let log = OpenOptions::new()
    .create(true)
    .append(true)
    .open(&log_path)
    .map_err(|e| format!("log file: {e}"))?;
  log_host(
    app,
    &format!(
      "starting {} {} on port {port}",
      paths.node.display(),
      paths.entry.display()
    ),
  );

  let mut cmd = Command::new(&paths.node);
  cmd.current_dir(&paths.web_dir);
  #[cfg(target_os = "linux")]
  let mut paths = paths;
  #[cfg(target_os = "linux")]
  linux_node_paths(&mut cmd, &mut paths);
  cmd
    .arg(&paths.entry)
    // The lifeline: the host keeps the write end (in `Child::stdin`) open for
    // as long as it lives and never writes to it.
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .env_clear();
  for key in PASSTHROUGH_ENV {
    if let Some(value) = std::env::var_os(key) {
      cmd.env(key, value);
    }
  }
  for (key, value) in CHILD_ENV {
    cmd.env(key, value);
  }
  cmd
    .env("PORT", port.to_string())
    .env("HOSTNAME", "127.0.0.1")
    .env(ENV_STDIN_LIFELINE, "1")
    .env("DESKTOP_RENDERER_DIR", &paths.web_dir);
  // wallet-forwarding: the public address of this run's request-signing key,
  // served to the browser page by GET /browser-connector/signer.
  if let Some(signer) = crate::bridge::wallet::signer_address(app) {
    cmd.env(crate::bridge::wallet::ENV_SIGNER, signer);
  }

  let expected = startup_listeners(port, TcpListener::bind)
    .map_err(|kind| origin::unavailable(port, kind, |line| log_host(app, line)))?;
  let mut tree =
    ChildTree::spawn(cmd).map_err(|e| format!("could not start {}: {e}", paths.node.display()))?;
  let mut stderr = tree
    .child_mut()
    .stderr
    .take()
    .expect("piped web server stderr");
  let mut errors = LimitedLog(log.try_clone().map_err(|e| e.to_string())?);
  std::thread::Builder::new()
    .name("web-server-errors".into())
    .spawn(move || {
      let mut buf = [0; 8192];
      while let Ok(n) = stderr.read(&mut buf) {
        if n == 0 {
          break;
        }
        let _ = errors.write_all(&buf[..n]);
      }
    })
    .map_err(|e| format!("Cannot read web server errors ({e})"))?;
  let stdout = tree
    .child_mut()
    .stdout
    .take()
    .expect("piped web server stdout");
  let state = app.state::<WebServer>();
  *state
    .child
    .lock()
    .map_err(|_| "the web server stopped working")? = Some(tree);

  let announced = Arc::new(std::sync::OnceLock::new());
  let signal = announced.clone();
  std::thread::Builder::new()
    .name("web-server-output".into())
    .spawn(move || {
      let _ = readiness::relay(stdout, LimitedLog(log), port, &signal);
    })
    .map_err(|e| format!("can't read the web server's output: {e}"))?;

  let deadline = Instant::now() + READY_TIMEOUT;
  loop {
    if readiness::check(
      announced.get().copied(),
      || child_running(app, &state),
      |reported| {
        http_answers(port, expected, reported, TcpListener::bind, answers_on).map_err(|why| {
          log_host(app, why);
          "the web server stopped working".to_string()
        })
      },
    )? {
      return Ok(());
    }
    if Instant::now() >= deadline {
      return Err(format!(
        "the web server did not answer within {} seconds",
        READY_TIMEOUT.as_secs()
      ));
    }
    std::thread::sleep(PROBE_INTERVAL);
  }
}

fn child_running(app: &AppHandle, state: &WebServer) -> Result<(), String> {
  if state.shutting_down.load(Ordering::SeqCst) {
    return Err("the app is shutting down".into());
  }
  let mut guard = state
    .child
    .lock()
    .map_err(|_| "the web server stopped working")?;
  let child = guard.as_mut().ok_or("the web server has stopped")?;
  if let Some(code) = child.child.try_wait().map_err(|e| e.to_string())? {
    if let Err(kind) = port_is_free(state.port) {
      return Err(origin::unavailable(state.port, kind, |line| {
        log_host(app, line)
      }));
    }
    if code.code() == Some(2) {
      return Err(origin::busy(state.port));
    }
    return Err(format!(
      "the web server exited before it was ready ({code})"
    ));
  }
  Ok(())
}

// Do not send HTTP to a listener that the child never claimed. For IPv4
// alone, independently confirm IPv6 absence before and after the child binds.
fn http_answers<T>(
  port: u16,
  expected: Listeners,
  reported: Listeners,
  bind: impl FnOnce(SocketAddr) -> std::io::Result<T>,
  probe: impl Fn(SocketAddr) -> bool,
) -> Result<bool, &'static str> {
  let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
  match reported {
    Listeners::Ipv4Only => {
      if expected != reported || !matches!(bind(v6), Err(e) if ipv6_absent(&e)) {
        return Err("READY4 refused: IPv6 loopback absence not confirmed");
      }
    }
    Listeners::Both if expected != reported => {
      return Err("READY refused: loopback availability changed")
    }
    Listeners::Both => {}
  }
  Ok(
    probe(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
      && (reported == Listeners::Ipv4Only || probe(v6)),
  )
}

fn answers_on(addr: SocketAddr) -> bool {
  let port = addr.port();
  let Ok(mut stream) = TcpStream::connect_timeout(&addr, PROBE_CONNECT_TIMEOUT) else {
    return false;
  };
  let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
  let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
  if stream.write_all(probe_request(port).as_bytes()).is_err() {
    return false;
  }
  let mut head = [0u8; 12];
  let mut read = 0;
  while read < head.len() {
    match stream.read(&mut head[read..]) {
      Ok(0) | Err(_) => break,
      Ok(n) => read += n,
    }
  }
  is_http_status_line(&head[..read])
}

/// Readiness probe path: a static file from the bundle's public/ folder.
/// Not /favicon.ico: the website has none, so that path falls through to the
/// /[user] profile route, and every probe rendered a profile page for the
/// handle "favicon.ico" with two API calls to the backend.
pub const READY_PROBE_PATH: &str = "/favicon.svg";

fn probe_request(port: u16) -> String {
  format!("GET {READY_PROBE_PATH} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n")
}

fn is_http_status_line(head: &[u8]) -> bool {
  head.len() >= 12 && head.starts_with(b"HTTP/1.") && head[9..12].iter().all(u8::is_ascii_digit)
}

// Only an absent address or unsupported address family/protocol can
// exempt ::1. A busy or permission-denied socket must never qualify.
fn ipv6_absent(error: &std::io::Error) -> bool {
  let Some(code) = error.raw_os_error() else {
    return matches!(
      error.kind(),
      std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
    );
  };
  #[cfg(windows)]
  // WSAEAFNOSUPPORT, WSAEPROTONOSUPPORT, WSAEADDRNOTAVAIL.
  let absent = matches!(code, 10047 | 10043 | 10049);
  #[cfg(unix)]
  let absent = matches!(
    code,
    libc::EAFNOSUPPORT | libc::EPROTONOSUPPORT | libc::EADDRNOTAVAIL
  );
  absent
}

fn available_listeners<T>(
  port: u16,
  bind: impl Fn(SocketAddr) -> std::io::Result<T>,
) -> Result<Listeners, std::io::ErrorKind> {
  let _v4 = bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).map_err(|e| e.kind())?;
  match bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port))) {
    Ok(_) => Ok(Listeners::Both),
    Err(e) if ipv6_absent(&e) => Ok(Listeners::Ipv4Only),
    Err(e) => Err(e.kind()),
  }
}

// On a fast Linux relaunch the second preflight can see AddrInUse even
// though the earlier check succeeded and the port becomes free again in
// milliseconds. Recheck the same pair once on the server thread. Never
// change the saved origin or contact an unverified listener.
fn startup_listeners<T>(
  port: u16,
  bind: impl Fn(SocketAddr) -> std::io::Result<T>,
) -> Result<Listeners, std::io::ErrorKind> {
  let first = available_listeners(port, &bind);
  if cfg!(target_os = "linux") && matches!(first, Err(std::io::ErrorKind::AddrInUse)) {
    std::thread::sleep(Duration::from_millis(100));
    return available_listeners(port, bind);
  }
  first
}

fn port_is_free(port: u16) -> Result<(), std::io::ErrorKind> {
  available_listeners(port, TcpListener::bind).map(|_| ())
}

fn seed() -> u64 {
  let nanos = SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|d| d.as_nanos() as u64)
    .unwrap_or(0);
  nanos ^ (u64::from(std::process::id()) << 32)
}

fn unix_secs() -> u64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|d| d.as_secs())
    .unwrap_or(0)
}

/// A child process and everything it starts.
pub struct ChildTree {
  child: Child,
  #[cfg(windows)]
  job: windows_job::Job,
  /// unix: kills the child's process group if the host dies first.
  #[cfg(unix)]
  watchdog: Option<Child>,
}

/// unix watchdog: `sh -c WATCHDOG_SCRIPT desktop-6529-watchdog <pgid>`. Its
/// stdin is a pipe whose only write end the host holds (std opens pipes
/// close-on-exec, so other children do not inherit it). The host never
/// writes, so `read` returns only at EOF, when the host has exited for any
/// reason, SIGKILL and crashes included; the watchdog then kills the child's
/// whole process group. It ignores the terminal's signals (its own process
/// group, traps) and is killed by the host first on a normal shutdown, so it
/// never signals a group that has already been reaped.
#[cfg(unix)]
pub const WATCHDOG_SCRIPT: &str = "trap '' HUP INT TERM; read line; kill -s KILL -- \"-$1\"";

impl ChildTree {
  #[cfg(windows)]
  pub fn spawn(mut cmd: Command) -> std::io::Result<Self> {
    use std::os::windows::process::CommandExt;
    let job = windows_job::Job::kill_on_close()?;
    cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let mut child = cmd.spawn()?;
    if let Err(e) = job.assign(&child) {
      let _ = child.kill();
      let _ = child.wait();
      return Err(e);
    }
    Ok(Self { child, job })
  }

  #[cfg(unix)]
  pub fn spawn(mut cmd: Command) -> std::io::Result<Self> {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
    let child = cmd.spawn()?;
    // Without a watchdog the tree still dies on a normal quit or a signal;
    // only a crash or SIGKILL of the host could then leave it running.
    let watchdog = spawn_watchdog(child.id())
      .map_err(|e| eprintln!("[6529 Desktop] no child watchdog: {e}"))
      .ok();
    Ok(Self { child, watchdog })
  }

  /// The direct child (for `try_wait` and its stdio pipes).
  pub fn child_mut(&mut self) -> &mut Child {
    &mut self.child
  }

  /// Kills the whole tree and reaps the direct child.
  pub fn kill(&mut self) {
    #[cfg(windows)]
    {
      self.job.terminate();
    }
    #[cfg(unix)]
    {
      // The watchdog first: it is our direct child, so its pid is still ours.
      if let Some(mut watchdog) = self.watchdog.take() {
        let _ = watchdog.kill();
        let _ = watchdog.wait();
      }
      let pgid = self.child.id() as libc::pid_t;
      // SAFETY: plain syscall on our own process group.
      unsafe { libc::kill(-pgid, libc::SIGTERM) };
      let deadline = Instant::now() + Duration::from_secs(3);
      while Instant::now() < deadline {
        if let Ok(Some(_)) = self.child.try_wait() {
          break;
        }
        std::thread::sleep(Duration::from_millis(50));
      }
      // SAFETY: as above; the group may already be gone.
      unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
    let _ = self.child.kill();
    let _ = self.child.wait();
  }
}

#[cfg(unix)]
fn spawn_watchdog(pgid: u32) -> std::io::Result<Child> {
  use std::os::unix::process::CommandExt;
  let mut cmd = Command::new("/bin/sh");
  cmd
    .arg("-c")
    .arg(WATCHDOG_SCRIPT)
    .arg("desktop-6529-watchdog")
    .arg(pgid.to_string())
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .env_clear()
    .current_dir("/")
    .process_group(0);
  cmd.spawn()
}

#[cfg(windows)]
mod windows_job {
  use std::os::windows::io::AsRawHandle;
  use std::process::Child;

  use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
  use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
  };

  /// A job object that kills its processes when its last handle closes, so
  /// the tree dies with the host even if the host crashes.
  pub struct Job(HANDLE);

  // SAFETY: a job handle may be used from any thread.
  unsafe impl Send for Job {}
  unsafe impl Sync for Job {}

  impl Job {
    pub fn kill_on_close() -> std::io::Result<Self> {
      // SAFETY: FFI calls with valid arguments; the handle is owned by Job.
      unsafe {
        let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if handle.is_null() {
          return Err(std::io::Error::last_os_error());
        }
        let job = Job(handle);
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
          job.0,
          JobObjectExtendedLimitInformation,
          std::ptr::addr_of!(info).cast(),
          std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok == 0 {
          return Err(std::io::Error::last_os_error());
        }
        Ok(job)
      }
    }

    pub fn assign(&self, child: &Child) -> std::io::Result<()> {
      // SAFETY: both handles are valid for the duration of the call.
      let ok = unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle() as HANDLE) };
      if ok == 0 {
        return Err(std::io::Error::last_os_error());
      }
      Ok(())
    }

    pub fn terminate(&self) {
      // SAFETY: valid job handle.
      unsafe { TerminateJobObject(self.0, 1) };
    }
  }

  impl Drop for Job {
    fn drop(&mut self) {
      // SAFETY: we own the handle; closing it kills any remaining processes.
      unsafe { CloseHandle(self.0) };
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn only_fresh_installs_can_change_port() {
    assert_eq!(pick_port(Some(4321), 7, |_| true), Some(4321));
    assert_eq!(pick_port(None, 7, |_| true), Some(PREFERRED_PORT));
    assert_eq!(pick_port(Some(4321), 7, |p| p != 4321), None);
    assert_eq!(pick_port(Some(6529), 7, |p| p != 6529), None);
    assert_eq!(pick_port(Some(0), 7, |_| panic!()), None);
  }

  #[test]
  fn a_listening_loopback_port_is_busy() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    assert!(port_is_free(port).is_err());
    assert!(startup_listeners(port, TcpListener::bind).is_err());
    if let Ok(other) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) {
      assert!(port_is_free(other.local_addr().unwrap().port()).is_err());
    }
  }

  #[cfg(target_os = "linux")]
  #[test]
  fn startup_rechecks_the_same_port_only_after_a_conflict() {
    use std::io::ErrorKind;
    let calls = std::cell::Cell::new(0);
    let result = startup_listeners(6529, |addr| {
      assert_eq!(addr.port(), 6529);
      assert!(addr.ip().is_loopback());
      let n = calls.get();
      calls.set(n + 1);
      if n == 1 {
        return Err(ErrorKind::AddrInUse.into());
      }
      Ok(())
    });
    assert_eq!(result, Ok(Listeners::Both));
    assert_eq!(calls.get(), 4);

    calls.set(0);
    let result = startup_listeners::<()>(6529, |_| {
      calls.set(calls.get() + 1);
      Err(ErrorKind::PermissionDenied.into())
    });
    assert_eq!(result, Err(ErrorKind::PermissionDenied));
    assert_eq!(calls.get(), 1);
  }

  #[test]
  fn absent_ipv6_allows_only_the_confirmed_ipv4_listener() {
    #[cfg(windows)]
    let absent = [10047, 10043, 10049];
    #[cfg(unix)]
    let absent = [
      libc::EAFNOSUPPORT,
      libc::EPROTONOSUPPORT,
      libc::EADDRNOTAVAIL,
    ];
    for code in absent {
      let bind = |addr: SocketAddr| {
        if addr.is_ipv4() {
          Ok(())
        } else {
          Err(std::io::Error::from_raw_os_error(code))
        }
      };
      let expected = available_listeners(4321, bind).unwrap();
      assert_eq!(expected, Listeners::Ipv4Only);
      let probes = std::cell::Cell::new(0);
      let ok = readiness::check(
        Some(Listeners::Ipv4Only),
        || Ok(()),
        |reported| {
          http_answers(4321, expected, reported, bind, |addr| {
            assert_eq!(addr, SocketAddr::from((Ipv4Addr::LOCALHOST, 4321)));
            probes.set(probes.get() + 1);
            true
          })
          .map_err(str::to_string)
        },
      );
      assert_eq!(ok, Ok(true));
      assert_eq!(probes.get(), 1);
      assert_eq!(
        available_listeners(4321, |_| Err::<(), _>(std::io::Error::from_raw_os_error(
          code
        ))),
        Err(std::io::Error::from_raw_os_error(code).kind())
      );
    }
  }

  #[test]
  fn ipv6_conflict_or_ambiguous_failure_never_downgrades_to_ipv4() {
    use std::io::ErrorKind::{AddrInUse, Other, PermissionDenied};
    let no_probe = |_| panic!("unexpected HTTP contact");
    for kind in [AddrInUse, PermissionDenied, Other] {
      let bind = |addr: SocketAddr| {
        if addr.is_ipv4() {
          Ok(())
        } else {
          Err(std::io::Error::from(kind))
        }
      };
      assert_eq!(available_listeners(4321, bind), Err(kind));
      assert!(http_answers(
        4321,
        Listeners::Ipv4Only,
        Listeners::Ipv4Only,
        bind,
        no_probe
      )
      .is_err());
    }
    let available = |_| Ok(());
    for (expected, reported) in [
      (Listeners::Both, Listeners::Ipv4Only),
      (Listeners::Ipv4Only, Listeners::Both),
      (Listeners::Ipv4Only, Listeners::Ipv4Only),
    ] {
      assert!(http_answers(4321, expected, reported, available, no_probe).is_err());
    }
    assert_eq!(
      http_answers(4321, Listeners::Both, Listeners::Both, available, |addr| {
        addr.is_ipv4()
      }),
      Ok(false)
    );
  }

  #[test]
  fn ipv6_in_use_denied_and_unknown_errors_are_never_absence() {
    #[cfg(windows)]
    let blocked = [10048, 10013, 10045];
    #[cfg(unix)]
    let blocked = [libc::EADDRINUSE, libc::EACCES, libc::EOPNOTSUPP];
    for code in blocked {
      let bind = |addr: SocketAddr| {
        if addr.is_ipv4() {
          Ok(())
        } else {
          Err(std::io::Error::from_raw_os_error(code))
        }
      };
      let kind = available_listeners(4321, bind).unwrap_err();
      assert_eq!(kind, std::io::Error::from_raw_os_error(code).kind());
      assert!(http_answers(
        4321,
        Listeners::Ipv4Only,
        Listeners::Ipv4Only,
        bind,
        |_| panic!()
      )
      .is_err());
      if code == blocked[0] {
        assert_eq!(origin::unavailable(4321, kind, |_| {}), origin::busy(4321));
      }
    }
  }

  #[test]
  fn falls_back_inside_range() {
    for seed in 0..50 {
      let p = pick_port(None, seed, |p| p != PREFERRED_PORT).unwrap();
      assert!(FALLBACK_PORTS.contains(&p), "{p}");
    }
  }

  #[test]
  fn scans_when_random_misses() {
    assert_eq!(pick_port(None, 1, |p| p == 7999), Some(7999));
    assert_eq!(pick_port(None, 1, |_| false), None);
  }

  #[test]
  fn status_line() {
    assert!(is_http_status_line(b"HTTP/1.1 200"));
    assert!(is_http_status_line(b"HTTP/1.0 404"));
    assert!(!is_http_status_line(b"HTTP/1.1 2"));
    assert!(!is_http_status_line(b"SSH-2.0-Open"));
  }

  /// unix: a tree whose owner disappears without calling `kill` (here: the
  /// `ChildTree` is leaked, so only its watchdog pipe is closed) is still
  /// killed, grandchildren included. Stands in for SIGKILL of the host.
  #[cfg(unix)]
  #[test]
  fn watchdog_kills_the_group_when_the_lifeline_closes() {
    let mut cmd = Command::new("/bin/sh");
    // A grandchild in the same group, so the group kill is what ends it.
    cmd.arg("-c").arg("sleep 60 & echo $!; wait");
    cmd.stdout(Stdio::piped()).stdin(Stdio::null());
    let mut tree = ChildTree::spawn(cmd).unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(
      &mut std::io::BufReader::new(tree.child_mut().stdout.take().unwrap()),
      &mut line,
    )
    .unwrap();
    let grandchild: libc::pid_t = line.trim().parse().unwrap();
    let pgid = tree.child.id() as libc::pid_t;
    let alive = |pid: libc::pid_t| unsafe { libc::kill(pid, 0) } == 0;
    assert!(alive(grandchild));

    // Close only the watchdog's lifeline; the host keeps running.
    let mut watchdog = tree.watchdog.take().expect("watchdog");
    drop(watchdog.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(grandchild) && Instant::now() < deadline {
      std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
      !alive(grandchild),
      "grandchild survived the lifeline closing"
    );
    assert!(watchdog.wait().unwrap().success());
    let _ = tree.child.wait();
    assert_ne!(
      unsafe { libc::kill(-pgid, 0) },
      0,
      "process group still exists"
    );
  }

  /// unix: a normal kill ends the watchdog too, without it signalling.
  #[cfg(unix)]
  #[test]
  fn kill_reaps_the_watchdog() {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg("sleep 60");
    let mut tree = ChildTree::spawn(cmd).unwrap();
    let watchdog_pid = tree.watchdog.as_ref().expect("watchdog").id() as libc::pid_t;
    tree.kill();
    assert!(tree.watchdog.is_none());
    assert_ne!(unsafe { libc::kill(watchdog_pid, 0) }, 0);
  }

  #[test]
  fn probe_asks_for_a_static_file() {
    let req = probe_request(7721);
    assert!(req.starts_with("GET /favicon.svg HTTP/1.1\r\n"));
    assert!(req.contains("\r\nHost: localhost:7721\r\n"));
    // /favicon.ico would be routed to a profile page ("/[user]").
    assert!(!req.contains("favicon.ico"));
  }

  #[cfg(target_os = "linux")]
  #[test]
  fn node_keeps_the_utf8_alias_for_a_split_mount_name() {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};

    let base = std::env::temp_dir().join(format!("desktop-6529-test-{}", seed()));
    fs::create_dir(&base).unwrap();
    let mount = base.join(std::ffi::OsStr::from_bytes(b".mount_6529 \xce"));
    fs::create_dir(&mount).unwrap();
    fs::write(mount.join(ENTRY_FILE), "").unwrap();
    let dir = fs::File::open(&mount).unwrap();
    let alias = PathBuf::from(format!(
      "/proc/{}/fd/{}",
      std::process::id(),
      dir.as_raw_fd()
    ));
    let mut paths = WebPaths {
      entry: entry_in(&alias).unwrap(),
      web_dir: alias.clone(),
      node: "node".into(),
    };
    let mut cmd = Command::new(&paths.node);
    linux_node_paths(&mut cmd, &mut paths);
    assert_eq!(paths.entry, alias.join(ENTRY_FILE));
    assert_eq!(paths.web_dir, alias);
    assert_eq!(
      cmd.get_args().collect::<Vec<_>>(),
      ["--preserve-symlinks", "--preserve-symlinks-main"]
    );
    fs::remove_dir_all(base).unwrap();
  }

  #[test]
  fn entry_guard() {
    let base = std::env::temp_dir().join(format!("desktop-6529-test-{}", seed()));
    let web = base.join("web");
    fs::create_dir_all(&web).unwrap();
    assert!(entry_in(&web).unwrap_err().contains("no server.js"));
    fs::create_dir_all(web.join(ENTRY_FILE)).unwrap();
    assert!(
      entry_in(&web).is_err(),
      "a directory named server.js is rejected"
    );
    fs::remove_dir(web.join(ENTRY_FILE)).unwrap();
    fs::write(web.join(ENTRY_FILE), "").unwrap();
    assert_eq!(entry_in(&web).unwrap(), web.join(ENTRY_FILE));
    assert!(entry_in(&base.join("missing"))
      .unwrap_err()
      .contains("missing"));
    fs::remove_dir_all(&base).unwrap();
  }
}
