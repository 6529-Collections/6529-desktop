// OWNER: frames-and-signals.
//
// unix: SIGTERM, SIGINT and SIGHUP make the host quit the normal way, so the
// web server and the engine are stopped by the same code as a normal quit
// (`RunEvent::Exit` in lib.rs). Without this the default action ends the
// host at once and its children keep running (docs/child-lifeline.md covers
// the cases no handler can catch: SIGKILL and crashes).
//
// How: a classic self-pipe. The handler only writes the signal number to a
// non-blocking, close-on-exec pipe (async-signal-safe); a thread reads it and
// asks the app to exit. If the app has not exited after GRACE (a stuck event
// loop), or on a second signal, that thread stops the children itself and
// exits the process. A signal ignored when the host started (e.g. SIGHUP under
// `nohup`) stays ignored.
//
// Why not block the signals and `sigwait`: a blocked mask is inherited by
// every child, and on macOS Rust's `Command` does not reset it (measured:
// `sleep` and `sh` started by a host with SIGTERM blocked survive SIGTERM), so
// the SIGTERM that `ChildTree::kill` sends would be ignored. Handlers, unlike
// masks, are reset to the default action by `exec`.
//
// Windows: nothing to do. The children live in a kill-on-close job object,
// and a GUI app gets no console signals.

#[cfg(unix)]
mod imp {
  use std::sync::atomic::{AtomicI32, Ordering};
  use std::sync::OnceLock;
  use std::time::Duration;

  use tauri::AppHandle;

  use crate::web_server::log_host;

  pub const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
  const GRACE: Duration = Duration::from_secs(5);

  /// Write end of the self-pipe, for the handler. -1 until installed.
  static WRITE_FD: AtomicI32 = AtomicI32::new(-1);
  /// Read end of the self-pipe, once installed.
  static READ_FD: OnceLock<Result<libc::c_int, String>> = OnceLock::new();

  #[cfg(any(target_os = "linux", target_os = "android"))]
  unsafe fn errno_location() -> *mut libc::c_int {
    libc::__errno_location()
  }
  #[cfg(not(any(target_os = "linux", target_os = "android")))]
  unsafe fn errno_location() -> *mut libc::c_int {
    libc::__error()
  }

  extern "C" fn on_signal(sig: libc::c_int) {
    // Async-signal-safe only: one write(2), errno preserved.
    // SAFETY: errno is thread-local; the fd is a pipe we own (or -1).
    unsafe {
      let errno = errno_location();
      let saved = *errno;
      let fd = WRITE_FD.load(Ordering::Relaxed);
      if fd >= 0 {
        let byte = sig as u8;
        let _ = libc::write(fd, std::ptr::addr_of!(byte).cast(), 1);
      }
      *errno = saved;
    }
  }

  fn name(sig: libc::c_int) -> &'static str {
    match sig {
      libc::SIGTERM => "SIGTERM",
      libc::SIGINT => "SIGINT",
      libc::SIGHUP => "SIGHUP",
      _ => "signal",
    }
  }

  fn last_error(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
  }

  /// Creates the self-pipe and installs the handlers, once per process.
  /// Returns the pipe's read end.
  pub fn install() -> Result<libc::c_int, String> {
    READ_FD
      .get_or_init(|| {
        let mut fds = [-1 as libc::c_int; 2];
        // SAFETY: plain syscalls on a local array and the fds they return.
        unsafe {
          if libc::pipe(fds.as_mut_ptr()) != 0 {
            return Err(last_error("pipe"));
          }
          for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
          }
          let flags = libc::fcntl(fds[1], libc::F_GETFL);
          libc::fcntl(fds[1], libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        WRITE_FD.store(fds[1], Ordering::SeqCst);
        for sig in SIGNALS {
          // SAFETY: sigaction with a zeroed, then filled, struct.
          unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(sig, std::ptr::null(), &mut old) == 0
              && old.sa_sigaction == libc::SIG_IGN
            {
              continue;
            }
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 {
              return Err(last_error(name(sig)));
            }
          }
        }
        Ok(fds[0])
      })
      .clone()
  }

  /// Blocks until the next signal arrives; `None` if the pipe broke.
  fn next_signal(fd: libc::c_int) -> Option<libc::c_int> {
    loop {
      let mut byte = 0u8;
      // SAFETY: reads one byte into a local.
      let n = unsafe { libc::read(fd, std::ptr::addr_of_mut!(byte).cast(), 1) };
      if n == 1 {
        return Some(libc::c_int::from(byte));
      }
      if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
        continue;
      }
      return None;
    }
  }

  pub fn listen(app: AppHandle) {
    let fd = match install() {
      Ok(fd) => fd,
      Err(err) => {
        return log_host(
          &app,
          &format!("signals: {err}; they keep their default action"),
        );
      }
    };
    let spawned = std::thread::Builder::new()
      .name("signals".into())
      .spawn(move || {
        let mut quitting = false;
        while let Some(sig) = next_signal(fd) {
          if quitting {
            stop_now(&app, sig);
          }
          quitting = true;
          log_host(&app, &format!("{}: quitting", name(sig)));
          app.exit(0);
          let app = app.clone();
          let _ = std::thread::Builder::new()
            .name("signals-grace".into())
            .spawn(move || {
              std::thread::sleep(GRACE);
              stop_now(&app, sig);
            });
        }
      });
    if spawned.is_err() {
      eprintln!("[6529 Desktop] could not start the signal thread");
    }
  }

  /// Stops the children directly and exits. Used when the normal quit did
  /// not finish in time or a second signal arrived.
  fn stop_now(app: &AppHandle, sig: libc::c_int) -> ! {
    log_host(
      app,
      &format!("{}: stopping children and exiting now", name(sig)),
    );
    crate::engine::shutdown(app);
    crate::web_server::shutdown(app);
    std::process::exit(128 + sig);
  }

  #[cfg(test)]
  mod tests {
    use super::*;
    use std::time::Instant;

    /// One test: the handlers are process-wide.
    #[test]
    fn handler_reports_the_signal_and_children_keep_default_signals() {
      let fd = install().unwrap();
      assert_eq!(install().unwrap(), fd, "installs once");
      // SAFETY: our handler is installed, so this does not end the process.
      unsafe { libc::raise(libc::SIGHUP) };
      assert_eq!(next_signal(fd), Some(libc::SIGHUP));
      assert_eq!(name(libc::SIGTERM), "SIGTERM");

      // A child started after the handlers are installed still dies on
      // SIGTERM: exec resets handlers, and no mask is left blocked.
      let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
      std::thread::sleep(Duration::from_millis(200));
      // SAFETY: signals our own child.
      unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
      let deadline = Instant::now() + Duration::from_secs(3);
      let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
          break Some(status);
        }
        if Instant::now() > deadline {
          let _ = child.kill();
          let _ = child.wait();
          break None;
        }
        std::thread::sleep(Duration::from_millis(20));
      };
      let status = status.expect("the child ignored SIGTERM");
      use std::os::unix::process::ExitStatusExt;
      assert_eq!(status.signal(), Some(libc::SIGTERM));
    }
  }
}

/// Makes SIGTERM, SIGINT and SIGHUP quit the app the normal way. Call first
/// in setup, before any child process starts. No-op on Windows.
pub fn listen(app: &tauri::AppHandle) {
  #[cfg(unix)]
  imp::listen(app.clone());
  #[cfg(not(unix))]
  let _ = app;
}
