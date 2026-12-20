// OWNER: bridge-auth
//
// Test-only mock of the 6529 API's session-v2 endpoints, with the real
// response shapes (6529seize-backend src/api-serverless/src/auth/auth.routes.ts
// and auth-session-v2.ts). Plain std HTTP/1.1, one thread per connection.
// No real signatures: a login is accepted when its server_signature was
// issued by this mock's session-nonce for the same address and the client
// signature is non-empty.
//
// Used by the unit tests, and as a standalone server for the end-to-end run
// (`serve_mock_api` in tests.rs, ignored by default).
//
// Extra endpoints for tests: GET /__mock/state (issued refresh tokens and
// sessions), GET /__mock/requests (recorded requests), POST /__mock/next
// (`{status, body, headers}`: the next /api/ request gets this answer).

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct Recorded {
  pub method: String,
  pub path: String,
  /// Lower-cased header names.
  pub headers: HashMap<String, String>,
  pub body: Value,
}

#[derive(Debug, Clone)]
pub struct Canned {
  pub status: u16,
  pub body: Value,
  pub headers: Vec<(String, String)>,
}

#[derive(Default)]
struct State {
  counter: u64,
  /// server_signature -> address
  nonces: HashMap<String, String>,
  /// "<client_type>:<address>" -> current refresh token
  sessions: HashMap<String, String>,
  /// access token -> (address, role)
  access: HashMap<String, (String, Option<String>)>,
  /// share code -> (address, role, target, encrypted_device_setup)
  shares: HashMap<String, (String, Option<String>, String, Option<String>)>,
  /// every refresh token ever issued (to prove none reached the page)
  issued_refresh_tokens: Vec<String>,
  requests: Vec<Recorded>,
  next: VecDeque<Canned>,
}

#[derive(Clone)]
pub struct MockApi {
  pub base: String,
  state: Arc<Mutex<State>>,
}

impl MockApi {
  /// Starts on 127.0.0.1:`port` (0: any free port) in background threads.
  pub fn start(port: u16) -> Self {
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind mock api");
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let state = Arc::new(Mutex::new(State::default()));
    let accept_state = state.clone();
    std::thread::spawn(move || {
      for stream in listener.incoming().flatten() {
        let state = accept_state.clone();
        std::thread::spawn(move || {
          let _ = handle(stream, &state);
        });
      }
    });
    Self { base, state }
  }

  /// What session-nonce returns, without the HTTP round trip.
  pub fn issue_nonce(&self, address: &str) -> String {
    let mut s = self.state.lock().unwrap();
    s.counter += 1;
    let sig = format!("server-sig-{}", s.counter);
    s.nonces.insert(sig.clone(), address.to_lowercase());
    sig
  }

  /// The next /api/ request gets `canned` instead of the normal answer.
  pub fn push_next(&self, canned: Canned) {
    self.state.lock().unwrap().next.push_back(canned);
  }

  pub fn requests(&self) -> Vec<Recorded> {
    self.state.lock().unwrap().requests.clone()
  }

  pub fn last_request(&self) -> Recorded {
    self.requests().pop().expect("a request")
  }

  pub fn issued_refresh_tokens(&self) -> Vec<String> {
    self.state.lock().unwrap().issued_refresh_tokens.clone()
  }

  /// Current refresh token of a session, if any.
  pub fn session_token(&self, client_type: &str, address: &str) -> Option<String> {
    self
      .state
      .lock()
      .unwrap()
      .sessions
      .get(&format!("{client_type}:{}", address.to_lowercase()))
      .cloned()
  }
}

fn handle(stream: TcpStream, state: &Arc<Mutex<State>>) -> std::io::Result<()> {
  let mut reader = BufReader::new(stream.try_clone()?);
  let mut line = String::new();
  reader.read_line(&mut line)?;
  let mut parts = line.split_whitespace();
  let method = parts.next().unwrap_or_default().to_owned();
  let target = parts.next().unwrap_or_default().to_owned();
  let mut headers = HashMap::new();
  loop {
    let mut h = String::new();
    reader.read_line(&mut h)?;
    let h = h.trim_end();
    if h.is_empty() {
      break;
    }
    if let Some((k, v)) = h.split_once(':') {
      headers.insert(k.trim().to_lowercase(), v.trim().to_owned());
    }
  }
  let len: usize = headers
    .get("content-length")
    .and_then(|v| v.parse().ok())
    .unwrap_or(0);
  let mut body = vec![0; len];
  reader.read_exact(&mut body)?;
  let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
  let (path, query) = target.split_once('?').unwrap_or((&target, ""));
  let canned = route(state, &method, path, query, &headers, body);
  respond(stream, canned)
}

fn respond(mut stream: TcpStream, canned: Canned) -> std::io::Result<()> {
  let reason = match canned.status {
    200 => "OK",
    201 => "Created",
    204 => "No Content",
    400 => "Bad Request",
    401 => "Unauthorized",
    404 => "Not Found",
    429 => "Too Many Requests",
    _ => "Status",
  };
  let text = match (&canned.body, canned.status) {
    (_, 204) | (Value::Null, _) => String::new(),
    (Value::String(s), _) => s.clone(),
    (v, _) => v.to_string(),
  };
  let mut head = format!(
    "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: *\r\n",
    canned.status,
    text.len()
  );
  if !text.is_empty() {
    head.push_str("Content-Type: application/json\r\n");
  }
  for (k, v) in &canned.headers {
    head.push_str(&format!("{k}: {v}\r\n"));
  }
  head.push_str("\r\n");
  stream.write_all(head.as_bytes())?;
  stream.write_all(text.as_bytes())?;
  stream.flush()
}

fn ok(status: u16, body: Value) -> Canned {
  Canned {
    status,
    body,
    headers: Vec::new(),
  }
}

fn err(status: u16, message: &str) -> Canned {
  ok(status, json!({ "error": message }))
}

fn s<'a>(body: &'a Value, key: &str) -> &'a str {
  body.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn query_param(query: &str, key: &str) -> String {
  query
    .split('&')
    .filter_map(|kv| kv.split_once('='))
    .find(|(k, _)| *k == key)
    .map(|(_, v)| v.to_owned())
    .unwrap_or_default()
}

fn new_session(st: &mut State, address: &str, role: Option<String>, client_type: &str) -> Value {
  st.counter += 1;
  let n = st.counter;
  let refresh = format!("{n:04}{}", "f".repeat(124));
  let access = format!("access-{n}");
  st.sessions
    .insert(format!("{client_type}:{address}"), refresh.clone());
  st.access
    .insert(access.clone(), (address.to_owned(), role.clone()));
  st.issued_refresh_tokens.push(refresh.clone());
  json!({
    "address": address,
    "role": role,
    "access_token": access,
    "access_token_expires_at": "2026-11-14T00:00:00.000Z",
    "client_type": client_type,
    "native_refresh_token": refresh,
    "refresh_token_expires_at": "2027-02-12T00:00:00.000Z",
  })
}

fn bearer(st: &State, headers: &HashMap<String, String>) -> Option<(String, Option<String>)> {
  let token = headers.get("authorization")?.strip_prefix("Bearer ")?;
  st.access.get(token).cloned()
}

fn route(
  state: &Arc<Mutex<State>>,
  method: &str,
  path: &str,
  query: &str,
  headers: &HashMap<String, String>,
  body: Value,
) -> Canned {
  let mut st = state.lock().unwrap();
  match (method, path) {
    ("OPTIONS", _) => return ok(204, Value::Null),
    ("GET", "/__mock/state") => {
      return ok(
        200,
        json!({ "issued_refresh_tokens": st.issued_refresh_tokens, "sessions": st.sessions }),
      )
    }
    ("GET", "/__mock/requests") => {
      let list: Vec<Value> = st
        .requests
        .iter()
        .map(
          |r| json!({ "method": r.method, "path": r.path, "headers": r.headers, "body": r.body }),
        )
        .collect();
      return ok(200, json!(list));
    }
    ("POST", "/__mock/next") => {
      let headers = body
        .get("headers")
        .and_then(Value::as_object)
        .map(|h| {
          h.iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
            .collect()
        })
        .unwrap_or_default();
      st.next.push_back(Canned {
        status: body.get("status").and_then(Value::as_u64).unwrap_or(200) as u16,
        body: body.get("body").cloned().unwrap_or(Value::Null),
        headers,
      });
      return ok(204, Value::Null);
    }
    _ => {}
  }
  st.requests.push(Recorded {
    method: method.to_owned(),
    path: path.to_owned(),
    headers: headers.clone(),
    body: body.clone(),
  });
  if let Some(canned) = st.next.pop_front() {
    return canned;
  }
  match (method, path) {
    ("GET", "/api/auth/session-nonce") => {
      let address = query_param(query, "signer_address").to_lowercase();
      st.counter += 1;
      let sig = format!("server-sig-{}", st.counter);
      st.nonces.insert(sig.clone(), address.clone());
      ok(
        200,
        json!({
          "signable_message": format!("Sign this message to authenticate with 6529.\nWallet: {address}"),
          "server_signature": sig,
        }),
      )
    }
    ("POST", "/api/auth/session-login") => {
      let address = s(&body, "client_address").to_lowercase();
      let client_type = s(&body, "client_type").to_owned();
      let nonce_ok = st.nonces.remove(s(&body, "server_signature")) == Some(address.clone());
      if !nonce_ok || s(&body, "client_signature").is_empty() {
        return err(401, "Invalid signature");
      }
      if client_type != "desktop" && client_type != "native" {
        return err(400, "Invalid client type");
      }
      let role = body.get("role").and_then(Value::as_str).map(str::to_owned);
      ok(201, new_session(&mut st, &address, role, &client_type))
    }
    ("POST", "/api/auth/session-refresh") => {
      let address = s(&body, "client_address").to_lowercase();
      let client_type = s(&body, "client_type").to_owned();
      let key = format!("{client_type}:{address}");
      if st.sessions.get(&key).map(String::as_str) != Some(s(&body, "native_refresh_token")) {
        return err(401, "Invalid session");
      }
      ok(201, new_session(&mut st, &address, None, &client_type))
    }
    ("POST", "/api/auth/session-logout") => {
      let key = format!(
        "{}:{}",
        s(&body, "client_type"),
        s(&body, "client_address").to_lowercase()
      );
      if st.sessions.get(&key).map(String::as_str) != Some(s(&body, "native_refresh_token")) {
        return err(401, "Invalid session");
      }
      st.sessions.remove(&key);
      ok(204, Value::Null)
    }
    ("POST", "/api/auth/connection-share") => {
      let Some((address, role)) = bearer(&st, headers) else {
        return err(401, "Unauthorized");
      };
      if body.get("native_refresh_token").is_some() {
        let key = format!(
          "{}:{}",
          s(&body, "client_type"),
          s(&body, "client_address").to_lowercase()
        );
        if st.sessions.get(&key).map(String::as_str) != Some(s(&body, "native_refresh_token")) {
          return err(401, "Invalid source session");
        }
      }
      st.counter += 1;
      let code = format!("SHARE{}", st.counter);
      let target = s(&body, "target_client_type").to_owned();
      let setup = body
        .get("encrypted_device_setup")
        .and_then(Value::as_str)
        .map(str::to_owned);
      st.shares.insert(
        code.clone(),
        (address.clone(), role.clone(), target.clone(), setup),
      );
      ok(
        201,
        json!({
          "connection_share_code": code,
          "expires_at": "2026-11-13T23:59:00.000Z",
          "address": address,
          "role": role,
          "target_client_type": target,
          "deep_link_path": format!("/accept-connection-sharing?connection_share_code={code}&address={address}"),
        }),
      )
    }
    ("POST", "/api/auth/connection-share/legacy-desktop") => {
      let Some((address, role)) = bearer(&st, headers) else {
        return err(401, "Unauthorized");
      };
      let legacy = "1e".repeat(64);
      ok(
        201,
        json!({
          "refresh_token": legacy,
          "address": address,
          "role": role,
          "deep_link_path": format!("/accept-connection-sharing?token={legacy}&address={address}"),
        }),
      )
    }
    ("POST", "/api/auth/connection-share/redeem") => {
      let Some((address, role, target, setup)) =
        st.shares.remove(s(&body, "connection_share_code"))
      else {
        return err(401, "Invalid connection share code");
      };
      if target != s(&body, "target_client_type") {
        return err(401, "Invalid connection share code");
      }
      let mut session = new_session(&mut st, &address, role, &target);
      session["encrypted_device_setup"] = json!(setup);
      ok(201, session)
    }
    _ => err(404, "Not found"),
  }
}
