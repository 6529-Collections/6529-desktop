//! Only the child that bound this port can announce it on its stdout pipe.
//! An HTTP reply alone could come from a different process during startup.

use std::io::{self, Read, Write};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Listeners {
  Both,
  Ipv4Only,
}

// Keep forwarding stdout after readiness. Bound the parser even if the child
// writes an arbitrary amount of output without a newline.
pub(super) fn relay(
  mut input: impl Read,
  mut log: impl Write,
  port: u16,
  announced: &OnceLock<Listeners>,
) -> io::Result<()> {
  let ipv4 = format!("READY4 http://localhost:{port}");
  let ready = format!("READY http://localhost:{port}");
  // dev/fake-web is also used in packaged smoke tests.
  let fake = format!("fake web listening on http://127.0.0.1:{port}");
  let mut buf = [0u8; 8192];
  let mut line = Vec::with_capacity(64);
  loop {
    let n = match input.read(&mut buf) {
      Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
      other => other?,
    };
    if n == 0 {
      return Ok(());
    }
    // A log write error must not close the child's pipe.
    let _ = log.write_all(&buf[..n]);
    if announced.get().is_some() {
      continue;
    }
    for &byte in &buf[..n] {
      if byte == b'\n' {
        let text = line.strip_suffix(b"\r").unwrap_or(&line);
        if text == ready.as_bytes() || text == fake.as_bytes() {
          let _ = announced.set(Listeners::Both);
          break;
        }
        if text == ipv4.as_bytes() {
          let _ = announced.set(Listeners::Ipv4Only);
          break;
        }
        line.clear();
      } else if line.len() < 64 {
        line.push(byte);
      }
    }
  }
}

pub(super) fn check(
  announced: Option<Listeners>,
  running: impl Fn() -> Result<(), String>,
  probe: impl FnOnce(Listeners) -> Result<bool, String>,
) -> Result<bool, String> {
  running()?;
  let Some(listeners) = announced else {
    return Ok(false);
  };
  if !probe(listeners)? {
    return Ok(false);
  }
  // The HTTP probe may have blocked while Node exited.
  running()?;
  Ok(true)
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::cell::Cell;

  #[test]
  fn only_the_childs_exact_port_and_complete_line_count() {
    for (line, expected) in [
      ("READY http://localhost:4321\n", Some(Listeners::Both)),
      (
        "READY4 http://localhost:4321\r\n",
        Some(Listeners::Ipv4Only),
      ),
      (
        "READY4 http://localhost:4321\nREADY http://localhost:4321\n",
        Some(Listeners::Ipv4Only),
      ),
      ("READY4 http://localhost:4321", None),
      ("READY4 http://localhost:6529\n", None),
      (
        "fake web listening on http://127.0.0.1:4321\r\n",
        Some(Listeners::Both),
      ),
      ("READY http://localhost:4321", None),
      ("READY http://localhost:43210\n", None),
      ("READY http://localhost:6529\n", None),
      ("log: READY http://localhost:4321\n", None),
      ("fake web listening on http://127.0.0.1:6529\n", None),
      ("ERROR EADDRINUSE\n", None),
    ] {
      let announced = OnceLock::new();
      let output = format!("{}\n{line}", "x".repeat(8190));
      let mut log = vec![];
      relay(output.as_bytes(), &mut log, 4321, &announced).unwrap();
      assert_eq!(announced.get().copied(), expected, "{line}");
      assert_eq!(log, output.as_bytes());
    }
  }

  #[test]
  fn a_busy_listener_cannot_answer_for_node_and_exit_during_probe_is_fatal() {
    assert!(!check(None, || Ok(()), |_| panic!("never contact the other app")).unwrap());
    assert!(check(None, || Err("bind failed".into()), |_| panic!()).is_err());
    assert!(!check(Some(Listeners::Both), || Ok(()), |_| Ok(false)).unwrap());
    assert!(check(Some(Listeners::Both), || Ok(()), |_| Ok(true)).unwrap());
    let alive = Cell::new(true);
    let check_alive = || {
      if alive.get() {
        Ok(())
      } else {
        Err("exited".into())
      }
    };
    assert!(check(Some(Listeners::Both), check_alive, |_| Ok(
      alive.replace(false)
    ))
    .is_err());
  }
}
