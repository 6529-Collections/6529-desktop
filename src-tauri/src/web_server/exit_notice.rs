//! A non-reaping observation of one owned child. Register while the caller
//! exclusively owns the unreaped Child. Never look up its PID from a waiter.
//! The supervisor alone still checks status and owns the tree and lifeline.

use std::process::Child;
use std::sync::{Arc, Weak};
use std::time::Duration;

const RECHECK: Duration = Duration::from_secs(1);

/// The supervisor is the sole long-lived owner. A previous reader can
/// signal its original run only, and cannot keep native resources alive.
pub(crate) type Interrupt = Weak<ExitNotice>;

pub(crate) fn interrupt(signal: &Interrupt) {
  if let Some(notice) = signal.upgrade() {
    notice.signal();
  }
}

pub(crate) struct Observer(Option<Arc<ExitNotice>>);

impl Observer {
  pub(crate) fn new(child: &Child) -> Self {
    Self(ExitNotice::new(child).map(Arc::new))
  }

  pub(crate) fn signal(&self) -> Interrupt {
    self.0.as_ref().map(Arc::downgrade).unwrap_or_default()
  }

  /// False only when the caller needs its original polling interval.
  /// A wake or error requires an immediate status check. If still alive,
  /// the next iteration falls back rather than spinning on a signaled fd.
  pub(crate) fn wait(&mut self, remaining: Duration) -> bool {
    self.wait_with(remaining, ExitNotice::timed_out)
  }

  fn wait_with(
    &mut self,
    remaining: Duration,
    wait: impl FnOnce(&ExitNotice, u32) -> bool,
  ) -> bool {
    let Some(notice) = self.0.as_ref() else {
      return false;
    };
    let ms = remaining.min(RECHECK).as_nanos().div_ceil(1_000_000) as u32;
    if !wait(notice, ms) {
      self.0 = None;
    }
    true
  }
}

pub(crate) struct ExitNotice {
  #[cfg(windows)]
  handle: std::os::windows::io::OwnedHandle,
  #[cfg(windows)]
  cancel: std::os::windows::io::OwnedHandle,
  #[cfg(target_os = "linux")]
  cancel: std::os::fd::OwnedFd,
  #[cfg(any(target_os = "linux", target_os = "macos"))]
  fd: std::os::fd::OwnedFd,
}

impl ExitNotice {
  #[cfg(windows)]
  pub(crate) fn new(child: &Child) -> Option<Self> {
    use std::os::windows::io::{AsHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::Threading::CreateEventW;
    let handle = child.as_handle().try_clone_to_owned().ok()?;
    // SAFETY: private, unnamed, non-inheritable, initially unsignaled event.
    let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if event.is_null() {
      return None;
    }
    // SAFETY: the new handle is valid and has exactly one owner.
    Some(Self {
      handle,
      cancel: unsafe { OwnedHandle::from_raw_handle(event) },
    })
  }

  #[cfg(target_os = "linux")]
  pub(crate) fn new(child: &Child) -> Option<Self> {
    use std::os::fd::FromRawFd;
    // SAFETY: syscall takes the unreaped child's PID and zero flags. No
    // pointers. A successful call returns a new close-on-exec descriptor.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0u32) };
    if fd < 0 {
      return None;
    }
    // SAFETY: transfer the sole ownership of this new descriptor exactly once.
    let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) };
    // SAFETY: private, nonblocking, close-on-exec event counter.
    let event = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if event < 0 {
      return None;
    }
    // SAFETY: the new descriptor is valid and has exactly one owner.
    Some(Self {
      fd,
      cancel: unsafe { std::os::fd::OwnedFd::from_raw_fd(event) },
    })
  }

  #[cfg(target_os = "macos")]
  pub(crate) fn new(child: &Child) -> Option<Self> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: a fresh kqueue, owned by this function until moved to the waiter.
    let raw = unsafe { libc::kqueue() };
    if raw < 0 {
      return None;
    }
    // SAFETY: the new descriptor is valid and not owned by any other object.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let change = libc::kevent {
      ident: child.id() as libc::uintptr_t,
      filter: libc::EVFILT_PROC,
      flags: libc::EV_ADD | libc::EV_ONESHOT,
      fflags: libc::NOTE_EXIT,
      data: 0,
      udata: std::ptr::null_mut(),
    };
    let changes = [change, Self::user_event(libc::EV_ADD | libc::EV_CLEAR, 0)];
    // SAFETY: non-escaping pointers to two changes and one zero-initialized
    // siginfo_t. No event buffer is requested at registration. WNOWAIT leaves
    // status available to ChildTree. A child already gone before or during
    // registration must fall back to try_wait, never park on a missed exit.
    unsafe {
      let mut info: libc::siginfo_t = std::mem::zeroed();
      if libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) < 0
        || libc::kevent(
          raw,
          changes.as_ptr(),
          2,
          std::ptr::null_mut(),
          0,
          std::ptr::null(),
        ) != 0
        || libc::waitid(
          libc::P_PID,
          child.id() as libc::id_t,
          &mut info,
          libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        ) != 0
        || info.si_pid != 0
      {
        return None;
      }
    }
    Some(Self { fd })
  }

  #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
  pub(crate) fn new(_: &Child) -> Option<Self> {
    None
  }

  #[cfg(target_os = "macos")]
  fn user_event(flags: u16, fflags: u32) -> libc::kevent {
    libc::kevent {
      ident: 1,
      filter: libc::EVFILT_USER,
      flags,
      fflags,
      data: 0,
      udata: std::ptr::null_mut(),
    }
  }

  fn signal(&self) {
    #[cfg(target_os = "linux")]
    {
      use std::os::fd::AsRawFd;
      let one = 1u64.to_ne_bytes();
      // SAFETY: exactly eight valid bytes and a nonblocking event descriptor.
      unsafe {
        libc::write(self.cancel.as_raw_fd(), one.as_ptr().cast(), one.len());
      }
    }
    #[cfg(target_os = "macos")]
    {
      use std::os::fd::AsRawFd;
      let event = Self::user_event(0, libc::NOTE_TRIGGER);
      // SAFETY: the queue is owned, one change, no returned events.
      unsafe {
        libc::kevent(
          self.fd.as_raw_fd(),
          &event,
          1,
          std::ptr::null_mut(),
          0,
          std::ptr::null(),
        );
      }
    }
    #[cfg(windows)]
    {
      use std::os::windows::io::AsRawHandle;
      // SAFETY: a private event held for the duration of this call.
      unsafe {
        windows_sys::Win32::System::Threading::SetEvent(self.cancel.as_raw_handle());
      }
    }
  }

  #[cfg(windows)]
  fn timed_out(&self, ms: u32) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{Foundation::WAIT_TIMEOUT, System::Threading::WaitForMultipleObjects};
    let handles = [self.handle.as_raw_handle(), self.cancel.as_raw_handle()];
    // SAFETY: two distinct valid handles held throughout the finite wait.
    unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) == WAIT_TIMEOUT }
  }

  #[cfg(target_os = "linux")]
  fn timed_out(&self, ms: u32) -> bool {
    use std::os::fd::AsRawFd;
    let mut polls = [self.fd.as_raw_fd(), self.cancel.as_raw_fd()].map(|fd| libc::pollfd {
      fd,
      events: libc::POLLIN,
      revents: 0,
    });
    // SAFETY: two writable entries and both descriptors held throughout.
    unsafe { libc::poll(polls.as_mut_ptr(), 2, ms as i32) == 0 }
  }

  #[cfg(target_os = "macos")]
  fn timed_out(&self, ms: u32) -> bool {
    use std::os::fd::AsRawFd;
    let mut event = std::mem::MaybeUninit::<libc::kevent>::uninit();
    let timeout = libc::timespec {
      tv_sec: (ms / 1000).into(),
      tv_nsec: ((ms % 1000) * 1_000_000).into(),
    };
    // SAFETY: one writable slot and a valid finite timeout. No event data is read.
    unsafe {
      libc::kevent(
        self.fd.as_raw_fd(),
        std::ptr::null(),
        0,
        event.as_mut_ptr(),
        1,
        &timeout,
      ) == 0
    }
  }

  #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
  fn timed_out(&self, _: u32) -> bool {
    false
  }
}

// A fixture that keeps stdin open and never writes. No production command,
// data directory, socket or engine binary is involved.
#[cfg(test)]
pub(crate) fn fixture_child() -> Child {
  use std::process::{Command, Stdio};
  let mut cmd = if cfg!(windows) {
    let mut cmd = Command::new("cmd");
    cmd.args(["/D", "/Q", "/C", "set /p value= & exit /b 17"]);
    cmd
  } else {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "read -r line; exit 17"]);
    cmd
  };
  cmd
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .unwrap()
}

#[cfg(test)]
mod tests {
  use super::*;

  fn native(w: &Observer) -> bool {
    if w.0.is_some() {
      return true;
    }
    assert!(std::env::var_os("DESKTOP_REQUIRE_EXIT_NOTICE").is_none());
    false
  }

  #[test]
  fn silent_notice_has_finite_status_recheck_and_respects_health() {
    let mut child = fixture_child();
    let mut w = Observer::new(&child);
    if native(&w) {
      for (remaining, expected) in [(5000, 1000), (1000, 1000), (17, 17), (0, 0)] {
        assert!(w.wait_with(Duration::from_millis(remaining), |_, ms| {
          assert_eq!(ms, expected);
          true
        }));
      }
      child.kill().unwrap();
      // The native wait reports only a timeout even though the child died.
      // The next status check must still observe the exit.
      assert!(w.wait_with(Duration::from_secs(5), |_, ms| {
        assert_eq!(ms, 1000);
        true
      }));
      for _ in 0..100 {
        if child.try_wait().unwrap().is_some() {
          return;
        }
        std::thread::sleep(Duration::from_millis(10));
      }
      panic!("exit unavailable at the recheck");
    }
    drop(child.stdin.take());
    child.wait().unwrap();
  }

  #[test]
  fn wait_failure_checks_now_then_falls_back_without_spinning() {
    let mut child = fixture_child();
    let mut w = Observer::new(&child);
    let signal = w.signal();
    if native(&w) {
      assert!(w.wait_with(Duration::from_secs(5), |_, _| false));
      assert!(signal.upgrade().is_none());
    }
    assert!(!w.wait_with(Duration::from_secs(5), |_, _| panic!(
      "unexpected second native wait"
    )));
    drop(child.stdin.take());
    assert_eq!(child.wait().unwrap().code(), Some(17));
  }

  #[test]
  fn exit_at_registration_never_hangs_or_reaps() {
    for delay in [0, 40] {
      let mut child = fixture_child();
      child.kill().unwrap();
      std::thread::sleep(Duration::from_millis(delay));
      let mut w = Observer::new(&child);
      // Darwin may detect a pending status and decline the subscription.
      w.wait(Duration::from_secs(5));
      assert!(!child.wait().unwrap().success());
    }
  }

  #[test]
  fn late_interrupt_cannot_wake_a_replacement() {
    let mut old = fixture_child();
    let stale = Observer::new(&old).signal();
    drop(old.stdin.take());
    old.wait().unwrap();
    let mut child = fixture_child();
    let mut w = Observer::new(&child);
    assert!(stale.upgrade().is_none());
    interrupt(&stale);
    if native(&w) {
      let start = std::time::Instant::now();
      assert!(w.wait(Duration::from_millis(180)));
      assert!(start.elapsed() >= Duration::from_millis(150));
      assert!(w.0.is_some());
      interrupt(&w.signal());
      assert!(w.wait(Duration::from_secs(5)));
      assert!(w.0.is_none());
    }
    drop(child.stdin.take());
    child.wait().unwrap();
  }

  #[cfg(windows)]
  fn resources() -> usize {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut count = 0;
    // SAFETY: pseudo-handle of this process, valid writable count.
    unsafe {
      assert_ne!(GetProcessHandleCount(GetCurrentProcess(), &mut count), 0);
    }
    count as usize
  }
  #[cfg(unix)]
  fn resources() -> usize {
    std::fs::read_dir(if cfg!(target_os = "linux") {
      "/proc/self/fd"
    } else {
      "/dev/fd"
    })
    .unwrap()
    .count()
  }

  #[test]
  fn repeated_restart_releases_observers_and_descriptors() {
    // Process-wide counts require an isolated test invocation.
    let strict = std::env::var_os("DESKTOP_REQUIRE_EXIT_NOTICE").is_some();
    let cycle = || {
      let mut child = fixture_child();
      let mut w = Observer::new(&child);
      let signal = w.signal();
      if native(&w) {
        interrupt(&signal);
        assert!(w.wait(Duration::from_secs(5)));
      }
      drop(child.stdin.take());
      assert_eq!(child.wait().unwrap().code(), Some(17));
      drop(w);
      assert!(signal.upgrade().is_none());
    };
    cycle();
    let before = strict.then(resources);
    for _ in 0..16 {
      cycle();
    }
    assert_eq!(strict.then(resources), before);
  }
}
