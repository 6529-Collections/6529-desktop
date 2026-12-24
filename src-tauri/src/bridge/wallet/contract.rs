// OWNER: wallet-forwarding
//
// The host side of the website's shared contract `lib/desktop/walletForwarding.ts`
// (`parseWalletRequest`, the request envelope and fragment, `walletRequestCode`,
// `parseWalletResult`, `WalletBridgeResponse`). The host produces and accepts
// exactly what that module defines; the vectors in `testdata/vectors.json`
// were made with it (and viem) and are checked byte for byte in tests.rs.
//
// Rules (the website's allow-lists are mirrored exactly):
// - methods: `personal_sign`, `eth_signTypedData_v4` and (Wallet Complete
//   step 2) `eth_sendTransaction`;
// - the input object has exactly `method`, `params`, `address`, `chainId`
//   (and `context`, for `personal_sign` only);
// - `personal_sign`: only the formats in messages.rs `MESSAGE_FORMATS`
//   (an allow-list; login-like shapes are refused by name);
// - typed data: only the schemas in schemas.rs (6529 Network operations:
//   network.rs), and it must be hashable by
//   eip712.rs (the host verifies the returned signature against that
//   digest); its primary type must be an own key of `types`;
// - `eth_sendTransaction`: one canonical transaction object, exactly
//   `{from, to, data, value}` in that order (no gas, fees, nonce, type or
//   any other key: those are the wallet's), `from` = `address`, and only
//   what the allow-list in transactions.rs allows. Version 1 is unchanged:
//   signature requests serialize to the same bytes as before.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::Serialize;
use serde_json::{Map, Value};

use super::abi::U256;
use super::crypto::{self, Address};
use super::eip712;
use super::market::{self, MarketProblem};
use super::messages::{self, MessageContext, MessageVerdict};
use super::schemas::{self, SchemaContext, SchemaProblem};
use super::transactions::{self, Allowed, Transaction, TxProblem};

pub const VERSION: u64 = 1;
/// How long the user has to answer a signature request in the browser
/// (`WALLET_REQUEST_TTL_MS`): opening the browser, connecting the wallet, a
/// network switch and a hardware wallet's confirmation all fit. Five
/// minutes, as a transaction (rc.5; it was two).
pub const REQUEST_TTL_MS: u64 = 300_000;
/// How long the user has for a transaction: opening the browser,
/// connecting, reviewing, the page's preflight and a hardware wallet's
/// confirmation.
pub const TX_REQUEST_TTL_MS: u64 = 300_000;

pub const PERSONAL_SIGN: &str = "personal_sign";
pub const SIGN_TYPED_DATA_V4: &str = "eth_signTypedData_v4";
pub const SEND_TRANSACTION: &str = "eth_sendTransaction";
/// What this host forwards.
pub const METHODS: [&str; 3] = [PERSONAL_SIGN, SIGN_TYPED_DATA_V4, SEND_TRANSACTION];
/// The keys of an `eth_sendTransaction` request's transaction object, in
/// their canonical order. Every other key (gas, fees, nonce, type, access
/// list, chain id, input, ...) is refused, not dropped.
pub const TX_KEYS: [&str; 4] = ["from", "to", "data", "value"];

/// Chains the website may use: mainnet, and Sepolia for its testnet toggle.
/// The toggle itself is the website's; the host cannot see it.
pub const ALLOWED_CHAIN_IDS: [u64; 2] = [1, 11_155_111];

// Size caps, as the contract's.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024;
pub const MAX_TYPED_DATA_CHARS: usize = 16 * 1024;
pub const MAX_ENVELOPE_CHARS: usize = 32 * 1024;
pub const MAX_RESULT_CHARS: usize = 1024;
/// A `personal_sign` request's `context`, in UTF-8 bytes (`MAX_CONTEXT_BYTES`).
pub const MAX_CONTEXT_BYTES: usize = 16 * 1024;
/// The keys a request may have (`WALLET_REQUEST_KEYS`).
const REQUEST_KEYS: [&str; 5] = ["method", "params", "address", "chainId", "context"];
const MAX_TYPED_DATA_TYPES: usize = 32;
const MAX_TYPED_DATA_FIELDS: usize = 64;
const MAX_ARRAY_DEPTH: usize = 4;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
  PersonalSign,
  SignTypedDataV4,
  SendTransaction,
}

impl Method {
  pub fn name(self) -> &'static str {
    match self {
      Method::PersonalSign => PERSONAL_SIGN,
      Method::SignTypedDataV4 => SIGN_TYPED_DATA_V4,
      Method::SendTransaction => SEND_TRANSACTION,
    }
  }

  /// The request lifetime for this method, in milliseconds.
  pub fn ttl_ms(self) -> u64 {
    match self {
      Method::SendTransaction => TX_REQUEST_TTL_MS,
      Method::PersonalSign | Method::SignTypedDataV4 => REQUEST_TTL_MS,
    }
  }
}

/// Why a request was refused before the browser was opened. The first seven
/// are the contract's `WalletRequestProblem` names; the rest are host-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
  UnsupportedMethod,
  InvalidParams,
  WrongAddress,
  WrongChain,
  TooLarge,
  /// Typed data eip712.rs cannot hash unambiguously.
  UnhashableTypedData,
  /// A message that is not readable text (invalid UTF-8, hidden characters).
  UnreadableMessage,
  /// A `personal_sign` message that could be a login (any format).
  SignInChallenge,
  /// A readable message that is not on the allow-list.
  UnlistedMessage,
  /// Typed data that is not on the allow-list.
  UnknownTypedData,
  /// Allow-listed typed data naming another wallet.
  WrongWallet,
  /// Allow-listed typed data naming another origin.
  WrongOrigin,
  /// Allow-listed typed data whose statement does not match its fields.
  StatementMismatch,
  /// A transaction no rule covers (chain, contract, function).
  UnknownTransaction,
  /// A transaction whose rule matched but whose calldata, arguments or
  /// value the rule refuses.
  TransactionRule,
  /// A Safe transaction for a pinned Safe whose message the SafeTx rules
  /// refuse (fields, operation, target, calls).
  SafeTxRule,
  /// A 6529 Network operation on the list whose header or body the network
  /// rules refuse (network.rs).
  NetworkRule,
  /// A trade (a Seaport call or order on the market table) that the market
  /// rules refuse (market.rs).
  MarketRule,
}

impl Problem {
  pub fn reason(self) -> &'static str {
    match self {
      Problem::UnsupportedMethod => "unsupported-method",
      Problem::InvalidParams => "invalid-params",
      Problem::WrongAddress => "wrong-address",
      Problem::WrongChain => "wrong-chain",
      Problem::TooLarge => "too-large",
      Problem::UnhashableTypedData => "unhashable-typed-data",
      Problem::UnreadableMessage => "unreadable-message",
      Problem::SignInChallenge => "sign-in-message",
      Problem::UnlistedMessage => "unknown-message",
      Problem::UnknownTypedData => "unknown-typed-data",
      Problem::WrongWallet => "wrong-wallet",
      Problem::WrongOrigin => "wrong-origin",
      Problem::StatementMismatch => "statement-mismatch",
      Problem::UnknownTransaction => "unknown-transaction",
      Problem::TransactionRule => "transaction-rule",
      Problem::SafeTxRule => "safe-tx-rule",
      Problem::NetworkRule => "network-rule",
      Problem::MarketRule => "market-rule",
    }
  }

  /// The `WalletBridgeResponse` failure code the page gets.
  pub fn code(self) -> BridgeCode {
    match self {
      Problem::UnsupportedMethod => BridgeCode::Unsupported,
      Problem::WrongChain => BridgeCode::WrongChain,
      // Not on the allow-lists: the contract's `refused`.
      Problem::UnreadableMessage
      | Problem::SignInChallenge
      | Problem::UnlistedMessage
      | Problem::UnknownTypedData
      | Problem::WrongWallet
      | Problem::WrongOrigin
      | Problem::StatementMismatch
      | Problem::UnknownTransaction
      | Problem::TransactionRule
      | Problem::SafeTxRule
      | Problem::NetworkRule
      | Problem::MarketRule => BridgeCode::Refused,
      Problem::InvalidParams
      | Problem::WrongAddress
      | Problem::TooLarge
      | Problem::UnhashableTypedData => BridgeCode::Invalid,
    }
  }
}

/// An `eth_sendTransaction` request's transaction object, canonical text,
/// in the contract's key order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TxParams {
  pub from: String,
  pub to: String,
  pub data: String,
  pub value: String,
}

/// A request's `params`: strings for the signature methods (serialized
/// exactly as before), one transaction object for `eth_sendTransaction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Params {
  Strings(Vec<String>),
  Transaction([TxParams; 1]),
}

impl From<Vec<String>> for Params {
  fn from(params: Vec<String>) -> Self {
    Params::Strings(params)
  }
}

/// What the page sent, as the envelope carries it (`WalletRequestInput`).
/// Field order is the contract's `JSON.stringify` order. Every value is a
/// string or an integer in canonical form, so the host re-serializes them
/// exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestInput {
  pub method: String,
  pub params: Params,
  pub address: String,
  #[serde(rename = "chainId")]
  pub chain_id: u64,
  /// `personal_sign` only: the page's optional `context` text, copied as
  /// received (a JSON string value: serde escapes it exactly as
  /// `JSON.stringify` does; its content is never parsed by the host).
  #[serde(skip_serializing_if = "Option::is_none")]
  pub context: Option<String>,
}

/// A validated request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidRequest {
  pub input: RequestInput,
  pub method: Method,
  /// The signer, bound to the request.
  pub address: Address,
  /// What the wallet must sign: the EIP-191 hash of the message, or the
  /// EIP-712 digest of the typed data. For a transaction: the SHA-256 of
  /// the canonical request (`input` as JSON), which identifies it.
  pub digest: [u8; 32],
  /// `eth_sendTransaction` only: the transaction the host checks the
  /// returned hash against.
  pub transaction: Option<Transaction>,
  /// `eth_sendTransaction` only: the rule that allowed it (for logs).
  pub allowed: Option<Allowed>,
}

/// JavaScript `string.length`.
pub fn js_len(s: &str) -> usize {
  s.encode_utf16().count()
}

/// `typeof v === "number" && Number.isSafeInteger(v)`.
fn safe_integer(value: &Value) -> Option<i64> {
  let n = value.as_number()?;
  let v = if let Some(i) = n.as_i64() {
    i
  } else {
    let f = n.as_f64()?;
    if !f.is_finite() || f.fract() != 0.0 || f.abs() > MAX_SAFE_INTEGER as f64 {
      return None;
    }
    f as i64
  };
  (v.abs() <= MAX_SAFE_INTEGER).then_some(v)
}

/// The contract's `readChainId`: a safe integer, or a hex
/// (`^0x[0-9a-fA-F]{1,16}$`) or decimal (`^[1-9][0-9]{0,19}$`) string, read
/// exactly (no rounding) and bounded to 1..2^53-1.
pub fn read_chain_id(value: &Value) -> Option<u64> {
  let parsed: u128 = match value {
    Value::Number(_) => u128::try_from(safe_integer(value)?).ok()?,
    Value::String(s) => {
      if let Some(hex) = s.strip_prefix("0x") {
        if hex.is_empty() || hex.len() > 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
          return None;
        }
        u128::from_str_radix(hex, 16).ok()?
      } else {
        let b = s.as_bytes();
        if b.is_empty() || b.len() > 20 || b[0] == b'0' || !b.iter().all(u8::is_ascii_digit) {
          return None;
        }
        s.parse::<u128>().ok()?
      }
    }
    _ => return None,
  };
  (parsed > 0 && parsed <= MAX_SAFE_INTEGER as u128).then_some(parsed as u64)
}

fn check_chain_id(value: Option<&Value>, chain_id: u64) -> Result<(), Problem> {
  match value {
    None => Ok(()),
    Some(v) => match read_chain_id(v) {
      None => Err(Problem::InvalidParams),
      Some(c) if c == chain_id => Ok(()),
      Some(_) => Err(Problem::WrongChain),
    },
  }
}

/// `^[A-Za-z_$][A-Za-z0-9_$]{0,63}$`
fn is_type_name(s: &str) -> bool {
  let b = s.as_bytes();
  !b.is_empty()
    && b.len() <= 64
    && (b[0].is_ascii_alphabetic() || b[0] == b'_' || b[0] == b'$')
    && b
      .iter()
      .all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'$')
}

/// A type name with up to four `[n]` suffixes (n: up to four digits).
fn is_field_type(value: &str) -> bool {
  let mut base = value;
  for _ in 0..MAX_ARRAY_DEPTH {
    let Some(open) = base.strip_suffix(']').and_then(|b| b.rfind('[')) else {
      break;
    };
    let digits = &base[open + 1..base.len() - 1];
    if digits.len() > 4 || !digits.bytes().all(|d| d.is_ascii_digit()) {
      break;
    }
    base = &base[..open];
  }
  is_type_name(base)
}

fn same_address(value: Option<&Value>, address: &Address) -> bool {
  value
    .and_then(Value::as_str)
    .and_then(crypto::parse_address)
    .is_some_and(|a| &a == address)
}

fn read_types(value: Option<&Value>) -> Option<&Map<String, Value>> {
  let types = value?.as_object()?;
  if types.is_empty() || types.len() > MAX_TYPED_DATA_TYPES {
    return None;
  }
  for (name, fields) in types {
    let fields = fields.as_array()?;
    if !is_type_name(name) || fields.len() > MAX_TYPED_DATA_FIELDS {
      return None;
    }
    for field in fields {
      let field = field.as_object()?;
      let name = field.get("name")?.as_str()?;
      let ty = field.get("type")?.as_str()?;
      if !is_type_name(name) || !is_field_type(ty) {
        return None;
      }
    }
  }
  Some(types)
}

/// A `personal_sign` request's optional `context` (`readContext`): absent,
/// or a non-empty string of at most `MAX_CONTEXT_BYTES` UTF-8 bytes. Only
/// its type and size are checked; the browser page checks it against the
/// message's payload hash before it shows anything.
fn read_context(value: Option<&Value>) -> Result<Option<String>, Problem> {
  match value {
    None => Ok(None),
    Some(Value::String(text)) if !text.is_empty() => {
      if text.len() > MAX_CONTEXT_BYTES {
        Err(Problem::TooLarge)
      } else {
        Ok(Some(text.clone()))
      }
    }
    Some(_) => Err(Problem::InvalidParams),
  }
}

fn parse_personal_sign(
  params: &[Value],
  address: &Address,
  origin: &str,
  raw_context: Option<&Value>,
  context: &mut Option<String>,
) -> Result<[u8; 32], Problem> {
  let [message, signer] = params else {
    return Err(Problem::InvalidParams);
  };
  let message = message.as_str().ok_or(Problem::InvalidParams)?;
  // Shape and size from the string itself, before anything is decoded.
  let digits = message.strip_prefix("0x").ok_or(Problem::InvalidParams)?;
  if digits.is_empty() || digits.len() % 2 != 0 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
    return Err(Problem::InvalidParams);
  }
  if digits.len() / 2 > MAX_MESSAGE_BYTES {
    return Err(Problem::TooLarge);
  }
  if !same_address(Some(signer), address) {
    return Err(Problem::WrongAddress);
  }
  *context = read_context(raw_context)?;
  let bytes = crypto::parse_hex_bytes(message).ok_or(Problem::InvalidParams)?;
  let ctx = MessageContext { address, origin };
  match messages::classify(&bytes, &ctx) {
    // The fee drip commits to no content: a context with it is refused (the
    // browser page refuses it too).
    MessageVerdict::Allowed("network-drip") if context.is_some() => Err(Problem::InvalidParams),
    MessageVerdict::Allowed(_) => Ok(crypto::eip191_hash(&bytes)),
    MessageVerdict::Unreadable => Err(Problem::UnreadableMessage),
    MessageVerdict::SignIn => Err(Problem::SignInChallenge),
    MessageVerdict::Unlisted => Err(Problem::UnlistedMessage),
  }
}

fn parse_typed_data(
  params: &[Value],
  address: &Address,
  chain_id: u64,
  origin: &str,
  now_seconds: u64,
) -> Result<[u8; 32], Problem> {
  let [signer, payload] = params else {
    return Err(Problem::InvalidParams);
  };
  let payload = payload.as_str().ok_or(Problem::InvalidParams)?;
  if js_len(payload) > MAX_TYPED_DATA_CHARS {
    return Err(Problem::TooLarge);
  }
  if !same_address(Some(signer), address) {
    return Err(Problem::WrongAddress);
  }
  let parsed: Value = serde_json::from_str(payload).map_err(|_| Problem::InvalidParams)?;
  let parsed = parsed.as_object().ok_or(Problem::InvalidParams)?;
  let types = read_types(parsed.get("types")).ok_or(Problem::InvalidParams)?;
  let domain = parsed.get("domain").and_then(Value::as_object);
  let message = parsed.get("message").and_then(Value::as_object);
  let primary_type = parsed.get("primaryType").and_then(Value::as_str);
  let (Some(domain), Some(message), Some(primary_type)) = (domain, message, primary_type) else {
    return Err(Problem::InvalidParams);
  };
  if primary_type == "EIP712Domain" || !types.contains_key(primary_type) {
    return Err(Problem::InvalidParams);
  }
  check_chain_id(domain.get("chainId"), chain_id)?;
  let digest = eip712::hash_typed_data(types, primary_type, domain, message)
    .map_err(|_| Problem::UnhashableTypedData)?;
  let ctx = SchemaContext {
    address,
    chain_id,
    origin,
    now_seconds,
  };
  schemas::match_schema(types, primary_type, domain, message, &ctx).map_err(|p| match p {
    SchemaProblem::Unknown => Problem::UnknownTypedData,
    SchemaProblem::WrongWallet => Problem::WrongWallet,
    SchemaProblem::WrongOrigin => Problem::WrongOrigin,
    SchemaProblem::StatementMismatch => Problem::StatementMismatch,
    SchemaProblem::SafeTxRule => Problem::SafeTxRule,
    SchemaProblem::NetworkRule => Problem::NetworkRule,
    SchemaProblem::MarketRule => Problem::MarketRule,
  })?;
  Ok(digest)
}

/// `0x` and exactly 40 lower-case hex digits.
fn canonical_address(value: &str) -> Option<Address> {
  if value != value.to_ascii_lowercase() {
    return None;
  }
  crypto::parse_address(value)
}

/// The canonical transaction object (contract v2): exactly `TX_KEYS`, all
/// strings in canonical form, `from` = the bound address, `to` present (no
/// contract creation), `data` whole lower-case bytes of at most
/// `transactions::MAX_DATA_BYTES`, `value` a minimal lower-case quantity.
/// Then the allow-list.
fn parse_transaction(
  params: &[Value],
  address: &Address,
  chain_id: u64,
) -> Result<(TxParams, Transaction, Allowed), Problem> {
  let [tx] = params else {
    return Err(Problem::InvalidParams);
  };
  let tx = tx.as_object().ok_or(Problem::InvalidParams)?;
  if tx.len() != TX_KEYS.len() || tx.keys().any(|k| !TX_KEYS.contains(&k.as_str())) {
    return Err(Problem::InvalidParams);
  }
  let field = |key: &str| {
    tx.get(key)
      .and_then(Value::as_str)
      .ok_or(Problem::InvalidParams)
  };
  let (from_text, to_text, data_text, value_text) = (
    field("from")?,
    field("to")?,
    field("data")?,
    field("value")?,
  );
  let digits = data_text.strip_prefix("0x").ok_or(Problem::InvalidParams)?;
  let lower_hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
  if digits.len() % 2 != 0 || !digits.bytes().all(lower_hex) {
    return Err(Problem::InvalidParams);
  }
  if digits.len() / 2 > transactions::MAX_DATA_BYTES {
    return Err(Problem::TooLarge);
  }
  let from = canonical_address(from_text).ok_or(Problem::InvalidParams)?;
  if &from != address {
    return Err(Problem::WrongAddress);
  }
  let to = canonical_address(to_text).ok_or(Problem::InvalidParams)?;
  let value = U256::from_quantity(value_text, true).ok_or(Problem::InvalidParams)?;
  let data = crypto::parse_hex_bytes(data_text).ok_or(Problem::InvalidParams)?;
  let transaction = Transaction {
    chain_id,
    from,
    to,
    data,
    value,
  };
  // A call to Seaport on the market's chain is a trade (market.rs);
  // everything else is for the transaction allow-list.
  let allowed = match market::check_transaction(&transaction) {
    Some(trade) => trade.map_err(|p| match p {
      MarketProblem::Unknown => Problem::UnknownTransaction,
      MarketProblem::Rule => Problem::MarketRule,
    })?,
    None => transactions::check(&transaction).map_err(|p| match p {
      TxProblem::Unknown => Problem::UnknownTransaction,
      TxProblem::RuleFailed => Problem::TransactionRule,
    })?,
  };
  let params = TxParams {
    from: from_text.to_owned(),
    to: to_text.to_owned(),
    data: data_text.to_owned(),
    value: value_text.to_owned(),
  };
  Ok((params, transaction, allowed))
}

/// `parseWalletRequest` for the host's methods, bound to `allowed_chain_ids`
/// and the app origin (`http://localhost:<port>`, which allow-listed
/// messages and typed data must name). The caller still checks that
/// `address` is the signed-in active profile.
pub fn parse_request(
  value: &Value,
  allowed_chain_ids: &[u64],
  origin: &str,
) -> Result<ValidRequest, Problem> {
  let now = SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|d| d.as_secs())
    .unwrap_or(0);
  parse_request_at(value, allowed_chain_ids, origin, now)
}

/// The host supplies the enrolment clock. A page cannot set it in the request.
pub(super) fn parse_request_at(
  value: &Value,
  allowed_chain_ids: &[u64],
  origin: &str,
  now_seconds: u64,
) -> Result<ValidRequest, Problem> {
  let input = value.as_object().ok_or(Problem::InvalidParams)?;
  // Exactly the known keys, before anything else (as the website).
  if input.keys().any(|k| !REQUEST_KEYS.contains(&k.as_str())) {
    return Err(Problem::InvalidParams);
  }
  let method_name = input.get("method").and_then(Value::as_str);
  let method = match method_name {
    Some(PERSONAL_SIGN) => Method::PersonalSign,
    Some(SIGN_TYPED_DATA_V4) => Method::SignTypedDataV4,
    Some(SEND_TRANSACTION) => Method::SendTransaction,
    _ => return Err(Problem::UnsupportedMethod),
  };
  let address_text = input.get("address").and_then(Value::as_str);
  let address = address_text
    .and_then(crypto::parse_address)
    .ok_or(Problem::WrongAddress)?;
  let chain_id = input
    .get("chainId")
    .and_then(safe_integer)
    .and_then(|c| u64::try_from(c).ok())
    .filter(|c| allowed_chain_ids.contains(c))
    .ok_or(Problem::WrongChain)?;
  let params = input
    .get("params")
    .and_then(Value::as_array)
    .ok_or(Problem::InvalidParams)?;
  let raw_context = input.get("context");
  // Context describes a message's payload; typed data and transactions
  // have none.
  if method != Method::PersonalSign && raw_context.is_some() {
    return Err(Problem::InvalidParams);
  }
  let mut context = None;
  let mut transaction = None;
  let mut allowed = None;
  let (digest, params) = match method {
    Method::PersonalSign => (
      parse_personal_sign(params, &address, origin, raw_context, &mut context)?,
      string_params(params)?,
    ),
    Method::SignTypedDataV4 => (
      parse_typed_data(params, &address, chain_id, origin, now_seconds)?,
      string_params(params)?,
    ),
    Method::SendTransaction => {
      let (tx_params, tx, rule) = parse_transaction(params, &address, chain_id)?;
      transaction = Some(tx);
      allowed = Some(rule);
      ([0u8; 32], Params::Transaction([tx_params]))
    }
  };
  let input = RequestInput {
    method: method.name().to_owned(),
    params,
    address: address_text.unwrap_or_default().to_owned(),
    chain_id,
    context,
  };
  // The website's size rule is part of acceptance, so host and browser page
  // agree on every input (the real fragment is checked again when built).
  if !fits_fragment(&input) {
    return Err(Problem::TooLarge);
  }
  let digest = if transaction.is_some() {
    crypto::sha256(&serde_json::to_vec(&input).unwrap_or_default())
  } else {
    digest
  };
  Ok(ValidRequest {
    input,
    method,
    address,
    digest,
    transaction,
    allowed,
  })
}

/// Both signature methods take exactly two string parameters (checked by
/// their parsers).
fn string_params(params: &[Value]) -> Result<Params, Problem> {
  params
    .iter()
    .map(|p| p.as_str().map(str::to_owned))
    .collect::<Option<Vec<_>>>()
    .map(Params::Strings)
    .ok_or(Problem::InvalidParams)
}

/// The link schemes 6529 Desktop builds use.
pub const SCHEMES: [&str; 3] = ["localcore6529", "stagingcore6529", "core6529"];

/// `WalletRequestEnvelope`, in the contract's field order.
#[derive(Debug, Serialize)]
pub struct Envelope<'a> {
  pub v: u64,
  pub id: &'a str,
  pub scheme: &'a str,
  pub origin: &'a str,
  #[serde(rename = "issuedAt")]
  pub issued_at: u64,
  #[serde(rename = "expiresAt")]
  pub expires_at: u64,
  pub request: &'a RequestInput,
}

/// The website's `fitsWalletRequestFragment` (contract change 23:25 UTC):
/// `#w=` + unpadded base64url of the envelope's UTF-8 JSON with every
/// envelope field at its longest + `&s=` + a 132-character signature must be
/// at most 32768 characters. The request is the page's input as received
/// (`method`, `params`, `address`, `chainId` and the optional `context`;
/// all parameters and the context are strings and `chainId` an integer, so
/// re-serializing gives the same bytes as `JSON.stringify`).
pub fn fits_fragment(input: &RequestInput) -> bool {
  const LONGEST_ID: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
  let bytes = encode_envelope(&Envelope {
    v: VERSION,
    id: LONGEST_ID,
    scheme: "stagingcore6529",
    origin: "http://localhost:65535",
    issued_at: 9_999_999_999_999,
    expires_at: 9_999_999_999_999,
    request: input,
  })
  .len();
  bytes > 0 && 3 + (bytes * 4).div_ceil(3) + 3 + 132 <= MAX_ENVELOPE_CHARS
}

/// `encodeWalletRequestEnvelope`: UTF-8 JSON as `JSON.stringify` writes it.
pub fn encode_envelope(envelope: &Envelope<'_>) -> Vec<u8> {
  serde_json::to_vec(envelope).unwrap_or_default()
}

pub fn base64url(bytes: &[u8]) -> String {
  base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// `buildWalletRequestFragment`: `#w=<base64url envelope>&s=<signature>`.
/// Both values use only characters `URLSearchParams` leaves as they are.
pub fn request_fragment(envelope_bytes: &[u8], signature: &str) -> String {
  format!("#w={}&s={}", base64url(envelope_bytes), signature)
}

/// `^[A-Za-z0-9_-]{43}$`: 32 random bytes, base64url.
pub fn is_request_id(id: &str) -> bool {
  id.len() == 43
    && id
      .bytes()
      .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `walletRequestCode`: the first three bytes of SHA-256(id) as `ABC-DEF`.
pub fn request_code(id: &str) -> String {
  let digest = crypto::hex(&crypto::sha256(id.as_bytes())[..3]).to_ascii_uppercase();
  format!("{}-{}", &digest[..3], &digest[3..])
}

/// Why the browser page did not return a signature (`WalletResultFailure`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultFailure {
  Rejected,
  Failed,
  WrongAccount,
  WrongChain,
  Refused,
}

impl ResultFailure {
  fn parse(code: &str) -> Option<Self> {
    Some(match code {
      "rejected" => Self::Rejected,
      "failed" => Self::Failed,
      "wrong-account" => Self::WrongAccount,
      "wrong-chain" => Self::WrongChain,
      "refused" => Self::Refused,
      _ => return None,
    })
  }

  pub fn code(self) -> BridgeCode {
    match self {
      Self::Rejected => BridgeCode::Rejected,
      Self::Failed => BridgeCode::Failed,
      Self::WrongAccount => BridgeCode::WrongAccount,
      Self::WrongChain => BridgeCode::WrongChain,
      Self::Refused => BridgeCode::Refused,
    }
  }
}

/// The parts of a returned result the host checks before it looks for the
/// pending request: object, size, version, id.
pub struct ResultHead<'a> {
  pub id: &'a str,
  obj: &'a Map<String, Value>,
}

/// What a result claims, once the method is known (`parseWalletResult`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultBody {
  /// A 65-byte signature (lower-case hex, as the contract normalizes it).
  Signature(String, [u8; 65]),
  /// `eth_sendTransaction`: the 32-byte transaction hash the wallet reports.
  TransactionHash([u8; 32]),
  Failure(ResultFailure),
}

/// Exactly `v, id, ok, value` (success) or `v, id, ok, code` (failure).
fn has_result_keys(obj: &Map<String, Value>) -> bool {
  let last = match obj.get("ok") {
    Some(Value::Bool(true)) => "value",
    Some(Value::Bool(false)) => "code",
    _ => return false,
  };
  obj.len() == 4 && ["v", "id", "ok", last].iter().all(|k| obj.contains_key(*k))
}

pub fn parse_result_head(value: &Value) -> Option<ResultHead<'_>> {
  let obj = value.as_object()?;
  if !has_result_keys(obj) {
    return None;
  }
  let text = serde_json::to_string(value).ok()?;
  if js_len(&text) > MAX_RESULT_CHARS {
    return None;
  }
  if obj.get("v").and_then(safe_integer) != Some(VERSION as i64) {
    return None;
  }
  let id = obj.get("id")?.as_str()?;
  is_request_id(id).then_some(ResultHead { id, obj })
}

impl ResultHead<'_> {
  /// The rest of `parseWalletResult` for a signature method.
  #[cfg(test)]
  pub fn body(&self) -> Option<ResultBody> {
    self.body_for(Method::PersonalSign)
  }

  /// The rest of `parseWalletResult` for the pending request's method: a
  /// signature for the signature methods, a transaction hash (`0x` and 64
  /// hex digits) for `eth_sendTransaction`.
  pub fn body_for(&self, method: Method) -> Option<ResultBody> {
    match self.obj.get("ok")? {
      Value::Bool(true) if method == Method::SendTransaction => {
        let value = self.obj.get("value")?.as_str()?;
        if value.len() != 66 {
          return None;
        }
        let bytes: [u8; 32] = crypto::parse_hex_bytes(value)?.try_into().ok()?;
        Some(ResultBody::TransactionHash(bytes))
      }
      Value::Bool(true) => {
        let value = self.obj.get("value")?.as_str()?;
        if value.len() != 132 {
          return None;
        }
        let bytes: [u8; 65] = crypto::parse_hex_bytes(value)?.try_into().ok()?;
        Some(ResultBody::Signature(value.to_ascii_lowercase(), bytes))
      }
      Value::Bool(false) => {
        ResultFailure::parse(self.obj.get("code")?.as_str()?).map(ResultBody::Failure)
      }
      _ => None,
    }
  }
}

/// `WalletBridgeFailure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeCode {
  Rejected,
  Failed,
  WrongAccount,
  WrongChain,
  Refused,
  Cancelled,
  Expired,
  Busy,
  Invalid,
  Unsupported,
  NotSignedIn,
  /// The wallet reported a transaction hash the host could not confirm on
  /// chain in time. The transaction may have been sent: never retry blindly.
  Unverified,
}

impl BridgeCode {
  pub fn as_str(self) -> &'static str {
    match self {
      Self::Rejected => "rejected",
      Self::Failed => "failed",
      Self::WrongAccount => "wrong-account",
      Self::WrongChain => "wrong-chain",
      Self::Refused => "refused",
      Self::Cancelled => "cancelled",
      Self::Expired => "expired",
      Self::Busy => "busy",
      Self::Invalid => "invalid",
      Self::Unsupported => "unsupported",
      Self::NotSignedIn => "not-signed-in",
      Self::Unverified => "unverified",
    }
  }
}

/// The host's answer to `window.desktopWallet.request(...)`
/// (`WalletBridgeResponse`). `reason` is an extra, fixed diagnostic word the
/// website may ignore; it never carries request data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeResponse {
  Ok(String),
  Fail {
    code: BridgeCode,
    reason: Option<&'static str>,
  },
  /// A transaction the wallet reports as sent that the host could not
  /// confirm (`unverified`) or found different from the request (`failed` /
  /// `transaction-mismatch`). `transactionHash` is public chain data the
  /// app needs to point the user at; only these answers carry it.
  Unconfirmed {
    code: BridgeCode,
    reason: &'static str,
    transaction_hash: String,
  },
}

impl BridgeResponse {
  pub fn fail(code: BridgeCode, reason: &'static str) -> Self {
    Self::Fail {
      code,
      reason: Some(reason),
    }
  }

  pub fn to_value(&self) -> Value {
    match self {
      Self::Ok(value) => serde_json::json!({ "ok": true, "value": value }),
      Self::Fail { code, reason } => {
        let mut out = serde_json::json!({ "ok": false, "code": code.as_str() });
        if let Some(reason) = reason {
          out["reason"] = Value::from(*reason);
        }
        out
      }
      Self::Unconfirmed {
        code,
        reason,
        transaction_hash,
      } => serde_json::json!({
        "ok": false,
        "code": code.as_str(),
        "reason": reason,
        "transactionHash": transaction_hash,
      }),
    }
  }

  /// For logs: the outcome word only.
  pub fn label(&self) -> &'static str {
    match self {
      Self::Ok(_) => "ok",
      Self::Fail { code, .. } | Self::Unconfirmed { code, .. } => code.as_str(),
    }
  }
}

#[cfg(test)]
mod chain_policy_tests {
  use super::{parse_request, Problem, Value, SEND_TRANSACTION, SIGN_TYPED_DATA_V4};
  use serde_json::json;

  const ORIGIN: &str = "http://localhost:6529";
  const SEPOLIA: u64 = 11_155_111;

  fn accepted_vector(fixtures: &Value, chain: u64) -> &Value {
    fixtures["vectors"]
      .as_array()
      .unwrap()
      .iter()
      .find(|v| v["chainId"] == chain && v["expect"]["ok"] == true)
      .expect("an accepted website request for this chain")
  }

  fn check_chain_policy(input: &Value, chain: u64) {
    assert!(parse_request(input, &[1, SEPOLIA], ORIGIN).is_ok());
    let result = parse_request(input, &[1], ORIGIN);
    if chain == 1 {
      assert!(result.is_ok());
    } else {
      assert_eq!(result.err(), Some(Problem::WrongChain));
    }
  }

  #[test]
  fn transaction_rules_respect_the_host_chain_list() {
    let fixtures: Value =
      serde_json::from_str(include_str!("testdata/website-transactions.json")).unwrap();
    for chain in [1, SEPOLIA] {
      let tx = &accepted_vector(&fixtures, chain)["transaction"];
      let request = json!({
        "method": SEND_TRANSACTION,
        "params": [tx],
        "address": tx["from"],
        "chainId": chain,
      });
      check_chain_policy(&request, chain);
    }
  }

  #[test]
  fn safe_rules_respect_the_host_chain_list() {
    let fixtures: Value =
      serde_json::from_str(include_str!("testdata/website-safetx-vectors.json")).unwrap();
    let vector = accepted_vector(&fixtures, SEPOLIA);
    let request = json!({
      "method": SIGN_TYPED_DATA_V4,
      "params": [fixtures["signer"], vector["payload"]],
      "address": fixtures["signer"],
      "chainId": SEPOLIA,
    });
    check_chain_policy(&request, SEPOLIA);
  }
}
