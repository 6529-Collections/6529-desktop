// OWNER: wallet-forwarding
//
// Checks the transaction hash a browser page returns for an
// `eth_sendTransaction` request, on chain, before the app is told the
// transaction was sent. A forged or replayed return link (the id can be
// read from the browser's history or command line) can then no longer make
// the app believe a transaction happened, and a wallet that changed the
// recipient, data or value is reported as a mismatch, never as success.
//
// - Endpoints: a fixed per-chain list compiled into the host (`ENDPOINTS`),
//   tried in order. No page input reaches the choice. Each endpoint must
//   first answer `eth_chainId` with its chain from this machine; the one
//   that did is used again until it fails. The list was checked from the
//   build machine (docs/wallet-forwarding.md, "Transaction check").
// - At request start: `eth_blockNumber` (remembered). After the return
//   link: `eth_getTransactionByHash` every `POLL_INTERVAL` for up to
//   `VERIFY_WINDOW` (separate from the request lifetime), 10 s per call.
// - Pass only if the transaction is found and its hash, `from`, `to`,
//   `input`, `value` and `chainId` equal the request, its type is legacy,
//   EIP-2930 or EIP-1559 (blob and set-code transactions are refused), and
//   it is pending or mined no earlier than the block read at request start
//   (refuses an older identical transaction). Without that block nothing
//   counts as success (an identical earlier transaction could still be
//   pending): the answer is "unavailable".
//
// What it cannot do: stop a different transaction (it is already sent),
// distrust the RPC, or notice a pending transaction being dropped or
// replaced later. The site must check receipts and handle block changes. A
// smart-contract wallet that returns a Safe hash instead of a transaction
// hash ends as "not visible".

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::abi::U256;
use super::crypto::{self, Address};

/// Per chain, the JSON-RPC endpoints the host may use, in order. Mainnet:
/// 6529's own node first, a public node second. Sepolia: public nodes
/// (6529's node serves mainnet only).
pub const ENDPOINTS: &[(u64, &[&str])] = &[
  (
    1,
    &[
      "https://rpc1.6529.io",
      "https://ethereum-rpc.publicnode.com",
    ],
  ),
  (
    11_155_111,
    &[
      "https://ethereum-sepolia-rpc.publicnode.com",
      "https://sepolia.gateway.tenderly.co",
    ],
  ),
];
/// One JSON-RPC call, connect to last byte.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the host asks for the transaction after the return link.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How long the host looks for the transaction after the return link.
pub const VERIFY_WINDOW: Duration = Duration::from_secs(60);
/// Largest JSON-RPC response read (a transaction with 10 KiB of input is
/// far below this).
const MAX_RESPONSE_BYTES: u64 = 256 * 1024;

/// A failed JSON-RPC call. Carries no URL, body or request data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcError {
  /// Could not connect, timed out, TLS, non-200 status, unreadable body.
  Transport,
  /// Not a JSON-RPC 2.0 answer to the call, or an `error` answer.
  Response,
  /// The endpoint serves another chain.
  WrongChain,
}

/// Sends one JSON-RPC call to one URL.
pub trait Transport: Send + Sync {
  fn call(
    &self,
    url: &str,
    method: &str,
    params: Value,
    timeout: Duration,
  ) -> Result<Value, RpcError>;
}

/// JSON-RPC over HTTPS with ureq (rustls, webpki roots; the same stack as
/// the native sign-in API). No redirects: a redirect is a failure.
pub struct HttpTransport {
  agent: ureq::Agent,
}

impl Default for HttpTransport {
  fn default() -> Self {
    Self::new()
  }
}

impl HttpTransport {
  pub fn new() -> Self {
    let agent: ureq::Agent = ureq::Agent::config_builder()
      .timeout_global(Some(CALL_TIMEOUT))
      .http_status_as_error(false)
      .max_redirects(0)
      .user_agent(concat!("6529-desktop/", env!("CARGO_PKG_VERSION")))
      .build()
      .into();
    Self { agent }
  }
}

impl Transport for HttpTransport {
  fn call(
    &self,
    url: &str,
    method: &str,
    params: Value,
    timeout: Duration,
  ) -> Result<Value, RpcError> {
    use std::io::Read;
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let mut response = self
      .agent
      .post(url)
      .config()
      .timeout_global(Some(timeout.min(CALL_TIMEOUT)))
      .build()
      .header("Content-Type", "application/json")
      .send(body.to_string().as_str())
      .map_err(|_| RpcError::Transport)?;
    if response.status().as_u16() != 200 {
      return Err(RpcError::Transport);
    }
    let mut text = String::new();
    response
      .body_mut()
      .as_reader()
      .take(MAX_RESPONSE_BYTES)
      .read_to_string(&mut text)
      .map_err(|_| RpcError::Transport)?;
    let parsed: Value = serde_json::from_str(&text).map_err(|_| RpcError::Response)?;
    if parsed.get("jsonrpc") != Some(&json!("2.0"))
      || parsed.get("id") != Some(&json!(1))
      || parsed.get("error").is_some()
    {
      return Err(RpcError::Response);
    }
    parsed.get("result").cloned().ok_or(RpcError::Response)
  }
}

/// The per-chain endpoint lists with the choice remembered.
pub struct RpcClient {
  endpoints: Vec<(u64, Vec<String>)>,
  transport: Arc<dyn Transport>,
  /// Per chain: the index of the endpoint that last answered with the
  /// right chain id.
  chosen: Mutex<Vec<(u64, usize)>>,
}

/// The host part of a URL, for log lines (no path or query).
fn host_of(url: &str) -> &str {
  let rest = url.split_once("://").map_or(url, |(_, r)| r);
  let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
  // Never user info.
  authority.rsplit('@').next().unwrap_or(authority)
}

impl RpcClient {
  /// The compiled-in endpoints over HTTPS.
  pub fn compiled_in() -> Self {
    Self::with_endpoints(
      ENDPOINTS
        .iter()
        .map(|(chain, urls)| (*chain, urls.iter().map(|u| (*u).to_owned()).collect()))
        .collect(),
      Arc::new(HttpTransport::new()),
    )
  }

  /// Other endpoints or transport: tests (a local fake server) only.
  pub fn with_endpoints(endpoints: Vec<(u64, Vec<String>)>, transport: Arc<dyn Transport>) -> Self {
    Self {
      endpoints,
      transport,
      chosen: Mutex::new(Vec::new()),
    }
  }

  fn chosen(&self, chain_id: u64) -> Option<usize> {
    let chosen = self.chosen.lock().unwrap_or_else(|e| e.into_inner());
    chosen.iter().find(|(c, _)| *c == chain_id).map(|(_, i)| *i)
  }

  fn set_chosen(&self, chain_id: u64, index: Option<usize>) {
    let mut chosen = self.chosen.lock().unwrap_or_else(|e| e.into_inner());
    chosen.retain(|(c, _)| *c != chain_id);
    if let Some(i) = index {
      chosen.push((chain_id, i));
    }
  }

  /// `method(params)` on the first endpoint for `chain_id` that serves that
  /// chain and answers. An endpoint not yet chosen must first answer
  /// `eth_chainId` with `chain_id`.
  pub fn call(
    &self,
    chain_id: u64,
    method: &str,
    params: Value,
    log: &dyn Fn(&str),
  ) -> Result<Value, RpcError> {
    self.call_until(chain_id, method, params, log, None)
  }

  fn call_until(
    &self,
    chain_id: u64,
    method: &str,
    params: Value,
    log: &dyn Fn(&str),
    deadline: Option<Instant>,
  ) -> Result<Value, RpcError> {
    // The request-start lookup gives each endpoint a fresh timeout. Only
    // transaction verification shares one deadline across calls and retries.
    let remaining = || {
      let Some(deadline) = deadline else {
        return Ok(CALL_TIMEOUT);
      };
      deadline
        .checked_duration_since(Instant::now())
        .ok_or(RpcError::Transport)
    };
    let Some((_, urls)) = self.endpoints.iter().find(|(c, _)| *c == chain_id) else {
      return Err(RpcError::WrongChain);
    };
    let chosen = self.chosen(chain_id);
    let order = chosen
      .into_iter()
      .chain((0..urls.len()).filter(|i| Some(*i) != chosen));
    let mut last = RpcError::Transport;
    for i in order {
      let url = &urls[i];
      if Some(i) != chosen {
        let answered = self
          .transport
          .call(url, "eth_chainId", json!([]), remaining()?);
        let serves = answered
          .as_ref()
          .ok()
          .and_then(Value::as_str)
          .and_then(|q| U256::from_quantity(q, false))
          == Some(U256::from_u64(chain_id));
        if !serves {
          log(&format!(
            "wallet forwarding: rpc {} did not answer eth_chainId {chain_id}",
            host_of(url)
          ));
          last = if answered.is_ok() {
            RpcError::WrongChain
          } else {
            RpcError::Transport
          };
          continue;
        }
        self.set_chosen(chain_id, Some(i));
        log(&format!(
          "wallet forwarding: rpc {} serves chain {chain_id}",
          host_of(url)
        ));
      }
      match self
        .transport
        .call(url, method, params.clone(), remaining()?)
      {
        Ok(value) => return Ok(value),
        Err(e) => {
          self.set_chosen(chain_id, None);
          last = e;
        }
      }
    }
    Err(last)
  }
}

/// What the host checks a returned hash against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxCheck {
  pub chain_id: u64,
  pub from: Address,
  pub to: Address,
  pub data: Vec<u8>,
  pub value: U256,
  /// `eth_blockNumber` when the request started; `None` if no endpoint
  /// answered then.
  pub start_block: Option<u64>,
}

/// The outcome of a hash check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
  /// The node saw the requested transaction. It may still be pending.
  Matched,
  /// Found, but not the requested transaction (or an older one).
  Mismatch,
  /// Every answer said "unknown" until the window closed.
  NotVisible,
  /// No endpoint answered, or the result could not be judged (mined, but
  /// the start block is unknown).
  RpcUnavailable,
}

/// The check, behind a trait so the forwarder can be tested without RPC.
pub trait TxVerifier: Send + Sync {
  /// The chain's current block number, if an endpoint answers.
  fn block_number(&self, chain_id: u64, log: &dyn Fn(&str)) -> Option<u64>;
  /// Looks for `hash` and compares it with `check`. Blocks for up to the
  /// verification window.
  fn verify(&self, check: &TxCheck, hash: &[u8; 32], log: &dyn Fn(&str)) -> Verdict;
}

/// The real check over `RpcClient`.
pub struct RpcVerifier {
  client: RpcClient,
  poll: Duration,
  window: Duration,
}

impl RpcVerifier {
  pub fn new(client: RpcClient) -> Self {
    Self::with_timing(client, POLL_INTERVAL, VERIFY_WINDOW)
  }

  pub fn with_timing(client: RpcClient, poll: Duration, window: Duration) -> Self {
    Self {
      client,
      poll,
      window,
    }
  }
}

fn quantity(value: Option<&Value>) -> Option<U256> {
  value
    .and_then(Value::as_str)
    .and_then(|q| U256::from_quantity(q, false))
}

/// Compares an `eth_getTransactionByHash` result with the request.
pub fn compare(tx: &Value, check: &TxCheck, hash: &[u8; 32]) -> Verdict {
  let Some(tx) = tx.as_object() else {
    return Verdict::Mismatch;
  };
  let address = |key: &str| {
    tx.get(key)
      .and_then(Value::as_str)
      .and_then(crypto::parse_address)
  };
  let same_hash = tx
    .get("hash")
    .and_then(Value::as_str)
    .and_then(crypto::parse_hex_bytes)
    .is_some_and(|h| h == hash);
  let same_input = tx
    .get("input")
    .and_then(Value::as_str)
    .and_then(crypto::parse_hex_bytes)
    .is_some_and(|d| d == check.data);
  let known_type = quantity(tx.get("type")).is_some_and(|t| t <= U256::from_u64(2));
  let equal = same_hash
    && address("from") == Some(check.from)
    && address("to") == Some(check.to)
    && same_input
    && quantity(tx.get("value")) == Some(check.value)
    && quantity(tx.get("chainId")) == Some(U256::from_u64(check.chain_id))
    && known_type;
  if !equal {
    return Verdict::Mismatch;
  }
  match tx.get("blockNumber") {
    // Pending. Without the start block an identical earlier transaction
    // that is still pending cannot be told apart: not success.
    None | Some(Value::Null) if check.start_block.is_none() => Verdict::RpcUnavailable,
    None | Some(Value::Null) => Verdict::Matched,
    Some(block) => match (
      quantity(Some(block)).and_then(U256::to_u64),
      check.start_block,
    ) {
      (Some(mined), Some(start)) if mined >= start => Verdict::Matched,
      (Some(_), Some(_)) | (None, _) => Verdict::Mismatch,
      (Some(_), None) => Verdict::RpcUnavailable,
    },
  }
}

impl TxVerifier for RpcVerifier {
  fn block_number(&self, chain_id: u64, log: &dyn Fn(&str)) -> Option<u64> {
    self
      .client
      .call(chain_id, "eth_blockNumber", json!([]), log)
      .ok()
      .and_then(|v| quantity(Some(&v)))
      .and_then(U256::to_u64)
  }

  fn verify(&self, check: &TxCheck, hash: &[u8; 32], log: &dyn Fn(&str)) -> Verdict {
    let deadline = Instant::now() + self.window;
    let hash_text = format!("0x{}", crypto::hex(hash));
    let mut answered = false;
    loop {
      match self.client.call_until(
        check.chain_id,
        "eth_getTransactionByHash",
        json!([hash_text]),
        log,
        Some(deadline),
      ) {
        Ok(Value::Null) => answered = true,
        Ok(_) if Instant::now() >= deadline => return Verdict::RpcUnavailable,
        Ok(tx) => return compare(&tx, check, hash),
        Err(_) => {}
      }
      if Instant::now() + self.poll > deadline {
        break;
      }
      std::thread::sleep(self.poll);
    }
    if answered {
      Verdict::NotVisible
    } else {
      Verdict::RpcUnavailable
    }
  }
}

/// No RPC at all: every check is `RpcUnavailable`. The forwarder's default
/// in unit tests, so no test reaches the network by accident.
pub struct NoRpc;

impl TxVerifier for NoRpc {
  fn block_number(&self, _: u64, _: &dyn Fn(&str)) -> Option<u64> {
    None
  }
  fn verify(&self, _: &TxCheck, _: &[u8; 32], _: &dyn Fn(&str)) -> Verdict {
    Verdict::RpcUnavailable
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::io::{BufRead, BufReader, Read, Write};
  use std::net::TcpListener;
  use std::sync::atomic::{AtomicUsize, Ordering};

  type Handler = dyn Fn(&str, &Value) -> (u16, String) + Send + Sync;

  /// A local JSON-RPC server on 127.0.0.1 (no network): answers each POST
  /// with `handler(method, params)`, one connection per request.
  struct FakeServer {
    url: String,
    calls: Arc<Mutex<Vec<String>>>,
  }

  fn serve(handler: Arc<Handler>) -> FakeServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    std::thread::spawn(move || {
      for stream in listener.incoming() {
        let Ok(mut stream) = stream else { break };
        let handler = handler.clone();
        let seen = seen.clone();
        std::thread::spawn(move || {
          let mut reader = BufReader::new(stream.try_clone().unwrap());
          let mut length = 0usize;
          loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
              return;
            }
            let line = line.trim_end();
            if line.is_empty() {
              break;
            }
            if let Some((name, value)) = line.split_once(':') {
              if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
              }
            }
          }
          let mut body = vec![0u8; length];
          if reader.read_exact(&mut body).is_err() {
            return;
          }
          let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
          let method = request["method"].as_str().unwrap_or("").to_owned();
          seen.lock().unwrap().push(method.clone());
          let (status, text) = handler(&method, &request["params"]);
          let _ = write!(
            stream,
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
            text.len()
          );
        });
      }
    });
    FakeServer { url, calls }
  }

  fn ok(result: Value) -> (u16, String) {
    (
      200,
      json!({"jsonrpc": "2.0", "id": 1, "result": result}).to_string(),
    )
  }

  fn quiet(_: &str) {}

  #[test]
  fn start_block_fallback_has_its_own_timeout() {
    struct Fallback;
    impl Transport for Fallback {
      fn call(
        &self,
        url: &str,
        method: &str,
        _: Value,
        timeout: Duration,
      ) -> Result<Value, RpcError> {
        assert_eq!(timeout, CALL_TIMEOUT);
        match (url, method) {
          ("first", _) => Err(RpcError::Transport),
          ("second", "eth_chainId") => Ok(json!("0x1")),
          ("second", "eth_blockNumber") => Ok(json!("0x100")),
          _ => panic!("unexpected endpoint or method"),
        }
      }
    }
    let client = RpcClient::with_endpoints(
      vec![(1, vec!["first".into(), "second".into()])],
      Arc::new(Fallback),
    );
    assert_eq!(
      client
        .call(1, "eth_blockNumber", json!([]), &quiet)
        .unwrap(),
      json!("0x100")
    );
  }

  const FROM: &str = "0x70997970c51812dc3a010c7d01b50e0d17dc79c8";
  const TO: &str = "0x26bbea7803dcac346d5f5f135b57cf2c752a02be";
  const HASH: [u8; 32] = [0x5a; 32];

  fn check() -> TxCheck {
    TxCheck {
      chain_id: 11_155_111,
      from: crypto::parse_address(FROM).unwrap(),
      to: crypto::parse_address(TO).unwrap(),
      data: vec![0xfa, 0x2b, 0x06, 0x8f, 0x01],
      value: U256::from_u64(0x2386f26fc10000),
      start_block: Some(100),
    }
  }

  /// A transaction as nodes return it, for `check()`.
  fn tx() -> Value {
    json!({
      "blockHash": null,
      "blockNumber": null,
      "from": FROM,
      "gas": "0x5208",
      "maxFeePerGas": "0x10",
      "maxPriorityFeePerGas": "0x1",
      "hash": format!("0x{}", crypto::hex(&HASH)),
      "input": "0xfa2b068f01",
      "nonce": "0x7",
      "to": TO,
      "value": "0x2386f26fc10000",
      "type": "0x2",
      "chainId": "0xaa36a7",
      "v": "0x1", "r": "0x1", "s": "0x1"
    })
  }

  fn client_for(urls: Vec<String>) -> RpcClient {
    RpcClient::with_endpoints(vec![(11_155_111, urls)], Arc::new(HttpTransport::new()))
  }

  fn fast(client: RpcClient) -> RpcVerifier {
    RpcVerifier::with_timing(
      client,
      Duration::from_millis(20),
      Duration::from_millis(200),
    )
  }

  #[test]
  fn the_compiled_in_endpoints_are_https_and_fixed() {
    let chains: Vec<u64> = ENDPOINTS.iter().map(|(c, _)| *c).collect();
    assert_eq!(chains, super::super::contract::ALLOWED_CHAIN_IDS.to_vec());
    for (_, urls) in ENDPOINTS {
      assert!(urls.len() >= 2, "a fallback for every chain");
      for url in *urls {
        assert!(url.starts_with("https://"), "{url}");
        assert!(
          !url.contains('?') && !url.contains('@'),
          "{url}: no keys or ids"
        );
      }
    }
    assert_eq!(ENDPOINTS[0].1[0], "https://rpc1.6529.io");
    // The verifier takes no endpoint from a request: its only inputs are
    // the chain id and the transaction (checked by the type: TxCheck has
    // no URL field), and compiled_in() reads only ENDPOINTS.
    let source = include_str!("rpc.rs");
    let compiled_in = &source[source.find("pub fn compiled_in()").unwrap()..];
    let body = &compiled_in[..compiled_in.find("\n  }\n").unwrap()];
    assert!(body.contains("ENDPOINTS") && !body.contains("env"));
  }

  #[test]
  fn verifies_a_pending_transaction_found_after_a_few_polls() {
    let polls = Arc::new(AtomicUsize::new(0));
    let p = polls.clone();
    let server = serve(Arc::new(move |method: &str, params: &Value| match method {
      "eth_chainId" => ok(json!("0xaa36a7")),
      "eth_getTransactionByHash" => {
        assert_eq!(params, &json!([format!("0x{}", crypto::hex(&HASH))]));
        if p.fetch_add(1, Ordering::SeqCst) < 2 {
          ok(Value::Null)
        } else {
          ok(tx())
        }
      }
      _ => (500, String::new()),
    }));
    // This checks the exact sequence of RPC calls. Give the local server
    // time to handle four connections on a busy runner. The deadline test
    // below still uses its own 60 ms window.
    let verifier = RpcVerifier::with_timing(
      client_for(vec![server.url.clone()]),
      Duration::from_millis(20),
      Duration::from_secs(3),
    );
    assert_eq!(verifier.verify(&check(), &HASH, &quiet), Verdict::Matched);
    assert_eq!(polls.load(Ordering::SeqCst), 3);
    // eth_chainId once, then only the lookups.
    let calls = server.calls.lock().unwrap().clone();
    assert_eq!(calls.iter().filter(|m| *m == "eth_chainId").count(), 1);
  }

  #[test]
  fn a_later_lookup_does_not_reuse_a_previous_match() {
    let visible = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let show = visible.clone();
    let server = serve(Arc::new(move |method: &str, _: &Value| match method {
      "eth_chainId" => ok(json!("0xaa36a7")),
      "eth_getTransactionByHash" if show.load(Ordering::SeqCst) => {
        let mut mined = tx();
        mined["blockNumber"] = json!("0x64");
        ok(mined)
      }
      "eth_getTransactionByHash" => ok(Value::Null),
      _ => (500, String::new()),
    }));
    let verifier = RpcVerifier::with_timing(
      client_for(vec![server.url.clone()]),
      Duration::from_millis(20),
      Duration::from_secs(1),
    );
    assert_eq!(verifier.verify(&check(), &HASH, &quiet), Verdict::Matched);
    visible.store(false, Ordering::SeqCst);
    assert_eq!(
      verifier.verify(&check(), &HASH, &quiet),
      Verdict::NotVisible
    );
  }

  #[test]
  fn every_field_must_equal_the_request() {
    let c = check();
    assert_eq!(compare(&tx(), &c, &HASH), Verdict::Matched);
    let mined = |n: &str| {
      let mut t = tx();
      t["blockNumber"] = json!(n);
      compare(&t, &c, &HASH)
    };
    assert_eq!(mined("0x64"), Verdict::Matched);
    assert_eq!(mined("0x65"), Verdict::Matched);
    assert_eq!(mined("0x63"), Verdict::Mismatch, "older than the request");
    let unknown_start = TxCheck {
      start_block: None,
      ..check()
    };
    let mut t = tx();
    t["blockNumber"] = json!("0x64");
    assert_eq!(compare(&t, &unknown_start, &HASH), Verdict::RpcUnavailable);
    assert_eq!(
      compare(&tx(), &unknown_start, &HASH),
      Verdict::RpcUnavailable
    );
    // Upper-case hex from a node is the same value.
    let mut t = tx();
    t["from"] = json!(FROM.to_uppercase().replacen("0X", "0x", 1));
    t["input"] = json!("0xFA2B068F01");
    assert_eq!(compare(&t, &c, &HASH), Verdict::Matched);
    for (key, value) in [
      ("hash", json!(format!("0x{}", "5b".repeat(32)))),
      ("from", json!("0x1111111111111111111111111111111111111111")),
      ("to", json!("0x1111111111111111111111111111111111111111")),
      ("to", Value::Null),
      ("input", json!("0xfa2b068f02")),
      ("input", json!("0xfa2b068f0100")),
      ("value", json!("0x2386f26fc10001")),
      ("value", Value::Null),
      ("chainId", json!("0x1")),
      ("chainId", Value::Null),
      ("type", json!("0x3")),
      ("type", json!("0x4")),
      ("type", Value::Null),
      ("blockNumber", json!("latest")),
    ] {
      let mut t = tx();
      t[key] = value.clone();
      assert_eq!(compare(&t, &c, &HASH), Verdict::Mismatch, "{key}: {value}");
    }
    for key in ["chainId", "type", "input", "hash"] {
      let mut t = tx();
      t.as_object_mut().unwrap().remove(key);
      assert_eq!(compare(&t, &c, &HASH), Verdict::Mismatch, "no {key}");
    }
    assert_eq!(compare(&json!("0x"), &c, &HASH), Verdict::Mismatch);
    for legacy in ["0x0", "0x1"] {
      let mut t = tx();
      t["type"] = json!(legacy);
      assert_eq!(compare(&t, &c, &HASH), Verdict::Matched, "{legacy}");
    }
  }

  #[test]
  fn a_mismatch_found_on_chain_is_reported_at_once() {
    let server = serve(Arc::new(|method: &str, _: &Value| match method {
      "eth_chainId" => ok(json!("0xaa36a7")),
      _ => {
        let mut t = tx();
        t["to"] = json!("0x2222222222222222222222222222222222222222");
        ok(t)
      }
    }));
    let verifier = fast(client_for(vec![server.url.clone()]));
    assert_eq!(verifier.verify(&check(), &HASH, &quiet), Verdict::Mismatch);
  }

  #[test]
  fn a_slow_transaction_lookup_cannot_report_success() {
    let server = serve(Arc::new(|method: &str, _: &Value| match method {
      "eth_chainId" => ok(json!("0xaa36a7")),
      _ => {
        std::thread::sleep(Duration::from_millis(200));
        ok(tx())
      }
    }));
    let verifier = RpcVerifier::with_timing(
      client_for(vec![server.url.clone()]),
      Duration::from_millis(2),
      Duration::from_millis(60),
    );
    assert_eq!(
      verifier.verify(&check(), &HASH, &quiet),
      Verdict::RpcUnavailable
    );
  }

  #[test]
  fn not_visible_versus_unavailable() {
    let server = serve(Arc::new(|method: &str, _: &Value| match method {
      "eth_chainId" => ok(json!("0xaa36a7")),
      _ => ok(Value::Null),
    }));
    let started = Instant::now();
    let verifier = fast(client_for(vec![server.url.clone()]));
    assert_eq!(
      verifier.verify(&check(), &HASH, &quiet),
      Verdict::NotVisible
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    // Nothing listening: every call fails.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let verifier = fast(client_for(vec![dead]));
    assert_eq!(
      verifier.verify(&check(), &HASH, &quiet),
      Verdict::RpcUnavailable
    );
    assert_eq!(verifier.block_number(11_155_111, &quiet), None);
    // A chain with no endpoints.
    let verifier = fast(client_for(vec![]));
    assert_eq!(verifier.block_number(1, &quiet), None);
  }

  #[test]
  fn an_endpoint_on_the_wrong_chain_or_failing_is_skipped() {
    let wrong = serve(Arc::new(|method: &str, _: &Value| match method {
      "eth_chainId" => ok(json!("0x1")),
      _ => ok(json!("0x999")),
    }));
    let broken = serve(Arc::new(|_: &str, _: &Value| (502, "bad gateway".into())));
    let not_rpc = serve(Arc::new(|_: &str, _: &Value| (200, "<html>".into())));
    let error = serve(Arc::new(|_: &str, _: &Value| {
      (
        200,
        json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -1, "message": "no"}}).to_string(),
      )
    }));
    let good = serve(Arc::new(|method: &str, _: &Value| match method {
      "eth_chainId" => ok(json!("0xaa36a7")),
      "eth_blockNumber" => ok(json!("0x64")),
      _ => (500, String::new()),
    }));
    let lines = Mutex::new(Vec::new());
    let log = |l: &str| lines.lock().unwrap().push(l.to_owned());
    let verifier = fast(client_for(vec![
      wrong.url.clone(),
      broken.url.clone(),
      not_rpc.url.clone(),
      error.url.clone(),
      good.url.clone(),
    ]));
    assert_eq!(verifier.block_number(11_155_111, &log), Some(100));
    // The wrong-chain node was never asked for the block number.
    assert_eq!(*wrong.calls.lock().unwrap(), vec!["eth_chainId".to_owned()]);
    // The good one is remembered: the next call skips the others.
    assert_eq!(verifier.block_number(11_155_111, &log), Some(100));
    assert_eq!(wrong.calls.lock().unwrap().len(), 1);
    assert_eq!(
      *good.calls.lock().unwrap(),
      vec!["eth_chainId", "eth_blockNumber", "eth_blockNumber"]
    );
    let lines = lines.lock().unwrap().join("\n");
    assert!(lines.contains("serves chain 11155111"), "{lines}");
    assert!(lines.contains("did not answer eth_chainId"), "{lines}");
    // Log lines name hosts only.
    assert!(!lines.contains("http://"), "{lines}");
  }

  #[test]
  fn json_rpc_answers_must_match_the_call() {
    for body in [
      json!({"jsonrpc": "1.0", "id": 1, "result": "0x1"}),
      json!({"jsonrpc": "2.0", "id": 2, "result": "0x1"}),
      json!({"jsonrpc": "2.0", "id": 1}),
      json!([{"jsonrpc": "2.0", "id": 1, "result": "0x1"}]),
    ] {
      let text = body.to_string();
      let server = serve(Arc::new(move |_: &str, _: &Value| (200, text.clone())));
      let got = HttpTransport::new().call(&server.url, "eth_chainId", json!([]), CALL_TIMEOUT);
      assert_eq!(got, Err(RpcError::Response), "{body}");
    }
    // A redirect is a failure (never followed).
    let server = serve(Arc::new(|_: &str, _: &Value| (302, String::new())));
    assert_eq!(
      HttpTransport::new().call(&server.url, "eth_chainId", json!([]), CALL_TIMEOUT),
      Err(RpcError::Transport)
    );
  }

  #[test]
  fn host_names_for_logs() {
    assert_eq!(host_of("https://rpc1.6529.io"), "rpc1.6529.io");
    assert_eq!(host_of("https://1rpc.io/sepolia?key=x"), "1rpc.io");
    assert_eq!(host_of("http://127.0.0.1:4/x"), "127.0.0.1:4");
    assert_eq!(
      host_of("https://user:secret@node.example/#x"),
      "node.example"
    );
  }
}
