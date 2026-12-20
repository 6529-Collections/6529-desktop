// OWNER: engine.
//
// Supervisor tests: against fake engines (shell scripts; always run) and
// against the real `c6529` when `DESKTOP_ENGINE_TEST=<path to c6529>` is set
// (skipped otherwise, so `cargo test` passes without an engine build).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::supervisor::{self, Backoff, Host, Settings, Shared};
use super::{engine_command, run_bounded, serve_command, version_from_probe, EngineStatus};

#[derive(Default)]
struct TestHost {
  logs: Mutex<Vec<String>>,
  statuses: Mutex<Vec<EngineStatus>>,
  changed: Condvar,
}

impl Host for TestHost {
  fn log(&self, line: &str) {
    self.logs.lock().unwrap().push(line.to_string());
  }
  fn publish(&self, status: &EngineStatus) {
    self.statuses.lock().unwrap().push(status.clone());
    self.changed.notify_all();
  }
}

impl TestHost {
  /// The first status published from index `from` on that matches `pred`.
  fn wait_for(
    &self,
    from: usize,
    timeout: Duration,
    pred: impl Fn(&EngineStatus) -> bool,
  ) -> (usize, EngineStatus) {
    let deadline = Instant::now() + timeout;
    let mut statuses = self.statuses.lock().unwrap();
    loop {
      if let Some(i) = (from..statuses.len()).find(|&i| pred(&statuses[i])) {
        return (i, statuses[i].clone());
      }
      let left = deadline.saturating_duration_since(Instant::now());
      assert!(
        !left.is_zero(),
        "no matching status; got {:?}\nlogs: {:#?}",
        *statuses,
        self.logs.lock().unwrap()
      );
      statuses = self.changed.wait_timeout(statuses, left).unwrap().0;
    }
  }

  /// Fails if `secret` appears in any log line or any status the page got.
  fn assert_never_leaked(&self, secret: &str) {
    assert_eq!(secret.len(), 64);
    for line in self.logs.lock().unwrap().iter() {
      assert!(!line.contains(secret), "token in a log line: {line}");
    }
    for status in self.statuses.lock().unwrap().iter() {
      let json = serde_json::to_string(status).unwrap();
      assert!(!json.contains(secret), "token in a status: {json}");
    }
  }

  fn logs_contain(&self, needle: &str) -> bool {
    self.logs.lock().unwrap().iter().any(|l| l.contains(needle))
  }
}

fn fast(command: Box<dyn Fn() -> Command + Send + Sync>, version: String) -> Settings {
  Settings {
    ready_timeout: Duration::from_secs(10),
    health_interval: Duration::from_millis(200),
    health_failures: 2,
    backoff: Backoff {
      base: Duration::from_millis(50),
      cap: Duration::from_millis(200),
    },
    max_restarts: 2,
    ..Settings::new(command, version)
  }
}

fn temp_dir(name: &str) -> PathBuf {
  super::tests::temp_dir(name)
}

fn free_port() -> u16 {
  let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
  l.local_addr().unwrap().port()
}

/// A fake engine: prints `stdout_file` byte for byte, writes `stderr_line`
/// to stderr, then sleeps (or exits with `exit`).
fn fake_engine(dir: &Path, stdout: &[u8], stderr_line: &str, exit: Option<i32>) -> Command {
  std::fs::write(dir.join("out.txt"), stdout).unwrap();
  let mut cmd = if cfg!(windows) {
    let tail = match exit {
      Some(code) => format!("exit {code}"),
      None => "ping -n 30 127.0.0.1 >NUL".into(),
    };
    let mut c = Command::new("cmd");
    c.args([
      "/C",
      &format!("type out.txt& echo {stderr_line} 1>&2& {tail}"),
    ]);
    c
  } else {
    let tail = match exit {
      Some(code) => format!("exit {code}"),
      None => "sleep 30".into(),
    };
    let mut c = Command::new("sh");
    c.args([
      "-c",
      &format!("cat out.txt; echo '{stderr_line}' >&2; {tail}"),
    ]);
    c
  };
  cmd.current_dir(dir);
  cmd
}

const FAKE_TOKEN: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";

/// The ready line is read and the token known, but nothing answers on the
/// port: every run fails its version check, the supervisor restarts with
/// backoff, then gives up. The token never reaches a log or a status, even
/// though the fake engine prints it on stderr.
#[test]
fn fake_engine_restarts_then_gives_up_without_leaking() {
  let dir = temp_dir("fake-noanswer");
  let line = format!(
    "{{\"v\":1,\"host\":\"127.0.0.1\",\"port\":{},\"token\":\"{FAKE_TOKEN}\"}}\n",
    free_port()
  );
  let leak = format!("c6529 serve: oops {FAKE_TOKEN}");
  let (dir2, leak2) = (dir.clone(), leak.clone());
  let settings = fast(
    Box::new(move || fake_engine(&dir2, line.as_bytes(), &leak2, None)),
    "0.0.0-fake".into(),
  );
  let shared = Shared::default();
  let host = Arc::new(TestHost::default());
  let started = Instant::now();
  supervisor::run(&settings, &shared, host.clone());
  // 3 runs, waits of 50 + 100 ms between them; each run is fast.
  assert!(started.elapsed() < Duration::from_secs(30));

  let statuses = host.statuses.lock().unwrap().clone();
  let last = statuses.last().unwrap();
  assert!(!last.running);
  assert!(last.available);
  assert_eq!(last.restarts, 2, "{statuses:?}");
  let err = last.error.as_deref().unwrap();
  assert!(err.contains("failed 3 times in a row"), "{err}");
  assert!(err.contains("version check failed"), "{err}");
  assert!(host.logs_contain("restarting in 50 ms (failure 1 in a row)"));
  assert!(host.logs_contain("restarting in 100 ms (failure 2 in a row)"));
  assert!(host.logs_contain("giving up after 3 failures in a row"));
  assert!(shared.client().is_none());
  assert!(shared.engine_pid().is_none(), "no engine left in the slot");

  // The stderr line was logged, redacted (its thread may lag the supervisor).
  let deadline = Instant::now() + Duration::from_secs(5);
  while !host.logs_contain("engine stderr: c6529 serve: oops <redacted>") {
    assert!(
      Instant::now() < deadline,
      "{:#?}",
      host.logs.lock().unwrap()
    );
    std::thread::sleep(Duration::from_millis(50));
  }
  host.assert_never_leaked(FAKE_TOKEN);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fake_engine_bad_ready_lines() {
  let dir = temp_dir("fake-bad");
  let cases: [(&[u8], Option<i32>, &str); 4] = [
    (b"hello\n", None, "malformed"),
    (b"", Some(3), "exited before it was ready"),
    (b"{\"v\":2}\n", None, "unsupported version (2)"),
    (
      b"{\"v\":1,\"host\":\"0.0.0.0\",\"port\":1,\"token\":\"x\"}\n",
      None,
      "non-loopback host",
    ),
  ];
  for (stdout, exit, expect) in cases {
    let stdout = stdout.to_vec();
    let d = dir.clone();
    let mut settings = fast(
      Box::new(move || fake_engine(&d, &stdout, "c6529 serve: starting", exit)),
      "0.0.0-fake".into(),
    );
    settings.max_restarts = 0;
    let host = Arc::new(TestHost::default());
    supervisor::run(&settings, &Shared::default(), host.clone());
    let last = host.statuses.lock().unwrap().last().cloned().unwrap();
    let err = last.error.unwrap();
    assert!(err.contains(expect), "{expect:?} not in {err:?}");
    assert!(err.contains("failed 1 times in a row"), "{err}");
  }
  let _ = std::fs::remove_dir_all(&dir);
}

/// Shutdown while waiting for a ready line that never comes: returns
/// promptly and leaves nothing running.
#[test]
fn shutdown_interrupts_a_slow_start() {
  let dir = temp_dir("fake-slow");
  let d = dir.clone();
  let settings = fast(
    Box::new(move || fake_engine(&d, b"", "c6529 serve: slow", None)),
    "0.0.0-fake".into(),
  );
  let shared = Arc::new(Shared::default());
  let host = Arc::new(TestHost::default());
  let runner = {
    let (shared, host) = (shared.clone(), host.clone());
    std::thread::spawn(move || supervisor::run(&settings, &shared, host))
  };
  let deadline = Instant::now() + Duration::from_secs(5);
  while shared.engine_pid().is_none() {
    assert!(Instant::now() < deadline);
    std::thread::sleep(Duration::from_millis(20));
  }
  let started = Instant::now();
  shared.shutdown();
  runner.join().unwrap();
  assert!(started.elapsed() < Duration::from_secs(5));
  assert!(shared.engine_pid().is_none());
  assert!(
    host.statuses.lock().unwrap().is_empty(),
    "nothing published"
  );
  let _ = std::fs::remove_dir_all(&dir);
}

// --- the real engine -------------------------------------------------------

fn real_engine() -> Option<PathBuf> {
  let path = std::env::var_os("DESKTOP_ENGINE_TEST")?;
  Some(super::locate(Some(PathBuf::from(path)), None).expect("DESKTOP_ENGINE_TEST"))
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
  use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
  use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
  };
  // SAFETY: plain FFI; the handle is closed below.
  unsafe {
    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if h.is_null() {
      return false;
    }
    let mut code = 0u32;
    let ok = GetExitCodeProcess(h, &mut code);
    CloseHandle(h);
    ok != 0 && code == STILL_ACTIVE as u32
  }
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
  // SAFETY: signal 0 only checks for existence.
  unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

fn wait_dead(pid: u32) {
  let deadline = Instant::now() + Duration::from_secs(10);
  while process_alive(pid) {
    assert!(Instant::now() < deadline, "engine {pid} is still running");
    std::thread::sleep(Duration::from_millis(50));
  }
}

#[test]
fn real_engine_version_probe() {
  let Some(exe) = real_engine() else { return };
  let shared = Shared::default();
  let v = version_from_probe(run_bounded(
    engine_command(&exe, ["--version"]),
    super::PROBE_TIMEOUT,
    &shared.child,
    &shared.stop,
  ))
  .unwrap();
  assert!(v.starts_with("0."), "{v}");
  assert!(v.contains("+g"), "built without C6529_BUILD_COMMIT: {v}");
}

/// Start, health, version, status; a crash is restarted; on unix a hung
/// engine (SIGSTOP) is restarted too; shutdown leaves no process, releases
/// the profile lock, and no token reaches a log or a status.
#[test]
fn real_engine_runs_restarts_and_stops() {
  let Some(exe) = real_engine() else { return };
  let data_dir = temp_dir("real").join("engine");
  let settings = fast(serve_command(exe.clone(), data_dir.clone()), "0.1.0".into());
  let shared = Arc::new(Shared::default());
  let host = Arc::new(TestHost::default());
  let runner = {
    let (shared, host) = (shared.clone(), host.clone());
    std::thread::spawn(move || supervisor::run(&settings, &shared, host))
  };
  let mut tokens = Vec::new();

  // Running, with the commit in the version.
  let (i, s) = host.wait_for(0, Duration::from_secs(30), |s| s.running);
  assert!(s.available && s.error.is_none(), "{s:?}");
  assert_eq!(s.api_version, Some(1));
  assert!(s.version.as_deref().unwrap().contains("+g"), "{s:?}");
  assert_eq!(s.restarts, 0);
  let client = shared.client().expect("client while running");
  client.health().unwrap();
  let version = client.version().unwrap();
  assert_eq!(version.api, 1);
  assert_eq!(version.commit.as_deref().map(str::len), Some(40));
  let st = client.status().unwrap();
  assert!(!st.profile_store);
  tokens.push(client.token_for_test());
  drop(client);

  // A crash: the engine process dies; the supervisor starts a new one.
  let pid1 = shared.engine_pid().unwrap();
  shared.crash_engine();
  let (i, s) = host.wait_for(i + 1, Duration::from_secs(30), |s| s.running);
  assert_eq!(s.restarts, 1, "{s:?}");
  let pid2 = shared.engine_pid().unwrap();
  assert_ne!(pid1, pid2);
  wait_dead(pid1);
  let client = shared.client().unwrap();
  client.health().unwrap();
  tokens.push(client.token_for_test());
  assert_ne!(tokens[0], tokens[1], "a fresh token per start");
  drop(client);
  assert!(host.logs_contain("the engine exited"));

  // unix: a hung engine (stopped) is restarted after failed health checks.
  #[cfg(unix)]
  let (i, pid2) = {
    // SAFETY: stops our own child.
    unsafe { libc::kill(pid2 as libc::pid_t, libc::SIGSTOP) };
    let (i, s) = host.wait_for(i + 1, Duration::from_secs(30), |s| s.running);
    assert_eq!(s.restarts, 2, "{s:?}");
    assert!(host.logs_contain("the engine stopped answering"));
    wait_dead(pid2);
    tokens.push(shared.client().unwrap().token_for_test());
    (i, shared.engine_pid().unwrap())
  };
  let _ = i;

  // App-side shutdown: the supervisor returns, the engine is gone.
  let started = Instant::now();
  shared.shutdown();
  runner.join().unwrap();
  assert!(
    started.elapsed() < Duration::from_secs(5),
    "{:?}",
    started.elapsed()
  );
  wait_dead(pid2);
  assert!(shared.client().is_none());

  // The profile lock is free again, and the lifeline works: a new engine on
  // the same data dir starts, and exits with status 0 when its stdin closes.
  let mut cmd = engine_command(
    &exe,
    [
      std::ffi::OsStr::new("--data-dir"),
      data_dir.as_os_str(),
      std::ffi::OsStr::new("serve"),
    ],
  );
  cmd
    .env(crate::web_server::ENV_STDIN_LIFELINE, "1")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
  let mut child = cmd.spawn().unwrap();
  let (tx, rx) = std::sync::mpsc::channel();
  let out = child.stdout.take().unwrap();
  std::thread::spawn(move || {
    super::ready::read_stdout(out, |e| {
      let _ = tx.send(matches!(e, super::ready::StdoutEvent::Ready(Ok(_))));
    })
  });
  assert!(
    rx.recv_timeout(Duration::from_secs(15)).unwrap(),
    "a second engine on the same profile did not start"
  );
  drop(child.stdin.take());
  let deadline = Instant::now() + Duration::from_secs(10);
  let code = loop {
    if let Some(s) = child.try_wait().unwrap() {
      break s;
    }
    assert!(
      Instant::now() < deadline,
      "stdin EOF did not stop the engine"
    );
    std::thread::sleep(Duration::from_millis(50));
  };
  assert!(code.success(), "{code:?}");

  for t in &tokens {
    host.assert_never_leaked(t);
  }
  let _ = std::fs::remove_dir_all(data_dir.parent().unwrap());
}
