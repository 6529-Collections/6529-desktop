// OWNER: engine.
//
// The engine's ready line (6529-client docs/serve.md, "The contract with the
// host"): after binding, `c6529 serve` writes exactly one line to stdout and
// nothing else, ever:
//
//   {"v":1,"host":"127.0.0.1","port":53110,"token":"<64 lowercase hex digits>"}
//
// Parsing is strict: anything but one well-formed v1 line is refused, and the
// host then treats the engine as failed. The token lives only in `Token`:
// zeroed on drop, redacted in `Debug`, no `Display`, never serialised.

use std::fmt;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use zeroize::Zeroizing;

/// The longest ready line accepted, newline excluded. A real one is about 110
/// bytes (a 5-digit port, `127.0.0.1`).
pub const MAX_READY_LINE: usize = 256;
/// The only line format this host understands.
pub const READY_LINE_VERSION: u64 = 1;
const TOKEN_HEX_LEN: usize = 64;

/// The engine's bearer token, as the 64 hex digits it is sent as.
pub struct Token(Zeroizing<String>);

impl Token {
  /// `Bearer <token>` for the `Authorization` header. The returned string is
  /// zeroed when dropped too.
  pub fn bearer(&self) -> Zeroizing<String> {
    let mut value = Zeroizing::new(String::with_capacity(7 + TOKEN_HEX_LEN));
    value.push_str("Bearer ");
    value.push_str(&self.0);
    value
  }

  /// Replaces every occurrence of the token in `text` (defence in depth for
  /// lines the engine writes to stderr, which must never contain it anyway).
  pub fn redact(&self, text: &str) -> String {
    text.replace(self.0.as_str(), "<redacted>")
  }

  #[cfg(test)]
  pub fn expose_for_test(&self) -> &str {
    &self.0
  }
}

impl fmt::Debug for Token {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str("Token(<redacted>)")
  }
}

/// A parsed, valid ready line.
#[derive(Debug)]
pub struct ReadyLine {
  pub host: IpAddr,
  pub port: u16,
  pub token: Token,
}

/// Why a ready line was refused. No variant carries any of the line's text,
/// so an error can be logged or shown without leaking the token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadyError {
  /// stdout ended (the engine exited) before a full line.
  Eof,
  /// No newline within `MAX_READY_LINE` bytes.
  TooLong,
  /// Bytes followed the ready line on stdout.
  ExtraOutput,
  /// Not UTF-8, not a JSON object of exactly the four fields, a duplicate or
  /// unknown field, a carriage return.
  Malformed,
  /// A `v` this host does not understand.
  UnsupportedVersion(u64),
  /// `host` is neither `127.0.0.1` nor `::1`.
  BadHost,
  /// `port` is 0.
  BadPort,
  /// `token` is not exactly 64 lowercase hex digits.
  BadToken,
}

impl fmt::Display for ReadyError {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      ReadyError::Eof => f.write_str("the engine exited before it was ready"),
      ReadyError::TooLong => f.write_str("the engine's ready line is too long"),
      ReadyError::ExtraOutput => f.write_str("the engine wrote more than its ready line"),
      ReadyError::Malformed => f.write_str("the engine's ready line is malformed"),
      ReadyError::UnsupportedVersion(v) => {
        write!(
          f,
          "the engine's ready line has an unsupported version ({v})"
        )
      }
      ReadyError::BadHost => f.write_str("the engine's ready line names a non-loopback host"),
      ReadyError::BadPort => f.write_str("the engine's ready line has no port"),
      ReadyError::BadToken => f.write_str("the engine's ready line has a malformed token"),
    }
  }
}

#[derive(serde::Deserialize)]
struct VersionOnly {
  v: u64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
  v: u64,
  host: String,
  port: u16,
  token: String,
}

/// Parses one ready line, without its trailing `\n`.
pub fn parse_ready_line(line: &[u8]) -> Result<ReadyLine, ReadyError> {
  if line.len() > MAX_READY_LINE {
    return Err(ReadyError::TooLong);
  }
  if line.contains(&b'\r') || line.contains(&b'\n') {
    return Err(ReadyError::Malformed);
  }
  // The version first, so a newer format is reported as such rather than as
  // malformed. serde_json errors are dropped: they can quote the input.
  let version: VersionOnly = serde_json::from_slice(line).map_err(|_| ReadyError::Malformed)?;
  if version.v != READY_LINE_VERSION {
    return Err(ReadyError::UnsupportedVersion(version.v));
  }
  let wire: Wire = serde_json::from_slice(line).map_err(|_| ReadyError::Malformed)?;
  let token = Token(Zeroizing::new(wire.token));
  debug_assert_eq!(wire.v, READY_LINE_VERSION);
  let host = match wire.host.as_str() {
    "127.0.0.1" => IpAddr::V4(Ipv4Addr::LOCALHOST),
    "::1" => IpAddr::V6(Ipv6Addr::LOCALHOST),
    _ => return Err(ReadyError::BadHost),
  };
  if wire.port == 0 {
    return Err(ReadyError::BadPort);
  }
  let hex = token.0.as_bytes();
  if hex.len() != TOKEN_HEX_LEN || !hex.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
    return Err(ReadyError::BadToken);
  }
  Ok(ReadyLine {
    host,
    port: wire.port,
    token,
  })
}

/// What the engine's stdout reader reports.
#[derive(Debug)]
pub enum StdoutEvent {
  /// The first line, parsed (or why it was refused). Sent once.
  Ready(Result<ReadyLine, ReadyError>),
  /// Output after a valid ready line: the engine broke its contract.
  ExtraOutput,
}

/// Reads the engine's stdout until the ready line, sends it, then watches for
/// anything more. Returns when stdout ends or the contract is broken (it
/// then stops reading; the supervisor kills the engine). Every byte read
/// before the newline is held in a zeroed buffer.
pub fn read_stdout(mut out: impl Read, send: impl Fn(StdoutEvent)) {
  let mut line = Zeroizing::new(Vec::<u8>::with_capacity(MAX_READY_LINE + 1));
  let mut chunk = Zeroizing::new([0u8; 512]);
  loop {
    let n = match out.read(&mut chunk[..]) {
      Ok(0) | Err(_) => {
        send(StdoutEvent::Ready(Err(ReadyError::Eof)));
        return;
      }
      Ok(n) => n,
    };
    let data = &chunk[..n];
    if let Some(i) = data.iter().position(|&b| b == b'\n') {
      if line.len() + i > MAX_READY_LINE {
        send(StdoutEvent::Ready(Err(ReadyError::TooLong)));
        return;
      }
      line.extend_from_slice(&data[..i]);
      if i + 1 < n {
        send(StdoutEvent::Ready(Err(ReadyError::ExtraOutput)));
        return;
      }
      send(StdoutEvent::Ready(parse_ready_line(&line)));
      break;
    }
    if line.len() + n > MAX_READY_LINE {
      send(StdoutEvent::Ready(Err(ReadyError::TooLong)));
      return;
    }
    line.extend_from_slice(data);
  }
  drop(line);
  // After the ready line: one more byte is a broken contract; EOF is the
  // engine exiting, which the supervisor sees through the process itself.
  let mut one = [0u8; 1];
  if let Ok(1..) = out.read(&mut one) {
    send(StdoutEvent::ExtraOutput);
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::sync::Mutex;

  const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

  fn good() -> String {
    format!(r#"{{"v":1,"host":"127.0.0.1","port":53110,"token":"{TOKEN}"}}"#)
  }

  #[test]
  fn parses_a_good_line() {
    let r = parse_ready_line(good().as_bytes()).unwrap();
    assert_eq!(r.host, IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_eq!(r.port, 53110);
    assert_eq!(r.token.expose_for_test(), TOKEN);
    assert_eq!(&*r.token.bearer(), &format!("Bearer {TOKEN}"));
    let v6 = format!(r#"{{"v":1,"host":"::1","port":1,"token":"{TOKEN}"}}"#);
    assert_eq!(
      parse_ready_line(v6.as_bytes()).unwrap().host,
      IpAddr::V6(Ipv6Addr::LOCALHOST)
    );
    // Field order and JSON whitespace do not matter.
    let reordered = format!(r#"{{ "token": "{TOKEN}", "port": 2, "host": "127.0.0.1", "v": 1 }}"#);
    assert!(parse_ready_line(reordered.as_bytes()).is_ok());
  }

  #[test]
  fn refuses_malformed_lines() {
    let cases = [
      String::new(),
      "not json".into(),
      "[]".into(),
      "{}".into(),
      format!("{}\r", good()),
      format!("\u{feff}{}", good()),
      r#"{"v":1,"host":"127.0.0.1","port":53110}"#.to_string(),
      format!(r#"{{"v":1,"host":"127.0.0.1","port":53110,"token":"{TOKEN}","x":1}}"#),
      format!(r#"{{"v":1,"host":"127.0.0.1","port":53110,"port":5,"token":"{TOKEN}"}}"#),
      format!(r#"{{"v":1,"host":"127.0.0.1","port":"53110","token":"{TOKEN}"}}"#),
      format!(r#"{{"v":1,"host":"127.0.0.1","port":70000,"token":"{TOKEN}"}}"#),
      format!(r#"{{"v":1,"host":"127.0.0.1","port":-1,"token":"{TOKEN}"}}"#),
      format!(r#"{{"v":"1","host":"127.0.0.1","port":1,"token":"{TOKEN}"}}"#),
      format!("{} {}", good(), good()),
    ];
    for case in cases {
      assert_eq!(
        parse_ready_line(case.as_bytes()).unwrap_err(),
        ReadyError::Malformed,
        "{case:?}"
      );
    }
    assert_eq!(
      parse_ready_line(&[0xff, 0xfe]).unwrap_err(),
      ReadyError::Malformed
    );
  }

  #[test]
  fn refuses_bad_values() {
    let line = |host: &str, port: u32, token: &str| {
      format!(r#"{{"v":1,"host":"{host}","port":{port},"token":"{token}"}}"#)
    };
    let err = |s: String| parse_ready_line(s.as_bytes()).unwrap_err();
    for host in [
      "0.0.0.0",
      "localhost",
      "127.0.0.2",
      "[::1]",
      "192.168.1.1",
      "",
    ] {
      assert_eq!(err(line(host, 1, TOKEN)), ReadyError::BadHost, "{host}");
    }
    assert_eq!(err(line("127.0.0.1", 0, TOKEN)), ReadyError::BadPort);
    let upper = TOKEN.to_uppercase();
    let short = &TOKEN[..63];
    let long = format!("{TOKEN}0");
    let nonhex = format!("{}g", &TOKEN[..63]);
    for token in [upper.as_str(), short, long.as_str(), nonhex.as_str(), ""] {
      assert_eq!(
        err(line("127.0.0.1", 1, token)),
        ReadyError::BadToken,
        "{token}"
      );
    }
  }

  #[test]
  fn refuses_other_versions() {
    for v in [0u64, 2, 99] {
      let s = format!(r#"{{"v":{v},"host":"127.0.0.1","port":1,"token":"{TOKEN}"}}"#);
      assert_eq!(
        parse_ready_line(s.as_bytes()).unwrap_err(),
        ReadyError::UnsupportedVersion(v)
      );
    }
    // A future format with other fields is still reported as a version issue.
    let v2 = r#"{"v":2,"socket":"/run/x"}"#;
    assert_eq!(
      parse_ready_line(v2.as_bytes()).unwrap_err(),
      ReadyError::UnsupportedVersion(2)
    );
  }

  #[test]
  fn refuses_oversized_lines() {
    let padded = format!(
      r#"{{"v":1,"host":"127.0.0.1","port":1,"token":"{TOKEN}"{}}}"#,
      " ".repeat(MAX_READY_LINE)
    );
    assert_eq!(
      parse_ready_line(padded.as_bytes()).unwrap_err(),
      ReadyError::TooLong
    );
    let events = run_reader(vec![b"x".repeat(MAX_READY_LINE + 1)]);
    assert_eq!(events, ["Err(TooLong)"]);
    // Split across reads, newline after the limit.
    let events = run_reader(vec![b"x".repeat(200), b"x".repeat(100), b"\n".to_vec()]);
    assert_eq!(events, ["Err(TooLong)"]);
    // A gigabyte of output without a newline is never buffered.
    struct Endless;
    impl Read for Endless {
      fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        buf.fill(b'a');
        Ok(buf.len())
      }
    }
    let got = Mutex::new(Vec::new());
    read_stdout(Endless, |e| got.lock().unwrap().push(describe(&e)));
    assert_eq!(got.into_inner().unwrap(), ["Err(TooLong)"]);
  }

  /// Feeds `reads` to `read_stdout` one read at a time.
  fn run_reader(reads: Vec<Vec<u8>>) -> Vec<String> {
    struct Chunks(std::collections::VecDeque<Vec<u8>>);
    impl Read for Chunks {
      fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.0.pop_front() {
          None => Ok(0),
          Some(mut c) => {
            // A short buffer gets the start; the rest is the next read.
            if c.len() > buf.len() {
              self.0.push_front(c.split_off(buf.len()));
            }
            buf[..c.len()].copy_from_slice(&c);
            Ok(c.len())
          }
        }
      }
    }
    let got = Mutex::new(Vec::new());
    read_stdout(Chunks(reads.into()), |e| {
      got.lock().unwrap().push(describe(&e))
    });
    got.into_inner().unwrap()
  }

  fn describe(e: &StdoutEvent) -> String {
    match e {
      StdoutEvent::Ready(Ok(r)) => format!("Ok({})", r.port),
      StdoutEvent::Ready(Err(e)) => format!("Err({e:?})"),
      StdoutEvent::ExtraOutput => "Extra".into(),
    }
  }

  #[test]
  fn reader_takes_one_line_and_watches_for_more() {
    let line = format!("{}\n", good()).into_bytes();
    assert_eq!(run_reader(vec![line.clone()]), ["Ok(53110)"]);
    // Split across reads.
    let (a, b) = line.split_at(20);
    assert_eq!(run_reader(vec![a.to_vec(), b.to_vec()]), ["Ok(53110)"]);
    // Extra output in the same read as the line: refused outright.
    let mut joined = line.clone();
    joined.extend_from_slice(b"hello\n");
    assert_eq!(run_reader(vec![joined]), ["Err(ExtraOutput)"]);
    // Extra output later: the line counts, then the contract breach is reported.
    assert_eq!(
      run_reader(vec![line.clone(), b"later".to_vec()]),
      ["Ok(53110)", "Extra"]
    );
    // EOF before a newline.
    assert_eq!(run_reader(vec![good().into_bytes()]), ["Err(Eof)"]);
    assert_eq!(run_reader(vec![]), ["Err(Eof)"]);
    // A refused line is reported once.
    assert_eq!(run_reader(vec![b"{}\n".to_vec()]), ["Err(Malformed)"]);
  }

  #[test]
  fn token_never_shows_in_debug_or_errors() {
    let r = parse_ready_line(good().as_bytes()).unwrap();
    let debug = format!("{r:?}");
    assert!(!debug.contains(TOKEN), "{debug}");
    assert!(debug.contains("<redacted>"));
    assert_eq!(
      r.token.redact(&format!("x {TOKEN} y {TOKEN}")),
      "x <redacted> y <redacted>"
    );
    // Error texts for every refusal carry nothing from the line.
    let bad = format!(r#"{{"v":1,"host":"127.0.0.1","port":"{TOKEN}","token":"{TOKEN}"}}"#);
    let e = parse_ready_line(bad.as_bytes()).unwrap_err();
    assert!(!format!("{e} {e:?}").contains(TOKEN));
  }
}
