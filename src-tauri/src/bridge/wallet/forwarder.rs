// OWNER: wallet-forwarding
//
// The forwarding behaviour, free of Tauri types so it can be tested with a
// fake host: validation and binding, the one-time request id, the signed
// envelope, the pending request with its deadline, cancellation, and the
// return link's single use and signature check.
//
// Transactions (`eth_sendTransaction`, Wallet Complete step 2): the return
// link carries a transaction hash. The request stays pending while the host
// checks that hash on chain (rpc.rs; `status().verifying`), and the page
// gets `{ ok: true, value: <hash> }` only when the check passes. Once the
// wallet has answered with a hash the transaction may be broadcast, so
// cancel, a new page and a session change no longer end the request; a new
// page gets the result as the late-transaction event instead. A transaction
// request that ended without an answer (expired, cancelled) is remembered
// for `LATE_WINDOW`: a valid hash that still arrives for it is checked and
// reported as the late-transaction event, never as the old request's answer,
// so the app cannot say "expired" about a mint that was sent.
//
// Secrets: the request id and the signing key live only in `Inner`; neither
// is returned, logged, written or shown in a Debug impl. The browser URL
// (which carries the id inside the signed envelope) goes only to
// `Host::open_browser`.

use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chacha20poly1305::aead::rand_core::RngCore;
use serde_json::{json, Value};
use zeroize::Zeroizing;

use super::contract::{
  self, BridgeCode, BridgeResponse, Envelope, Method, ResultBody, ValidRequest,
};
use super::crypto::{self, Address, RequestSigner};
use super::market;
use super::network;
use super::rpc::{self, TxCheck, TxVerifier, Verdict};
use super::safe_tx;
use super::transactions::{self, Transaction};

/// Requests in flight at once (the design: one; a second gets `busy`).
pub const MAX_PENDING: usize = 1;
/// Finished request ids remembered (as hashes) to tell duplicate and late
/// return links from unknown ones.
const FINISHED_MEMORY: usize = 32;
/// `reopen()`: at most one browser open per this interval...
pub const REOPEN_INTERVAL: Duration = Duration::from_secs(5);
/// ...and at most this many reopens per request.
pub const MAX_REOPENS: u32 = 3;
/// After a cancel, no new request opens the browser for this long (a
/// request/cancel loop from the page cannot flood the user with tabs).
pub const CANCEL_COOLDOWN: Duration = Duration::from_secs(2);
/// How long a transaction request that ended without an answer is
/// remembered for a late hash.
pub const LATE_WINDOW: Duration = Duration::from_secs(15 * 60);
/// Transaction requests remembered for late hashes at once.
const LATE_MEMORY: usize = 8;
/// Dropped return links logged one by one; after that, one summary line
/// per `DROP_SUMMARY_INTERVAL`.
const DROP_LOG_LINES: u64 = 10;
const DROP_SUMMARY_INTERVAL: Duration = Duration::from_secs(60);

/// What the forwarder needs from the app. `Send + Sync`: the forwarder is
/// shared between command threads and the deep-link handler.
pub trait Host: Send + Sync {
  /// The signed-in active profile's address, only if the host holds a
  /// Desktop session (refresh token) for it.
  fn active_session(&self) -> Option<Address>;
  /// `http://localhost:<port>`, once the web server's port is known.
  fn origin(&self) -> Option<String>;
  /// The deep-link scheme of this build.
  fn scheme(&self) -> String;
  /// Linux checks the desktop handler before each actual browser launch.
  #[cfg(all(target_os = "linux", not(test)))]
  fn wallet_return_ready(&self) -> bool;
  #[cfg(any(not(target_os = "linux"), test))]
  fn wallet_return_ready(&self) -> bool {
    true
  }
  /// Opens `url` in the system browser.
  fn open_browser(&self, url: &str) -> Result<(), String>;
  /// One log line (never carries request data).
  fn log(&self, line: &str);
  /// The waiting state changed (for the app's waiting dialog).
  fn status_changed(&self, status: Value);
  /// A transaction hash arrived that no waiting request can receive (the
  /// request had ended, or a new page loaded while it was checked). The
  /// payload is the checked answer (`{ ok, value }` or `{ ok: false, code,
  /// reason, transactionHash }`) plus `chainId`.
  fn late_transaction(&self, event: Value);
  fn save_transaction(&self, address: Address, event: Value);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
  Malformed,
  Unknown,
  Duplicate,
  Late,
}

impl DropReason {
  fn label(self) -> &'static str {
    match self {
      Self::Malformed => "malformed",
      Self::Unknown => "unknown",
      Self::Duplicate => "duplicate",
      Self::Late => "late",
    }
  }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DropCounts {
  pub malformed: u64,
  pub unknown: u64,
  pub duplicate: u64,
  pub late: u64,
}

/// What happened to a return link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReturnOutcome {
  Completed,
  /// A transaction hash for a request that had ended: checked in the
  /// background and reported as the late-transaction event.
  LateTransaction,
  Dropped(DropReason),
}

/// What the waiting request thread receives.
enum Answer {
  Done(BridgeResponse),
  /// The wallet answered with this transaction hash: check it on chain.
  Verify([u8; 32]),
}

struct Pending {
  ticket: u64,
  /// Only reopen after the most recent session check confirmed this address.
  checked_epoch: u64,
  id: Zeroizing<String>,
  method: Method,
  address: Address,
  digest: [u8; 32],
  /// `eth_sendTransaction` only.
  transaction: Option<Transaction>,
  /// The chain's block number at request start (transactions; once read).
  start_block: Option<u64>,
  /// A transaction hash arrived and is being checked: the request can no
  /// longer expire or be cancelled.
  verifying: bool,
  /// A new page loaded during the check: also report the result as the
  /// late-transaction event.
  orphaned: bool,
  deadline: Instant,
  expires_at_ms: u64,
  url: Zeroizing<String>,
  code: String,
  sender: mpsc::Sender<Answer>,
  /// When the browser was last opened for it, and how often it was reopened.
  last_open: Instant,
  reopens: u32,
}

struct Finished {
  id_hash: [u8; 32],
  completed: bool,
}

/// A transaction request that ended without an answer.
struct LateTx {
  id_hash: [u8; 32],
  until: Instant,
  check: TxCheck,
  /// A hash for it is being checked: another link for the same id is a
  /// duplicate until the check ends. The entry stays unless that hash is
  /// verified, so a forged hash cannot use up the slot of a real one.
  checking: bool,
}

struct Inner {
  signer: RequestSigner,
  pending: Vec<Pending>,
  finished: VecDeque<Finished>,
  late: VecDeque<LateTx>,
  next_ticket: u64,
  drops: DropCounts,
  /// Bumped on every sign-in, sign-out, profile switch or token removal; a
  /// request records only if the epoch it was checked under still holds.
  session_epoch: u64,
  /// A signature belongs to the document that requested it.
  page_epoch: u64,
  /// No browser opens for a new request before this (after a cancel).
  cooldown_until: Option<Instant>,
  /// When the last dropped-link summary was logged.
  last_drop_summary: Option<Instant>,
  /// Remembered transactions pushed out by newer ones, not yet logged.
  late_evicted: u64,
}

pub struct Forwarder {
  host: Arc<dyn Host>,
  verifier: Arc<dyn TxVerifier>,
  ttl: Duration,
  /// Shared with the threads that check late transaction hashes.
  inner: Arc<Mutex<Inner>>,
}

impl std::fmt::Debug for Forwarder {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    let (signer, pending) = {
      let inner = self.lock();
      (inner.signer.address(), inner.pending.len())
    };
    f.debug_struct("Forwarder")
      .field("signer", &crypto::checksum_address(&signer))
      .field("pending", &pending)
      .finish_non_exhaustive()
  }
}

fn now_ms() -> u64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|d| d.as_millis() as u64)
    .unwrap_or(0)
}

fn check_launch(
  ready: impl FnOnce() -> bool,
  still_pending: impl FnOnce() -> bool,
  deadline: Instant,
) -> Result<(), BridgeResponse> {
  // The handler check can take time. Check the deadline and request again
  // after it finishes, without holding the wallet lock while it runs.
  let confirmed = ready();
  if Instant::now() >= deadline {
    Err(BridgeResponse::fail(BridgeCode::Expired, "timed-out"))
  } else if !still_pending() {
    Err(BridgeResponse::fail(
      BridgeCode::Cancelled,
      "profile-changed",
    ))
  } else if !confirmed {
    Err(BridgeResponse::fail(
      BridgeCode::Failed,
      "browser-not-opened",
    ))
  } else {
    Ok(())
  }
}

fn new_request_id() -> Zeroizing<String> {
  let mut bytes = Zeroizing::new([0u8; 32]);
  chacha20poly1305::aead::OsRng.fill_bytes(bytes.as_mut());
  Zeroizing::new(contract::base64url(bytes.as_ref()))
}

fn check_of(tx: &Transaction, start_block: Option<u64>) -> TxCheck {
  TxCheck {
    chain_id: tx.chain_id,
    from: tx.from,
    to: tx.to,
    data: tx.data.clone(),
    value: tx.value,
    start_block,
  }
}

/// The page's answer for a checked transaction hash.
fn verdict_response(verdict: Verdict, hash: &[u8; 32]) -> BridgeResponse {
  let transaction_hash = format!("0x{}", crypto::hex(hash));
  let unconfirmed = |code, reason| BridgeResponse::Unconfirmed {
    code,
    reason,
    transaction_hash: transaction_hash.clone(),
  };
  match verdict {
    // Return the submitted hash. The site tracks execution and finality.
    Verdict::Matched => BridgeResponse::Ok(transaction_hash.clone()),
    Verdict::Mismatch => unconfirmed(BridgeCode::Failed, "transaction-mismatch"),
    Verdict::NotVisible => unconfirmed(BridgeCode::Unverified, "transaction-not-visible"),
    Verdict::RpcUnavailable => unconfirmed(BridgeCode::Unverified, "rpc-unavailable"),
  }
}

fn late_event(response: &BridgeResponse, chain_id: u64) -> Value {
  let mut event = response.to_value();
  event["chainId"] = Value::from(chain_id);
  event
}

impl Forwarder {
  /// The app's forwarder: request lifetimes per method (300 s for
  /// signatures and transactions) and the compiled-in RPC endpoints for
  /// transaction checks.
  pub fn new(host: Arc<dyn Host>, signer: RequestSigner) -> Self {
    Self::with_ttl(
      host,
      signer,
      Duration::from_millis(contract::TX_REQUEST_TTL_MS),
    )
    .with_verifier(Arc::new(rpc::RpcVerifier::new(
      rpc::RpcClient::compiled_in(),
    )))
  }

  /// `ttl` caps every request's lifetime (each method's own lifetime is
  /// the upper bound; the browser page refuses longer). No RPC: transaction
  /// checks answer `unverified` until `with_verifier` (tests).
  pub fn with_ttl(host: Arc<dyn Host>, signer: RequestSigner, ttl: Duration) -> Self {
    Self {
      host,
      verifier: Arc::new(rpc::NoRpc),
      ttl: ttl.min(Duration::from_millis(contract::TX_REQUEST_TTL_MS)),
      inner: Arc::new(Mutex::new(Inner {
        signer,
        pending: Vec::new(),
        finished: VecDeque::new(),
        late: VecDeque::new(),
        next_ticket: 1,
        drops: DropCounts::default(),
        session_epoch: 0,
        page_epoch: 0,
        cooldown_until: None,
        last_drop_summary: None,
        late_evicted: 0,
      })),
    }
  }

  /// The transaction-hash check to use.
  pub fn with_verifier(mut self, verifier: Arc<dyn TxVerifier>) -> Self {
    self.verifier = verifier;
    self
  }

  fn ttl_for(&self, method: Method) -> Duration {
    self.ttl.min(Duration::from_millis(method.ttl_ms()))
  }

  fn lock(&self) -> MutexGuard<'_, Inner> {
    self.inner.lock().unwrap_or_else(|e| e.into_inner())
  }

  /// The envelope signer's checksummed address (public).
  pub fn signer_address(&self) -> String {
    crypto::checksum_address(&self.lock().signer.address())
  }

  #[cfg(test)]
  pub fn drop_counts(&self) -> DropCounts {
    self.lock().drops
  }

  /// `{ version, methods, context, transactionRules, safeTx,
  /// networkSignatures, marketOrders }` for
  /// `window.desktopWallet.capabilities()`.
  pub fn capabilities() -> Value {
    // `context: true`: a `personal_sign` request may carry `context`, which
    // the host copies into the signed envelope (the website sends it only
    // when this says so). `transactionRules`: the SHA-256 of the
    // transaction allow-list; the website sends transactions only when it
    // equals the hash of its own table.
    json!({
      "version": contract::VERSION,
      "methods": contract::METHODS,
      "context": true,
      "transactionRules": transactions::rules_hash(),
      "safeTx": safe_tx::safe_tx_hash(),
      // The SHA-256 of the 6529 Network table (network.rs); the website
      // sends 6529 Network signatures only when it equals its own.
      "networkSignatures": network::network_hash(),
      // The SHA-256 of the market table (market.rs); the website forwards
      // trades only when it equals its own.
      "marketOrders": market::market_hash(),
    })
  }

  /// `{ pending: false }` or `{ pending: true, code, method, expiresAt }`,
  /// plus `verifying: true` while a transaction hash is being checked.
  pub fn status(&self) -> Value {
    let mut inner = self.lock();
    let ended = sweep(&mut inner, Instant::now());
    let status = status_of(&inner);
    drop(inner);
    self.finish_all(ended);
    status
  }

  /// Handles `window.desktopWallet.request(input)`. Blocks until the browser
  /// answers (and, for a transaction, the hash is checked), the request is
  /// cancelled, or it expires.
  pub fn request(&self, input: &Value) -> BridgeResponse {
    let response = self.run_request(input);
    let detail = match &response {
      BridgeResponse::Fail {
        reason: Some(reason),
        ..
      }
      | BridgeResponse::Unconfirmed { reason, .. } => format!("{} ({reason})", response.label()),
      other => other.label().to_owned(),
    };
    self
      .host
      .log(&format!("wallet forwarding: request ended: {detail}"));
    response
  }

  fn run_request(&self, input: &Value) -> BridgeResponse {
    let (epoch, page_epoch) = {
      let inner = self.lock();
      (inner.session_epoch, inner.page_epoch)
    };
    let Some(origin) = self.host.origin() else {
      return BridgeResponse::fail(BridgeCode::Failed, "app-not-ready");
    };
    let request = match contract::parse_request(input, &contract::ALLOWED_CHAIN_IDS, &origin) {
      Ok(request) => request,
      Err(problem) => return BridgeResponse::fail(problem.code(), problem.reason()),
    };
    // The session is read without the lock (the credential store blocks);
    // `start` records the request only if no session change came between.
    match self.host.active_session() {
      None => return BridgeResponse::fail(BridgeCode::NotSignedIn, "no-session"),
      Some(active) if active != request.address => {
        return BridgeResponse::fail(BridgeCode::NotSignedIn, "not-active-address")
      }
      Some(_) => {}
    }
    let scheme = self.host.scheme();
    if !contract::SCHEMES.contains(&scheme.as_str()) {
      return BridgeResponse::fail(BridgeCode::Failed, "app-not-ready");
    }
    let (ticket, url, receiver, deadline) = match self.start(&request, &origin, &scheme, epoch) {
      Ok(started) => started,
      Err(response) => return response,
    };
    // The rule id and risk class are fixed words from the table, not
    // request data.
    let rule = request
      .allowed
      .as_ref()
      .map(|a| format!(" ({}, {} risk)", a.rule_id, a.risk.as_str()))
      .unwrap_or_default();
    self.host.log(&format!(
      "wallet forwarding: opening the browser for {}{rule}",
      request.method.name()
    ));
    self.host.status_changed(self.status());
    if let Err(response) = self.check_browser(ticket, deadline) {
      self.end(ticket, response);
    } else if self.host.open_browser(&url).is_err() {
      self
        .host
        .log("wallet forwarding: could not open the browser");
      self.end(
        ticket,
        BridgeResponse::fail(BridgeCode::Failed, "browser-not-opened"),
      );
    }
    drop(url);
    // A transaction: remember the chain's block number now (the browser is
    // already open), to refuse an older identical transaction later. An
    // answer that arrives meanwhile waits in the channel.
    let start_block = request.transaction.as_ref().and_then(|tx| {
      if !self.lock().pending.iter().any(|p| p.ticket == ticket) {
        return None;
      }
      let block = self
        .verifier
        .block_number(tx.chain_id, &|line| self.host.log(line));
      let mut inner = self.lock();
      if let Some(p) = inner.pending.iter_mut().find(|p| p.ticket == ticket) {
        p.start_block = block;
      }
      block
    });
    let wait = deadline.saturating_duration_since(Instant::now());
    let answer = match receiver.recv_timeout(wait) {
      Ok(answer) => answer,
      Err(_) => {
        // Expired on the host's clock: end it unless an answer just won.
        self.end(
          ticket,
          BridgeResponse::fail(BridgeCode::Expired, "timed-out"),
        );
        receiver
          .try_recv()
          .unwrap_or(Answer::Done(BridgeResponse::fail(
            BridgeCode::Expired,
            "timed-out",
          )))
      }
    };
    let response = match (answer, &request.transaction) {
      (Answer::Done(response), _) => response,
      (Answer::Verify(hash), Some(tx)) => {
        return self.verify_pending(ticket, tx, start_block, &hash)
      }
      // Only transaction requests are ever sent a hash.
      (Answer::Verify(_), None) => BridgeResponse::fail(BridgeCode::Failed, "internal"),
    };
    self.host.status_changed(self.status());
    // A transaction may already be broadcast. Its result must still reach the page.
    if request.transaction.is_some() || !matches!(response, BridgeResponse::Ok(_)) {
      return response;
    }
    // A valid signature can arrive before the background session check.
    // Recheck on the waiting worker, outside the lock and off the deep-link thread.
    let before = self.lock().session_epoch;
    let active = self.host.active_session();
    let inner = self.lock();
    if inner.page_epoch != page_epoch {
      BridgeResponse::fail(BridgeCode::Cancelled, "page-changed")
    } else if active.is_none() {
      BridgeResponse::fail(BridgeCode::NotSignedIn, "signed-out")
    } else if active != Some(request.address) || inner.session_epoch != before {
      BridgeResponse::fail(BridgeCode::Cancelled, "profile-changed")
    } else if Instant::now() >= deadline {
      BridgeResponse::fail(BridgeCode::Expired, "timed-out")
    } else {
      response
    }
  }

  /// Checks the hash the wallet returned, then ends the request (which
  /// stayed pending, `verifying`, during the check).
  fn verify_pending(
    &self,
    ticket: u64,
    tx: &Transaction,
    start_block: Option<u64>,
    hash: &[u8; 32],
  ) -> BridgeResponse {
    self.host.save_transaction(
      tx.from,
      late_event(
        &verdict_response(Verdict::RpcUnavailable, hash),
        tx.chain_id,
      ),
    );
    self.host.status_changed(self.status());
    self
      .host
      .log("wallet forwarding: checking the transaction on chain");
    let verdict = self
      .verifier
      .verify(&check_of(tx, start_block), hash, &|line| {
        self.host.log(line)
      });
    let response = verdict_response(verdict, hash);
    self
      .host
      .save_transaction(tx.from, late_event(&response, tx.chain_id));
    let orphaned = {
      let mut inner = self.lock();
      match inner.pending.iter().position(|p| p.ticket == ticket) {
        Some(i) => {
          let pending = inner.pending.remove(i);
          remember(&mut inner, &pending.id, true);
          pending.orphaned
        }
        None => {
          // Cannot happen: nothing removes a request while its hash is
          // checked. Report the result to the app anyway, so a sent
          // transaction is never lost.
          drop(inner);
          self
            .host
            .log("wallet forwarding: a checked request was already gone");
          true
        }
      }
    };
    // The site ignores late events while it displays a waiting request.
    self.host.status_changed(self.status());
    // Return the checked outcome to the original request. Only the original
    // profile can receive a later event on the new page.
    if orphaned && self.host.active_session() == Some(tx.from) {
      self
        .host
        .late_transaction(late_event(&response, tx.chain_id));
    }
    response
  }

  /// Makes the id and the signed envelope and records the pending request.
  #[allow(clippy::type_complexity)]
  fn start(
    &self,
    request: &ValidRequest,
    origin: &str,
    scheme: &str,
    epoch: u64,
  ) -> Result<(u64, Zeroizing<String>, mpsc::Receiver<Answer>, Instant), BridgeResponse> {
    let mut inner = self.lock();
    let now = Instant::now();
    let ended = sweep(&mut inner, now);
    if !ended.is_empty() {
      drop(inner);
      self.finish_all(ended);
      inner = self.lock();
    }
    if inner.session_epoch != epoch {
      return Err(BridgeResponse::fail(
        BridgeCode::Cancelled,
        "profile-changed",
      ));
    }
    if inner.pending.len() >= MAX_PENDING {
      return Err(BridgeResponse::fail(BridgeCode::Busy, "request-in-flight"));
    }
    if inner.cooldown_until.is_some_and(|until| now < until) {
      return Err(BridgeResponse::fail(BridgeCode::Busy, "cooling-down"));
    }
    let ttl = self.ttl_for(request.method);
    let id = new_request_id();
    let issued_at = now_ms();
    let expires_at = issued_at.saturating_add(u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX));
    let bytes = Zeroizing::new(contract::encode_envelope(&Envelope {
      v: contract::VERSION,
      id: &id,
      scheme,
      origin,
      issued_at,
      expires_at,
      request: &request.input,
    }));
    let Some(signature) = inner.signer.sign_eip191(&bytes) else {
      return Err(BridgeResponse::fail(BridgeCode::Failed, "signing-failed"));
    };
    let fragment = Zeroizing::new(contract::request_fragment(&bytes, &signature));
    if fragment.len() > contract::MAX_ENVELOPE_CHARS {
      return Err(BridgeResponse::fail(
        BridgeCode::Invalid,
        "envelope-too-large",
      ));
    }
    let url = Zeroizing::new(format!("{origin}/browser-connector{}", fragment.as_str()));
    let (sender, receiver) = mpsc::channel();
    let ticket = inner.next_ticket;
    inner.next_ticket += 1;
    let deadline = now + ttl;
    inner.pending.push(Pending {
      ticket,
      checked_epoch: epoch,
      code: contract::request_code(&id),
      id,
      method: request.method,
      address: request.address,
      digest: request.digest,
      transaction: request.transaction.clone(),
      start_block: None,
      verifying: false,
      orphaned: false,
      deadline,
      expires_at_ms: expires_at,
      url: url.clone(),
      sender,
      last_open: now,
      reopens: 0,
    });
    Ok((ticket, url, receiver, deadline))
  }

  /// Ends one request (if still pending and not being checked) with
  /// `response`.
  fn end(&self, ticket: u64, response: BridgeResponse) {
    let mut inner = self.lock();
    if let Some(i) = inner
      .pending
      .iter()
      .position(|p| p.ticket == ticket && !p.verifying)
    {
      let pending = inner.pending.remove(i);
      retire(&mut inner, &pending, Instant::now());
      drop(inner);
      let _ = pending.sender.send(Answer::Done(response));
      self.log_late_evictions();
    }
  }

  fn finish_all(&self, ended: Vec<(Pending, BridgeResponse)>) {
    self.log_late_evictions();
    for (pending, response) in ended {
      let _ = pending.sender.send(Answer::Done(response));
    }
  }

  /// Logs remembered transactions that newer ones pushed out (their late
  /// hash would now be dropped as `late`).
  fn log_late_evictions(&self) {
    let evicted = std::mem::take(&mut self.lock().late_evicted);
    if evicted > 0 {
      self.host.log(&format!(
        "wallet forwarding: forgot {evicted} ended transaction request(s) (memory full)"
      ));
    }
  }

  /// `window.desktopWallet.cancel()`: cancels the request in flight.
  pub fn cancel(&self) -> usize {
    self.cancel_all(BridgeCode::Cancelled, "cancelled-in-app")
  }

  /// A new document loaded in the main window: it cannot receive an earlier
  /// request's answer. Cancels waiting requests; a transaction being
  /// checked finishes and is also reported as the late-transaction event.
  pub fn page_changed(&self) -> usize {
    {
      let mut inner = self.lock();
      inner.page_epoch += 1;
      inner.session_epoch += 1;
      for p in inner.pending.iter_mut().filter(|p| p.verifying) {
        p.orphaned = true;
      }
    }
    self.cancel_all(BridgeCode::Cancelled, "page-changed")
  }

  /// Cancels every pending request (sign-out, profile switch, new page),
  /// except a transaction whose hash is being checked: it may already be
  /// broadcast, so it finishes with the check's result.
  pub fn cancel_all(&self, code: BridgeCode, reason: &'static str) -> usize {
    let mut inner = self.lock();
    let now = Instant::now();
    let (verifying, cancelled): (Vec<Pending>, Vec<Pending>) =
      inner.pending.drain(..).partition(|p| p.verifying);
    inner.pending = verifying;
    for p in &cancelled {
      retire(&mut inner, p, now);
    }
    if !cancelled.is_empty() {
      inner.cooldown_until = Some(now + CANCEL_COOLDOWN);
    }
    drop(inner);
    self.log_late_evictions();
    let count = cancelled.len();
    for p in cancelled {
      let _ = p
        .sender
        .send(Answer::Done(BridgeResponse::fail(code, reason)));
    }
    if count > 0 {
      self.host.log(&format!(
        "wallet forwarding: cancelled {count} request(s) ({reason})"
      ));
    }
    count
  }

  /// The signed-in profile may have changed (sign-in, sign-out, switch,
  /// token removal): a pending request bound to another address, or to an
  /// address without a session, is cancelled.
  pub fn session_changed(&self) {
    let (ticket, epoch) = {
      let mut inner = self.lock();
      inner.session_epoch += 1;
      let Some(p) = inner.pending.first().filter(|p| !p.verifying) else {
        return;
      };
      (p.ticket, inner.session_epoch)
    };
    let active = self.host.active_session();
    let mut inner = self.lock();
    // A slower store read must not cancel a replacement request or undo
    // a more recent session check.
    if inner.session_epoch != epoch {
      return;
    }
    let Some(p) = inner
      .pending
      .first_mut()
      .filter(|p| p.ticket == ticket && !p.verifying)
    else {
      return;
    };
    if Some(p.address) == active {
      p.checked_epoch = epoch;
      return;
    }
    let pending = inner.pending.remove(0);
    let now = Instant::now();
    retire(&mut inner, &pending, now);
    inner.cooldown_until = Some(now + CANCEL_COOLDOWN);
    drop(inner);
    let (code, reason) = match active {
      None => (BridgeCode::NotSignedIn, "signed-out"),
      Some(_) => (BridgeCode::Cancelled, "profile-changed"),
    };
    self.finish_all(vec![(pending, BridgeResponse::fail(code, reason))]);
    self.host.log(&format!(
      "wallet forwarding: cancelled 1 request(s) ({reason})"
    ));
    self.host.status_changed(self.status());
  }

  /// A session change is about to be checked (auth hook): bump the epoch
  /// at once, without the credential store, so a request being started
  /// right now does not record under the old session.
  pub fn note_session_change(&self) {
    self.lock().session_epoch += 1;
  }

  fn check_browser(&self, ticket: u64, deadline: Instant) -> Result<(), BridgeResponse> {
    check_launch(
      || self.host.wallet_return_ready(),
      || {
        let inner = self.lock();
        inner
          .pending
          .iter()
          .any(|p| p.ticket == ticket && !p.verifying && p.checked_epoch == inner.session_epoch)
      },
      deadline,
    )
  }

  /// `window.desktopWallet.reopen()`: opens the pending request's page again
  /// (the user closed the tab). At most once per `REOPEN_INTERVAL` and
  /// `MAX_REOPENS` times per request, and not once the wallet has answered.
  /// True when the page was opened.
  pub fn reopen(&self) -> bool {
    let url = {
      let mut inner = self.lock();
      let now = Instant::now();
      let ended = sweep(&mut inner, now);
      let epoch = inner.session_epoch;
      let url = inner.pending.first_mut().and_then(|p| {
        let allowed = !p.verifying
          && p.checked_epoch == epoch
          && p.reopens < MAX_REOPENS
          && now.saturating_duration_since(p.last_open) >= REOPEN_INTERVAL;
        if allowed {
          p.reopens += 1;
          p.last_open = now;
        }
        allowed.then(|| (p.ticket, p.deadline, p.url.clone()))
      });
      drop(inner);
      self.finish_all(ended);
      url
    };
    match url {
      Some((ticket, deadline, url)) => {
        if self.check_browser(ticket, deadline).is_err() {
          return false;
        }
        if self.host.open_browser(&url).is_err() {
          self
            .host
            .log("wallet forwarding: could not open the browser again");
        }
        true
      }
      None => false,
    }
  }

  #[cfg(any(test, not(feature = "auto-install")))]
  pub fn receive_return(&self, data: &Value) -> ReturnOutcome {
    self.receive_return_guarded(data, Some(()))
  }

  /// Consume a wallet return once. A late transaction outlives the original
  /// wallet request, so take a separate restart reservation before matching.
  pub fn receive_return_guarded(
    &self,
    data: &Value,
    reservation: Option<impl Send + 'static>,
  ) -> ReturnOutcome {
    let outcome = self.consume_return(data, Instant::now(), reservation);
    match outcome {
      ReturnOutcome::Completed => self
        .host
        .log("wallet forwarding: received the browser's answer"),
      ReturnOutcome::LateTransaction => self
        .host
        .log("wallet forwarding: received a transaction after its request ended"),
      ReturnOutcome::Dropped(reason) => {
        if let Some(line) = self.drop_log_line(reason, Instant::now()) {
          self.host.log(&line);
        }
      }
    }
    outcome
  }

  /// The log line for a dropped link, rate-limited: the first
  /// `DROP_LOG_LINES` drops each, then one summary per interval.
  fn drop_log_line(&self, reason: DropReason, now: Instant) -> Option<String> {
    let mut inner = self.lock();
    let d = inner.drops;
    let total = d.malformed + d.unknown + d.duplicate + d.late;
    let summary = format!(
      "dropped so far: malformed {}, unknown {}, duplicate {}, late {}",
      d.malformed, d.unknown, d.duplicate, d.late
    );
    if total <= DROP_LOG_LINES {
      return Some(format!(
        "wallet forwarding: dropped a return link ({}); {summary}",
        reason.label()
      ));
    }
    let due = inner
      .last_drop_summary
      .is_none_or(|last| now.saturating_duration_since(last) >= DROP_SUMMARY_INTERVAL);
    if !due {
      return None;
    }
    inner.last_drop_summary = Some(now);
    Some(format!(
      "wallet forwarding: dropping return links (lines limited); {summary}"
    ))
  }

  fn consume_return(
    &self,
    data: &Value,
    now: Instant,
    reservation: Option<impl Send + 'static>,
  ) -> ReturnOutcome {
    let mut inner = self.lock();
    let ended = sweep(&mut inner, now);
    let outcome = match_return(&mut inner, data, now);
    drop(inner);
    self.finish_all(ended);
    match outcome {
      Ok(Matched::Finished(pending, response)) => {
        let _ = pending.sender.send(Answer::Done(response));
        // A failure-answered transaction may have pushed an older one out
        // of the late list.
        self.log_late_evictions();
        ReturnOutcome::Completed
      }
      Ok(Matched::Verify) => ReturnOutcome::Completed,
      Ok(Matched::Late(id_hash, check, hash)) => {
        let host = self.host.clone();
        let verifier = self.verifier.clone();
        let inner = self.inner.clone();
        let pending = late_event(
          &verdict_response(Verdict::RpcUnavailable, &hash),
          check.chain_id,
        );
        // A restart may already be committed when the link arrives. Record
        // the hash before returning to the event loop in that case.
        if reservation.is_none() {
          host.save_transaction(check.from, pending.clone());
        }
        // Off the deep-link handler: the check can take a minute.
        std::thread::spawn(move || {
          if reservation.is_some() {
            host.save_transaction(check.from, pending);
          }
          let verdict = verifier.verify(&check, &hash, &|line| host.log(line));
          {
            let mut inner = inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(at) = inner.late.iter().position(|l| l.id_hash == id_hash) {
              if verdict == Verdict::Matched {
                // Once: a later link for the same id is a duplicate.
                inner.late.remove(at);
                if let Some(f) = inner.finished.iter_mut().find(|f| f.id_hash == id_hash) {
                  f.completed = true;
                }
              } else {
                inner.late[at].checking = false;
              }
            }
          }
          let response = verdict_response(verdict, &hash);
          host.log(&format!(
            "wallet forwarding: late transaction checked: {}",
            response.label()
          ));
          let event = late_event(&response, check.chain_id);
          host.save_transaction(check.from, event.clone());
          if host.active_session() == Some(check.from) {
            host.late_transaction(event);
          }
          drop(reservation);
        });
        ReturnOutcome::LateTransaction
      }
      Err(reason) => ReturnOutcome::Dropped(reason),
    }
  }
}

fn status_of(inner: &Inner) -> Value {
  match inner.pending.first() {
    None => json!({ "pending": false }),
    Some(p) => {
      let mut status = json!({
        "pending": true,
        "code": p.code,
        "method": p.method.name(),
        "expiresAt": p.expires_at_ms,
      });
      if p.verifying {
        status["verifying"] = Value::Bool(true);
      }
      status
    }
  }
}

fn remember(inner: &mut Inner, id: &str, completed: bool) {
  if inner.finished.len() >= FINISHED_MEMORY {
    inner.finished.pop_front();
  }
  inner.finished.push_back(Finished {
    id_hash: crypto::sha256(id.as_bytes()),
    completed,
  });
}

/// A request that ended without an answer (or a transaction the browser page
/// answered with a failure): remembered as finished, and a transaction also
/// for a late hash.
fn retire(inner: &mut Inner, pending: &Pending, now: Instant) {
  remember(inner, &pending.id, false);
  if let Some(tx) = &pending.transaction {
    inner.late.retain(|l| l.until > now);
    if inner.late.len() >= LATE_MEMORY {
      inner.late.pop_front();
      inner.late_evicted += 1;
    }
    inner.late.push_back(LateTx {
      id_hash: crypto::sha256(pending.id.as_bytes()),
      until: now + LATE_WINDOW,
      check: check_of(tx, pending.start_block),
      checking: false,
    });
  }
}

/// Removes requests past their deadline (not those being checked); returns
/// them with `expired`.
fn sweep(inner: &mut Inner, now: Instant) -> Vec<(Pending, BridgeResponse)> {
  let mut ended = Vec::new();
  let mut i = 0;
  while i < inner.pending.len() {
    if now >= inner.pending[i].deadline && !inner.pending[i].verifying {
      let p = inner.pending.remove(i);
      retire(inner, &p, now);
      ended.push((p, BridgeResponse::fail(BridgeCode::Expired, "timed-out")));
    } else {
      i += 1;
    }
  }
  ended
}

/// What a matched return link does.
enum Matched {
  /// The request is finished with this answer.
  Finished(Box<Pending>, BridgeResponse),
  /// A transaction hash for the live request, already sent to its thread
  /// (under the lock, so an expiry never sees `verifying` without it).
  Verify,
  /// A transaction hash for a request that had ended: its id hash, the
  /// transaction and the returned hash.
  Late([u8; 32], TxCheck, [u8; 32]),
}

/// Matches a return link to a live request (or a remembered transaction).
/// Every drop leaves pending requests untouched.
fn match_return(inner: &mut Inner, data: &Value, now: Instant) -> Result<Matched, DropReason> {
  let drop_with = |inner: &mut Inner, reason: DropReason| {
    let d = &mut inner.drops;
    match reason {
      DropReason::Malformed => d.malformed += 1,
      DropReason::Unknown => d.unknown += 1,
      DropReason::Duplicate => d.duplicate += 1,
      DropReason::Late => d.late += 1,
    }
    Err(reason)
  };
  let Some(head) = contract::parse_result_head(data) else {
    return drop_with(inner, DropReason::Malformed);
  };
  let position = inner
    .pending
    .iter()
    .position(|p| crypto::constant_time_eq(p.id.as_bytes(), head.id.as_bytes()));
  let Some(i) = position else {
    let hash = crypto::sha256(head.id.as_bytes());
    inner.late.retain(|l| l.until > now);
    if let Some(at) = inner
      .late
      .iter()
      .position(|l| crypto::constant_time_eq(&l.id_hash, &hash))
    {
      match head.body_for(Method::SendTransaction) {
        Some(ResultBody::TransactionHash(tx_hash)) => {
          let late = &mut inner.late[at];
          if late.checking {
            return drop_with(inner, DropReason::Duplicate);
          }
          late.checking = true;
          let check = late.check.clone();
          return Ok(Matched::Late(hash, check, tx_hash));
        }
        Some(_) => return drop_with(inner, DropReason::Late),
        None => return drop_with(inner, DropReason::Malformed),
      }
    }
    let reason = match inner.finished.iter().find(|f| f.id_hash == hash) {
      Some(f) if f.completed => DropReason::Duplicate,
      Some(_) => DropReason::Late,
      None => DropReason::Unknown,
    };
    return drop_with(inner, reason);
  };
  let Some(body) = head.body_for(inner.pending[i].method) else {
    return drop_with(inner, DropReason::Malformed);
  };
  if inner.pending[i].verifying {
    // The hash already came; this link adds nothing.
    return drop_with(inner, DropReason::Duplicate);
  }
  if let ResultBody::TransactionHash(tx_hash) = body {
    let pending = &mut inner.pending[i];
    pending.verifying = true;
    let _ = pending.sender.send(Answer::Verify(tx_hash));
    return Ok(Matched::Verify);
  }
  let pending = inner.pending.remove(i);
  if matches!(body, ResultBody::Failure(_)) && pending.transaction.is_some() {
    // The browser page answered a transaction with a failure, but a wallet
    // prompt it opened may still send it: like an ended request, a hash
    // that arrives later is checked and reported as a late transaction.
    retire(inner, &pending, now);
  } else {
    remember(inner, &pending.id, true);
  }
  let response = match body {
    ResultBody::Signature(_, bytes) => {
      let canonical = crypto::canonical_signature(&bytes);
      let verified = crypto::recover(&pending.digest, &bytes) == Some(pending.address);
      if let (true, Some(canonical)) = (verified, canonical) {
        // Low s, v 27/28: the only form the page gets.
        BridgeResponse::Ok(format!("0x{}", crypto::hex(&canonical)))
      } else {
        // Wrong signer or payload; also any smart-contract wallet signature
        // (ERC-1271), which the host cannot verify (see the docs).
        BridgeResponse::fail(BridgeCode::Failed, "unverified-signature")
      }
    }
    ResultBody::Failure(failure) => BridgeResponse::fail(failure.code(), "answered-in-browser"),
    // Handled above.
    ResultBody::TransactionHash(_) => BridgeResponse::fail(BridgeCode::Failed, "internal"),
  };
  Ok(Matched::Finished(Box::new(pending), response))
}

#[cfg(test)]
impl Forwarder {
  /// Tests: the live request's id, as the browser page would know it.
  pub fn test_pending_id(&self) -> Option<String> {
    self.lock().pending.first().map(|p| p.id.to_string())
  }

  pub fn test_consume_at(&self, data: &Value, now: Instant) -> ReturnOutcome {
    self.consume_return(data, now, Some(()))
  }

  /// Tests: pretend the last browser open was `ago` earlier.
  pub fn test_age_last_open(&self, ago: Duration) {
    if let Some(p) = self.lock().pending.first_mut() {
      p.last_open = Instant::now().checked_sub(ago).unwrap_or(p.last_open);
    }
  }

  /// Tests: end the cancel cool-down now.
  pub fn test_end_cooldown(&self) {
    self.lock().cooldown_until = None;
  }

  pub fn test_drop_log_line(&self, reason: DropReason, now: Instant) -> Option<String> {
    self.drop_log_line(reason, now)
  }

  /// Tests: how many transaction requests are remembered for late hashes.
  pub fn test_late_count(&self) -> usize {
    self.lock().late.len()
  }
}

#[cfg(test)]
mod launch_tests {
  use super::*;
  use std::cell::Cell;

  #[test]
  fn wallet_return_requires_confirmation_for_every_launch() {
    let deadline = Instant::now() + Duration::from_secs(60);
    assert!(check_launch(|| true, || true, deadline).is_ok());
    assert_eq!(
      check_launch(|| false, || true, deadline),
      Err(BridgeResponse::fail(
        BridgeCode::Failed,
        "browser-not-opened"
      ))
    );
  }

  #[test]
  fn wallet_return_observes_cancellation_and_expiry_during_the_check() {
    let pending = Cell::new(true);
    let confirm = || {
      pending.set(false);
      true
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    assert_eq!(
      check_launch(confirm, || pending.get(), deadline),
      Err(BridgeResponse::fail(
        BridgeCode::Cancelled,
        "profile-changed"
      ))
    );
    assert_eq!(
      check_launch(|| true, || true, Instant::now()),
      Err(BridgeResponse::fail(BridgeCode::Expired, "timed-out"))
    );
  }
}
