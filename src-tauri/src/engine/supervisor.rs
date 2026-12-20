// OWNER: engine.
//
// Runs `c6529 serve` and keeps it running (6529-client docs/serve.md):
//
// 1. Spawn it in a `ChildTree` (job object on Windows; process group and
//    watchdog on unix) with stdin, stdout and stderr piped. The write end of
//    stdin stays in the `Child` and is never written: with
//    DESKTOP_STDIN_LIFELINE=1 the engine exits when it closes.
// 2. Read the ready line (ready.rs) within `ready_timeout`; anything but one
//    valid v1 line, or any later stdout output, fails this run.
// 3. Ask `/v1/version`, publish `running`, then poll `/v1/health` every
//    `health_interval`. An exit, `health_failures` failed polls in a row, or
//    extra stdout output ends the run: the tree is killed.
// 4. Restart after `backoff.delay(n)` for the n-th failure in a row; after
//    `max_restarts` restarts in a row, give up with a clear status. A run that
//    stayed up for `stable_after` resets the count.
//
// The token lives only in the `EngineClient` (and the stdout reader's zeroed
// buffer). stderr lines go to the host log with the token redacted, in case
// the engine ever printed it.

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::client::EngineClient;
use super::ready::{read_stdout, ReadyError, StdoutEvent};
use super::EngineStatus;
use crate::web_server::{
  exit_notice::{interrupt, Interrupt, Observer},
  ChildTree, ENV_STDIN_LIFELINE,
};

/// Where the supervisor reports.
pub trait Host: Send + Sync + 'static {
  /// One line for the host log. Never given the token.
  fn log(&self, line: &str);
  /// The page's status changed (or may have).
  fn publish(&self, status: &EngineStatus);
}

/// Restart delays: `base`, doubled for each failure in a row, at most `cap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
  pub base: Duration,
  pub cap: Duration,
}

impl Backoff {
  /// The wait before restart number `failures` in a row (1-based).
  pub fn delay(&self, failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(20);
    self.base.saturating_mul(1u32 << shift).min(self.cap)
  }
}

pub struct Settings {
  /// Builds `c6529 --data-dir <dir> serve` with its environment and working
  /// directory; the supervisor sets stdio and the lifeline variable.
  pub command: Box<dyn Fn() -> Command + Send + Sync>,
  /// The version `c6529 --version` reported, shown until `/v1/version` answers.
  pub version: String,
  pub ready_timeout: Duration,
  pub health_interval: Duration,
  pub health_failures: u32,
  pub backoff: Backoff,
  pub max_restarts: u32,
  pub stable_after: Duration,
}

impl Settings {
  /// The app's values.
  pub fn new(command: Box<dyn Fn() -> Command + Send + Sync>, version: String) -> Self {
    Self {
      command,
      version,
      // Generous: the first start of a new binary on Windows may wait for an
      // antivirus scan.
      ready_timeout: Duration::from_secs(15),
      health_interval: Duration::from_secs(5),
      health_failures: 3,
      backoff: Backoff {
        base: Duration::from_millis(500),
        cap: Duration::from_secs(30),
      },
      max_restarts: 6,
      stable_after: Duration::from_secs(60),
    }
  }
}

/// State shared between the supervisor thread, the app's shutdown and later
/// callers of the engine API.
pub struct Shared {
  /// The engine process running now (or the `--version` probe).
  pub(super) child: Mutex<Option<ChildTree>>,
  pub(super) stop: AtomicBool,
  wake_lock: Mutex<Interrupt>,
  wake: Condvar,
  client: Mutex<Option<Arc<EngineClient>>>,
}

impl Default for Shared {
  fn default() -> Self {
    Self {
      child: Mutex::new(None),
      stop: AtomicBool::new(false),
      wake_lock: Mutex::default(),
      wake: Condvar::new(),
      client: Mutex::new(None),
    }
  }
}

/// How long `shutdown` lets the engine exit on its own (stdin closed) before
/// the tree is killed.
const GRACEFUL_EXIT: Duration = Duration::from_secs(2);
/// stderr: longest line logged, and lines logged per run.
const STDERR_LINE_MAX: usize = 1024;
const STDERR_LINES_MAX: usize = 1000;

impl Shared {
  /// The client for the engine running now, if it is ready.
  pub fn client(&self) -> Option<Arc<EngineClient>> {
    self.client.lock().ok().and_then(|c| c.clone())
  }

  pub fn stopped(&self) -> bool {
    self.stop.load(Ordering::SeqCst)
  }

  /// Stops the supervisor and the engine: closes the engine's stdin (it then
  /// exits with status 0), waits briefly, then kills the whole tree. Safe to
  /// call more than once, from any thread.
  pub fn shutdown(&self) {
    self.stop.store(true, Ordering::SeqCst);
    if let Ok(signal) = self.wake_lock.lock() {
      interrupt(&signal);
      self.wake.notify_all();
    }
    self.set_client(None);
    let tree = self.child.lock().ok().and_then(|mut c| c.take());
    if let Some(tree) = tree {
      stop_gracefully(tree);
    }
  }

  /// Sleeps for `d` unless stopped first. True when stopped.
  fn sleep(&self, d: Duration) -> bool {
    let Ok(guard) = self.wake_lock.lock() else {
      return true;
    };
    let _ = self
      .wake
      .wait_timeout_while(guard, d, |_| !self.stop.load(Ordering::SeqCst));
    self.stopped()
  }

  fn set_client(&self, client: Option<Arc<EngineClient>>) {
    if let Ok(mut c) = self.client.lock() {
      *c = client;
    }
  }

  /// Parks `tree` in the slot, unless the app is stopping (checked under the
  /// slot's lock, so `shutdown` either takes it or we see the flag).
  fn park(&self, mut tree: ChildTree) -> bool {
    match self.child.lock() {
      Ok(mut slot) if !self.stopped() => {
        *slot = Some(tree);
        true
      }
      _ => {
        tree.kill();
        false
      }
    }
  }

  fn kill_child(&self) {
    let tree = self.child.lock().ok().and_then(|mut c| c.take());
    if let Some(mut tree) = tree {
      tree.kill();
    }
  }

  /// `Some(code text)` once the engine process has exited.
  fn exited(&self) -> Option<String> {
    let mut slot = self.child.lock().ok()?;
    let tree = slot.as_mut()?;
    match tree.child_mut().try_wait() {
      Ok(Some(status)) => Some(match status.code() {
        Some(c) => format!("code {c}"),
        None => "killed by a signal".into(),
      }),
      Ok(None) => None,
      Err(e) => Some(e.to_string()),
    }
  }

  #[cfg(test)]
  pub fn engine_pid(&self) -> Option<u32> {
    let mut slot = self.child.lock().ok()?;
    slot.as_mut().map(|t| t.child_mut().id())
  }

  /// Kills only the engine process itself, as a crash would (tests).
  #[cfg(test)]
  pub fn crash_engine(&self) {
    if let Ok(mut slot) = self.child.lock() {
      if let Some(tree) = slot.as_mut() {
        let _ = tree.child_mut().kill();
      }
    }
  }
}

fn stop_gracefully(mut tree: ChildTree) {
  drop(tree.child_mut().stdin.take());
  let deadline = Instant::now() + GRACEFUL_EXIT;
  while Instant::now() < deadline {
    if let Ok(Some(_)) = tree.child_mut().try_wait() {
      break;
    }
    std::thread::sleep(Duration::from_millis(20));
  }
  // Ends anything the engine left behind (a future signer) and reaps it.
  tree.kill();
}

/// Runs the engine until `shared.shutdown()` or until it gives up. Blocks.
pub fn run(settings: &Settings, shared: &Shared, host: Arc<dyn Host>) {
  let mut status = EngineStatus {
    available: true,
    version: Some(settings.version.clone()),
    api_version: None,
    running: false,
    restarts: 0,
    error: None,
  };
  let mut failures: u32 = 0;
  loop {
    let outcome = run_once(settings, shared, &host, &mut status);
    shared.set_client(None);
    if shared.stopped() {
      return;
    }
    status.running = false;
    if outcome.ran_for.is_some_and(|d| d >= settings.stable_after) {
      failures = 0;
    }
    failures += 1;
    host.log(&format!("engine: {}", outcome.reason));
    if failures > settings.max_restarts {
      status.error = Some(format!(
        "the engine failed {failures} times in a row; not restarting it ({})",
        outcome.reason
      ));
      host.log(&format!(
        "engine: giving up after {failures} failures in a row"
      ));
      host.publish(&status);
      return;
    }
    let delay = settings.backoff.delay(failures);
    status.error = Some(format!("{}; restarting", outcome.reason));
    host.publish(&status);
    host.log(&format!(
      "engine: restarting in {} ms (failure {failures} in a row)",
      delay.as_millis()
    ));
    if shared.sleep(delay) {
      return;
    }
    status.restarts += 1;
  }
}

struct Outcome {
  reason: String,
  /// How long it answered, if it got that far.
  ran_for: Option<Duration>,
}

impl Outcome {
  fn failed(reason: impl Into<String>) -> Self {
    Self {
      reason: reason.into(),
      ran_for: None,
    }
  }
}

/// Where stderr lines learn the token to redact: unknown until the ready
/// line is read, then the client (or nothing, if the line was refused).
type Redactor = Arc<(Mutex<Option<Option<Arc<EngineClient>>>>, Condvar)>;

fn resolve_redactor(r: &Redactor, client: Option<Arc<EngineClient>>) {
  if let Ok(mut state) = r.0.lock() {
    if state.is_none() {
      *state = Some(client);
    }
  }
  r.1.notify_all();
}

/// The stop flag closes the race with registration. Keep the original
/// interruptible fallback and never sleep past a nearer health deadline.
fn wait_for_activity(shared: &Shared, observer: &mut Observer, deadline: Instant) -> bool {
  if shared.stopped() {
    return true;
  }
  let remaining = deadline.saturating_duration_since(Instant::now());
  if observer.wait(remaining) {
    shared.stopped()
  } else {
    shared.sleep(remaining.min(Duration::from_millis(100)))
  }
}

fn forward_stdout(event: StdoutEvent, tx: &mpsc::Sender<StdoutEvent>, signal: &Interrupt) {
  let extra = matches!(&event, StdoutEvent::ExtraOutput);
  let _ = tx.send(event);
  if extra {
    interrupt(signal);
  }
}

fn run_once(
  settings: &Settings,
  shared: &Shared,
  host: &Arc<dyn Host>,
  status: &mut EngineStatus,
) -> Outcome {
  let mut cmd = (settings.command)();
  cmd
    .env(ENV_STDIN_LIFELINE, "1")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  let mut tree = match ChildTree::spawn(cmd) {
    Ok(t) => t,
    Err(e) => return Outcome::failed(format!("could not start the engine: {e}")),
  };
  let stdout = tree.child_mut().stdout.take();
  let stderr = tree.child_mut().stderr.take();
  let mut observer = Observer::new(tree.child_mut());
  if !shared.park(tree) {
    return Outcome::failed("the app is shutting down");
  }
  let redactor: Redactor = Arc::new((Mutex::new(None), Condvar::new()));

  let (tx, rx) = mpsc::channel::<StdoutEvent>();
  if let Some(out) = stdout {
    let signal = observer.signal();
    let spawned = std::thread::Builder::new()
      .name("engine-stdout".into())
      .spawn(move || read_stdout(out, |e| forward_stdout(e, &tx, &signal)));
    if spawned.is_err() {
      shared.kill_child();
      return Outcome::failed("could not watch the engine's output");
    }
  }
  if let Some(err) = stderr {
    let (host, redactor) = (host.clone(), redactor.clone());
    let wait = settings.ready_timeout;
    let _ = std::thread::Builder::new()
      .name("engine-stderr".into())
      .spawn(move || log_stderr(err, host.as_ref(), &redactor, wait));
  }

  // The ready line.
  let deadline = Instant::now() + settings.ready_timeout;
  let ready = loop {
    if shared.stopped() {
      resolve_redactor(&redactor, None);
      return Outcome::failed("the app is shutting down");
    }
    match rx.recv_timeout(Duration::from_millis(50)) {
      Ok(StdoutEvent::Ready(r)) => break r,
      // Sent only after `Ready`; treated as a refusal all the same.
      Ok(StdoutEvent::ExtraOutput) => break Err(ReadyError::ExtraOutput),
      Err(mpsc::RecvTimeoutError::Disconnected) => break Err(ReadyError::Eof),
      Err(mpsc::RecvTimeoutError::Timeout) => {}
    }
    if Instant::now() >= deadline {
      resolve_redactor(&redactor, None);
      shared.kill_child();
      return Outcome::failed(format!(
        "the engine was not ready within {} s",
        settings.ready_timeout.as_secs()
      ));
    }
  };
  let ready = match ready {
    Ok(r) => r,
    Err(e) => {
      resolve_redactor(&redactor, None);
      // Give a crashing engine a moment so its exit code can be reported.
      std::thread::sleep(Duration::from_millis(100));
      let code = shared.exited();
      shared.kill_child();
      return Outcome::failed(match code {
        Some(code) => format!("{e} ({code})"),
        None => e.to_string(),
      });
    }
  };
  let client = Arc::new(EngineClient::new(ready));
  resolve_redactor(&redactor, Some(client.clone()));

  let version = match client.version() {
    Ok(v) => v,
    Err(e) => {
      shared.kill_child();
      return Outcome::failed(format!("version check failed: {e}"));
    }
  };
  let ready_at = Instant::now();
  status.version = Some(version.display_version());
  status.api_version = Some(version.api);
  status.running = true;
  status.error = None;
  shared.set_client(Some(client.clone()));
  host.log(&format!(
    "engine: running {} (API {}, restart {})",
    version.display_version(),
    version.api,
    status.restarts
  ));
  host.publish(status);

  // Supervise.
  let mut next_health = Instant::now() + settings.health_interval;
  *shared.wake_lock.lock().unwrap_or_else(|e| e.into_inner()) = observer.signal();
  let mut failed_polls = 0u32;
  let reason = loop {
    if wait_for_activity(shared, &mut observer, next_health) {
      return Outcome {
        reason: "the app is shutting down".into(),
        ran_for: Some(ready_at.elapsed()),
      };
    }
    if let Some(code) = shared.exited() {
      break format!("the engine exited ({code})");
    }
    if let Ok(StdoutEvent::ExtraOutput) = rx.try_recv() {
      break "the engine wrote to stdout after its ready line".into();
    }
    if Instant::now() >= next_health {
      match client.health() {
        Ok(()) => failed_polls = 0,
        Err(e) => {
          failed_polls += 1;
          host.log(&format!(
            "engine: health check {failed_polls}/{} failed: {e}",
            settings.health_failures
          ));
          if failed_polls >= settings.health_failures {
            break "the engine stopped answering".into();
          }
        }
      }
      next_health = Instant::now() + settings.health_interval;
    }
  };
  shared.set_client(None);
  shared.kill_child();
  Outcome {
    reason,
    ran_for: Some(ready_at.elapsed()),
  }
}

/// Logs the engine's stderr, one host line per engine line (capped in length
/// and count), with the token redacted once it is known. Lines that arrive
/// before the ready line wait for it (at most `wait`), so they can be
/// redacted too.
fn log_stderr(err: impl Read, host: &dyn Host, redactor: &Redactor, wait: Duration) {
  let mut reader = BufReader::new(err);
  let mut logged = 0usize;
  let mut buf = Vec::new();
  loop {
    buf.clear();
    let truncated = match read_line_capped(&mut reader, &mut buf, STDERR_LINE_MAX) {
      Ok(None) => return,
      Ok(Some(t)) => t,
      Err(_) => return,
    };
    let text = String::from_utf8_lossy(&buf);
    let text = text.trim_end();
    if text.is_empty() {
      continue;
    }
    let client = {
      let (lock, cv) = &**redactor;
      let Ok(guard) = lock.lock() else { return };
      match cv.wait_timeout_while(guard, wait, |s| s.is_none()) {
        Ok((s, _)) => s.clone().flatten(),
        Err(_) => return,
      }
    };
    let text = match &client {
      Some(c) => c.redact(text),
      None => text.to_string(),
    };
    logged += 1;
    if logged > STDERR_LINES_MAX {
      if logged == STDERR_LINES_MAX + 1 {
        host.log("engine stderr: further output not logged");
      }
      continue;
    }
    host.log(&format!(
      "engine stderr: {text}{}",
      if truncated { " [...]" } else { "" }
    ));
  }
}

/// Reads one line into `buf` (without the newline), keeping at most `max`
/// bytes and discarding the rest of the line. `Ok(None)` at end of input;
/// `Ok(Some(true))` when the line was cut.
fn read_line_capped(
  reader: &mut impl BufRead,
  buf: &mut Vec<u8>,
  max: usize,
) -> std::io::Result<Option<bool>> {
  let mut truncated = false;
  let mut any = false;
  loop {
    let available = reader.fill_buf()?;
    if available.is_empty() {
      return Ok(any.then_some(truncated));
    }
    any = true;
    let (chunk, done) = match available.iter().position(|&b| b == b'\n') {
      Some(i) => (&available[..i], Some(i + 1)),
      None => (available, None),
    };
    let room = max.saturating_sub(buf.len());
    if chunk.len() > room {
      truncated = true;
    }
    buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
    let used = done.unwrap_or(available.len());
    reader.consume(used);
    if done.is_some() {
      return Ok(Some(truncated));
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn check_idle_subscription(watch: &mut Observer) {
    if std::env::var_os("DESKTOP_REQUIRE_EXIT_NOTICE").is_none() {
      return;
    }
    assert!(watch.signal().upgrade().is_some());
    let start = Instant::now();
    assert!(watch.wait(Duration::from_millis(150)));
    assert!(start.elapsed() >= Duration::from_millis(125));
    assert!(watch.signal().upgrade().is_some());
  }

  #[test]
  fn observer_stdout_and_shutdown_interrupt_before_deadline() {
    use crate::web_server::exit_notice::fixture_child;
    for shutdown in [false, true] {
      let mut child = fixture_child();
      let mut watch = Observer::new(&child);
      check_idle_subscription(&mut watch);
      let signal = watch.signal();
      let shared = Shared::default();
      *shared.wake_lock.lock().unwrap() = signal.clone();
      let (tx, rx) = mpsc::channel();
      let start = Instant::now();
      std::thread::scope(|scope| {
        scope.spawn(|| {
          std::thread::sleep(Duration::from_millis(25));
          if shutdown {
            shared.shutdown();
          } else {
            forward_stdout(StdoutEvent::ExtraOutput, &tx, &signal);
          }
        });
        assert_eq!(
          wait_for_activity(&shared, &mut watch, start + Duration::from_secs(5)),
          shutdown
        );
      });
      assert!(start.elapsed() < Duration::from_millis(900));
      if std::env::var_os("DESKTOP_REQUIRE_EXIT_NOTICE").is_some() {
        assert!(start.elapsed() >= Duration::from_millis(20));
        if shutdown && watch.signal().upgrade().is_some() {
          // Stop may win before registration is checked. Require the pending
          // event to be observable even in that ordering.
          assert!(watch.wait(Duration::ZERO));
        }
        assert!(watch.signal().upgrade().is_none());
      }
      if shutdown {
        assert!(wait_for_activity(
          &shared,
          &mut watch,
          Instant::now() + Duration::from_secs(5)
        ));
      } else {
        assert!(matches!(rx.try_recv(), Ok(StdoutEvent::ExtraOutput)));
      }
      drop(child.stdin.take());
      child.wait().unwrap();
    }
  }

  #[test]
  fn observer_detects_crash_before_health_even_with_open_output() {
    use crate::web_server::exit_notice::fixture_child;
    let mut child = fixture_child();
    let mut watch = Observer::new(&child);
    check_idle_subscription(&mut watch);
    let shared = Shared::default();
    // Keep the output channel open, as when a descendant holds the pipe.
    let (tx, rx) = mpsc::channel::<StdoutEvent>();
    let start = Instant::now();
    std::thread::scope(|scope| {
      scope.spawn(|| {
        std::thread::sleep(Duration::from_millis(35));
        child.kill().unwrap();
      });
      assert!(!wait_for_activity(
        &shared,
        &mut watch,
        start + Duration::from_secs(5)
      ));
    });
    assert!(!child.wait().unwrap().success());
    assert!(start.elapsed() < Duration::from_millis(900));
    if std::env::var_os("DESKTOP_REQUIRE_EXIT_NOTICE").is_some() {
      assert!(start.elapsed() >= Duration::from_millis(20));
      assert!(watch.signal().upgrade().is_none());
    }
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    drop(tx);
  }

  #[test]
  fn backoff_schedule() {
    let b = Settings::new(Box::new(|| Command::new("x")), "0".into()).backoff;
    let ms: Vec<u128> = (1..=9).map(|n| b.delay(n).as_millis()).collect();
    assert_eq!(
      ms,
      [500, 1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]
    );
    assert_eq!(b.delay(0), b.base);
    assert_eq!(b.delay(u32::MAX), b.cap, "no overflow");
    let tiny = Backoff {
      base: Duration::from_millis(10),
      cap: Duration::from_millis(35),
    };
    let ms: Vec<u128> = (1..=4).map(|n| tiny.delay(n).as_millis()).collect();
    assert_eq!(ms, [10, 20, 35, 35]);
  }

  #[test]
  fn capped_lines() {
    let mut r = BufReader::with_capacity(4, &b"short\nlonger than ten\n\nlast"[..]);
    let mut buf = Vec::new();
    let mut lines = Vec::new();
    while let Some(t) = read_line_capped(&mut r, &mut buf, 10).unwrap() {
      lines.push((String::from_utf8(buf.clone()).unwrap(), t));
      buf.clear();
    }
    assert_eq!(
      lines,
      [
        ("short".to_string(), false),
        ("longer tha".to_string(), true),
        (String::new(), false),
        ("last".to_string(), false),
      ]
    );
  }
}
