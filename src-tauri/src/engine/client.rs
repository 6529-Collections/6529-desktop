// OWNER: engine.
//
// The host's one client for the engine's loopback API (6529-client
// docs/serve.md, "The API, version 1"). Later features call the engine through
// this module, never with their own HTTP code, and never from the page.
//
// The contract this client keeps:
// - Plain HTTP/1.1 to the address from the ready line, `Host: <ip>:<port>`
//   (ureq derives it from the URL), `Authorization: Bearer <token>`.
// - No `Origin`, no `Sec-Fetch-*` (ureq sends neither), no proxy: ureq would
//   otherwise read HTTP_PROXY and friends from the environment and hand the
//   token to a proxy.
// - No redirects, no pooled connections (the engine closes each connection),
//   short timeouts, a capped response body.
// - Errors carry no URL, header or body, so they can be logged and shown.

use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use serde::de::DeserializeOwned;

use super::ready::{ReadyLine, Token};

/// Per request, connect included. The engine answers from memory.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
/// Largest response body read. v1 bodies are under 200 bytes.
const MAX_BODY: u64 = 16 * 1024;
/// The API version this client speaks.
pub const API_VERSION: u64 = 1;

/// `GET /v1/version`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct VersionInfo {
  pub v: u64,
  pub engine: String,
  pub api: u64,
  pub commit: Option<String>,
}

impl VersionInfo {
  /// `0.1.0`, or `0.1.0+g<12 hex>` with a commit: the same text as
  /// `c6529 --version`. A commit that is not plain hex is left out.
  pub fn display_version(&self) -> String {
    match &self.commit {
      Some(c) if c.len() >= 7 && c.bytes().all(|b| b.is_ascii_hexdigit()) => {
        format!("{}+g{}", self.engine, &c[..c.len().min(12)])
      }
      _ => self.engine.clone(),
    }
  }
}

/// `GET /v1/status`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct StatusInfo {
  pub v: u64,
  pub uptime_s: u64,
  pub profile_store: bool,
}

#[derive(serde::Deserialize)]
struct HealthInfo {
  v: u64,
  ok: bool,
}

/// Why a call failed. No variant carries the URL, the token or a body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
  /// Could not connect, timed out, or the connection broke.
  Transport(String),
  /// A non-200 answer.
  Status(u16),
  /// A 200 whose body is not the expected JSON (or another API version).
  Body,
}

impl std::fmt::Display for ClientError {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      ClientError::Transport(e) => write!(f, "the engine did not answer ({e})"),
      ClientError::Status(s) => write!(f, "the engine answered with status {s}"),
      ClientError::Body => f.write_str("the engine's answer was not understood"),
    }
  }
}

/// A client bound to one engine process (one ready line).
pub struct EngineClient {
  addr: SocketAddr,
  token: Token,
  agent: ureq::Agent,
}

impl std::fmt::Debug for EngineClient {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    // Neither the token nor the port: this may end up in a log line.
    f.write_str("EngineClient { .. }")
  }
}

impl EngineClient {
  pub fn new(ready: ReadyLine) -> Self {
    let agent: ureq::Agent = ureq::Agent::config_builder()
      .proxy(None)
      .timeout_global(Some(REQUEST_TIMEOUT))
      .http_status_as_error(false)
      .max_redirects(0)
      .max_idle_connections(0)
      .max_idle_connections_per_host(0)
      .user_agent(concat!("6529-desktop/", env!("CARGO_PKG_VERSION")))
      .accept("application/json")
      .build()
      .into();
    Self {
      addr: SocketAddr::new(ready.host, ready.port),
      token: ready.token,
      agent,
    }
  }

  /// `GET /v1/health`: `Ok(())` when the engine says it is fine.
  pub fn health(&self) -> Result<(), ClientError> {
    let h: HealthInfo = self.get("/v1/health")?;
    if h.ok {
      Ok(())
    } else {
      Err(ClientError::Body)
    }
  }

  pub fn version(&self) -> Result<VersionInfo, ClientError> {
    self.get("/v1/version")
  }

  pub fn status(&self) -> Result<StatusInfo, ClientError> {
    self.get("/v1/status")
  }

  /// Replaces the token in `text`, for engine output the host logs.
  pub fn redact(&self, text: &str) -> String {
    self.token.redact(text)
  }

  #[cfg(test)]
  pub fn token_for_test(&self) -> String {
    self.token.expose_for_test().to_string()
  }

  /// `http://127.0.0.1:<port>` or `http://[::1]:<port>`.
  fn base(&self) -> String {
    match self.addr.ip() {
      IpAddr::V4(ip) => format!("http://{ip}:{}", self.addr.port()),
      IpAddr::V6(ip) => format!("http://[{ip}]:{}", self.addr.port()),
    }
  }

  fn get<T: DeserializeOwned + Versioned>(&self, path: &str) -> Result<T, ClientError> {
    let url = format!("{}{path}", self.base());
    let bearer = self.token.bearer();
    let mut response = self
      .agent
      .get(&url)
      .header("Authorization", bearer.as_str())
      .call()
      .map_err(transport)?;
    drop(bearer);
    let status = response.status().as_u16();
    if status != 200 {
      return Err(ClientError::Status(status));
    }
    let mut body = Vec::new();
    response
      .body_mut()
      .as_reader()
      .take(MAX_BODY)
      .read_to_end(&mut body)
      .map_err(|_| ClientError::Transport("could not read the answer".into()))?;
    let value: T = serde_json::from_slice(&body).map_err(|_| ClientError::Body)?;
    if value.api_version() != API_VERSION {
      return Err(ClientError::Body);
    }
    Ok(value)
  }
}

trait Versioned {
  fn api_version(&self) -> u64;
}
impl Versioned for HealthInfo {
  fn api_version(&self) -> u64 {
    self.v
  }
}
impl Versioned for VersionInfo {
  fn api_version(&self) -> u64 {
    self.v
  }
}
impl Versioned for StatusInfo {
  fn api_version(&self) -> u64 {
    self.v
  }
}

fn transport(err: ureq::Error) -> ClientError {
  ClientError::Transport(match err {
    ureq::Error::Timeout(_) => "timed out".into(),
    ureq::Error::ConnectionFailed => "connection refused".into(),
    ureq::Error::Io(e) => format!("{:?}", e.kind()),
    _ => "request failed".into(),
  })
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::io::{BufRead, BufReader, Write};
  use std::net::TcpListener;

  const TOKEN: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

  fn client_for(port: u16) -> EngineClient {
    let line = format!(r#"{{"v":1,"host":"127.0.0.1","port":{port},"token":"{TOKEN}"}}"#);
    EngineClient::new(super::super::ready::parse_ready_line(line.as_bytes()).unwrap())
  }

  /// A one-shot server: records the request head, answers with `response`.
  fn serve_once(response: &'static str) -> (u16, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
      let (stream, _) = listener.accept().unwrap();
      let mut reader = BufReader::new(stream.try_clone().unwrap());
      let mut head = Vec::new();
      loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
          break;
        }
        head.push(line.trim_end().to_string());
      }
      let mut stream = stream;
      stream.write_all(response.as_bytes()).unwrap();
      head
    });
    (port, handle)
  }

  #[test]
  fn sends_exactly_the_contract_headers() {
    let body = r#"{"v":1,"ok":true}"#;
    let response: &'static str = Box::leak(
      format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
      )
      .into_boxed_str(),
    );
    let (port, server) = serve_once(response);
    // A proxy in the environment must be ignored (`proxy(None)`). Tests in
    // this binary run in parallel, so only check that the request reached us
    // directly rather than setting process-wide variables.
    client_for(port).health().unwrap();
    let head = server.join().unwrap();
    assert_eq!(head[0], "GET /v1/health HTTP/1.1");
    let lower: Vec<String> = head.iter().map(|h| h.to_ascii_lowercase()).collect();
    assert!(
      lower.contains(&format!("host: 127.0.0.1:{port}")),
      "{head:?}"
    );
    assert!(
      lower.contains(&format!("authorization: bearer {TOKEN}")),
      "{head:?}"
    );
    for h in &lower {
      assert!(!h.starts_with("origin:"), "{h}");
      assert!(!h.starts_with("sec-fetch-"), "{h}");
      assert!(!h.starts_with("cookie:"), "{h}");
    }
  }

  #[test]
  fn refusals_and_bad_bodies_are_errors() {
    let (port, server) =
      serve_once("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    assert_eq!(client_for(port).health(), Err(ClientError::Status(401)));
    server.join().unwrap();

    let (port, server) = serve_once(
      "HTTP/1.1 200 OK\r\nContent-Length: 17\r\nConnection: close\r\n\r\n{\"v\":2,\"ok\":true}",
    );
    assert_eq!(client_for(port).health(), Err(ClientError::Body));
    server.join().unwrap();

    let (port, server) = serve_once(
      "HTTP/1.1 302 Found\r\nLocation: http://example.com/\r\nContent-Length: 0\r\n\r\n",
    );
    assert_eq!(client_for(port).health(), Err(ClientError::Status(302)));
    server.join().unwrap();
  }

  #[test]
  fn no_server_is_a_transport_error() {
    let port = {
      let l = TcpListener::bind("127.0.0.1:0").unwrap();
      l.local_addr().unwrap().port()
    };
    let e = client_for(port).health().unwrap_err();
    assert!(matches!(e, ClientError::Transport(_)), "{e:?}");
    assert!(!e.to_string().contains(&port.to_string()));
  }

  #[test]
  fn debug_hides_token_and_port() {
    let c = client_for(4321);
    let d = format!("{c:?}");
    assert!(!d.contains(TOKEN) && !d.contains("4321"), "{d}");
  }

  #[test]
  fn display_versions() {
    let v = |commit: Option<&str>| VersionInfo {
      v: 1,
      engine: "0.1.0".into(),
      api: 1,
      commit: commit.map(Into::into),
    };
    assert_eq!(v(None).display_version(), "0.1.0");
    assert_eq!(
      v(Some("4d2198cd53d01354c675010de4610d49d34142b1")).display_version(),
      "0.1.0+g4d2198cd53d0"
    );
    assert_eq!(v(Some("4d2198c")).display_version(), "0.1.0+g4d2198c");
    assert_eq!(v(Some("<b>")).display_version(), "0.1.0");
  }
}
