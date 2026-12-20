// OWNER: wallet-forwarding
//
// `eth_signTypedData_v4`: the typed data the host forwards. An ALLOW-list
// mirroring the website's (lane notes "Contract changes", 2026-11-14 22:40
// UTC; website `lib/desktop/walletRequestDescribe.ts`). A request matches
// when its primary type, its exact domain object and all its struct types
// (except `EIP712Domain`) equal one schema below, its `EIP712Domain` type is
// the one viem derives from that domain, and the schema's field checks pass.
// Seaport orders go to market.rs (the market's exact domain and types only,
// rc.6). Anything else (Permit, Permit2, other Seaport orders, validator
// grants, ...) is refused before the browser opens.
//
// `testdata/website-schemas.json` holds the website's own constants (dumped
// from the website sources); tests.rs checks this table against it.

use serde_json::{json, Map, Value};

use super::crypto::{self, Address};
use super::market::{self, OrderProblem};
use super::network::{self, NetworkProblem};
use super::safe_tx;

pub const DESKTOP_GRANT_ORIGIN: &str = "6529 Desktop";
/// keccak256("6529 Network pre-genesis interim 1"): the E2EE and app-grant salt.
pub const GRANT_SALT: &str = "0x4887f15a22b96f574a9f835b87e01e293dc7587acbfc13b5f224b89cd2d8c8aa";
/// The server grants 180 days and accepts at most 181.
const MAX_GRANT_LIFETIME_SECONDS: u64 = 181 * 86_400;
/// The post-quantum enrolment of encrypted chats (`PqEnrolment`, D258(b)):
/// the exact statement the website's `lib/e2ee/pq/records.ts` signs.
pub const PQ_STATEMENT: &str = "Protect my 6529 encrypted chats with post-quantum keys. From now on a new device joins my chats only when one of my devices, or my recovery code, approves it.";
/// SLH-DSA-SHAKE-128s, the enrolled keys' type (P67 section 5).
const PQ_KEY_TYPE: u64 = 8;
/// `String(8)` in JavaScript: the only text form the website accepts.
const PQ_KEY_TYPE_TEXT: &str = "8";
/// The API checks this interval again when it receives the enrolment.
const PQ_ENROLMENT_MAX_AGE_SECONDS: u64 = 86_400;
const PQ_MAX_FUTURE_SKEW_SECONDS: u64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaProblem {
  /// No schema matches.
  Unknown,
  /// The grant or submission names another wallet than the request.
  WrongWallet,
  /// The grant or submission names another origin than the app.
  WrongOrigin,
  /// The statement or terms do not match the signed fields.
  StatementMismatch,
  /// A SafeTx for a pinned Safe that the SafeTx rules refuse.
  SafeTxRule,
  /// A 6529 Network operation on the list whose header or body the network
  /// rules refuse (network.rs).
  NetworkRule,
  /// A Seaport order (listing or offer) that the market rules refuse
  /// (market.rs).
  MarketRule,
}

pub struct SchemaContext<'a> {
  pub address: &'a Address,
  pub chain_id: u64,
  /// `http://localhost:<port>`.
  pub origin: &'a str,
  /// Unix seconds for chat enrolment. Zero means the host clock failed.
  pub now_seconds: u64,
}

fn field(name: &str, ty: &str) -> Value {
  json!({ "name": name, "type": ty })
}

fn grant_types(v2: bool) -> Value {
  let suites = if v2 {
    field("ciphersuites", "uint16[]")
  } else {
    field("ciphersuite", "uint16")
  };
  json!({ "MlsDeviceGrant": [
    field("statement", "string"),
    field("wallet", "address"),
    field("deviceKey", "bytes32"),
    suites,
    field("issuedAt", "uint64"),
    field("expiresAt", "uint64"),
    field("origin", "string"),
  ]})
}

fn app_grant_types(v2: bool) -> Value {
  let suites = if v2 {
    field("ciphersuites", "uint16[]")
  } else {
    field("ciphersuite", "uint16")
  };
  json!({ "DeviceGrant": [
    field("statement", "string"),
    field("wallet", "address"),
    field("deviceKey", "bytes32"),
    field("scopes", "string"),
    field("mlsDeviceKey", "bytes32"),
    suites,
    field("issuedAt", "uint64"),
    field("expiresAt", "uint64"),
    field("origin", "string"),
  ]})
}

fn memes_types() -> Value {
  json!({
    "MemeCardSubmission": [
      field("Action", "string"),
      field("Artwork", "string"),
      field("Destination", "string"),
      field("Agreement", "string"),
      field("Notice", "string"),
      field("ExpiresAt", "string"),
      field("Verification", "SubmissionVerification"),
    ],
    "SubmissionVerification": [
      field("Wallet", "address"),
      field("WaveId", "string"),
      field("Audience", "string"),
      field("Origin", "string"),
      field("IssuedAt", "string"),
      field("Nonce", "string"),
      field("PayloadHash", "bytes32"),
      field("TermsHash", "bytes32"),
    ],
  })
}

fn profile_cms_types() -> Value {
  let names = [
    ("action", "string"),
    ("profileId", "string"),
    ("handle", "string"),
    ("packageId", "string"),
    ("version", "uint256"),
    ("draftId", "string"),
    ("payloadHash", "string"),
    ("packageHash", "string"),
    ("primaryPath", "string"),
    ("storageProvider", "string"),
    ("storageUri", "string"),
    ("storageContentHash", "string"),
    ("deadline", "uint256"),
  ];
  json!({ "ProfileCmsPublish": names.iter().map(|(n, t)| field(n, t)).collect::<Vec<_>>() })
}

/// One allow-listed schema: primary type, exact domain, struct types.
pub struct Schema {
  pub name: &'static str,
  pub primary_type: &'static str,
  pub domain: Value,
  pub types: Value,
  pub check: fn(&Map<String, Value>, &SchemaContext<'_>) -> Result<(), SchemaProblem>,
  /// For a SafeTx schema: the pinned Safe whose domain this is.
  pub safe_pin: Option<&'static safe_tx::Pin>,
}

/// `PqEnrolment`'s fields, in the website's order.
fn pq_enrolment_types() -> Value {
  json!({ "PqEnrolment": [
    field("statement", "string"),
    field("wallet", "address"),
    field("profile", "string"),
    field("keyType", "uint8"),
    field("rootKeyHash", "bytes32"),
    field("controlKeyHash", "bytes32"),
    field("previousRootKeyHash", "bytes32"),
    field("deviceSet", "bytes32"),
    field("nonce", "bytes32"),
    field("issuedAt", "uint64"),
  ]})
}

/// THE typed-data allow-list for v1. `chain_id` fills the Profile CMS domain.
/// SafeTx schemas: one per pinned Safe (safe_tx.rs).
pub fn allowed_schemas(chain_id: u64) -> Vec<Schema> {
  let mut schemas = base_schemas(chain_id);
  schemas.extend(safe_tx::PINS.iter().map(|pin| Schema {
    name: "safe-tx",
    primary_type: "SafeTx",
    domain: json!({ "chainId": pin.chain_id, "verifyingContract": pin.safe }),
    types: safe_tx::types(),
    check: |_, _| Ok(()),
    safe_pin: Some(pin),
  }));
  schemas
}

fn base_schemas(chain_id: u64) -> Vec<Schema> {
  let grant_domain =
    |v: &str| json!({ "name": "6529 Encrypted Messages", "version": v, "salt": GRANT_SALT });
  let app_domain =
    |v: &str| json!({ "name": "6529 Device Grant", "version": v, "salt": GRANT_SALT });
  vec![
    Schema {
      name: "encrypted-messages-grant-v1",
      primary_type: "MlsDeviceGrant",
      domain: grant_domain("1"),
      types: grant_types(false),
      check: check_e2ee_grant,
      safe_pin: None,
    },
    Schema {
      name: "encrypted-messages-grant-v2",
      primary_type: "MlsDeviceGrant",
      domain: grant_domain("2"),
      types: grant_types(true),
      check: check_e2ee_grant,
      safe_pin: None,
    },
    Schema {
      name: "signed-messages-grant-v1",
      primary_type: "DeviceGrant",
      domain: app_domain("1"),
      types: app_grant_types(false),
      check: check_app_grant,
      safe_pin: None,
    },
    Schema {
      name: "signed-messages-grant-v2",
      primary_type: "DeviceGrant",
      domain: app_domain("2"),
      types: app_grant_types(true),
      check: check_app_grant,
      safe_pin: None,
    },
    Schema {
      name: "memes-submission",
      primary_type: "MemeCardSubmission",
      domain: json!({ "name": "The Memes", "version": "1", "chainId": 1 }),
      types: memes_types(),
      check: check_memes_submission,
      safe_pin: None,
    },
    Schema {
      name: "profile-site-publish",
      primary_type: "ProfileCmsPublish",
      domain: json!({ "name": "6529 Profile CMS", "version": "1", "chainId": chain_id }),
      types: profile_cms_types(),
      check: |_, _| Ok(()),
      safe_pin: None,
    },
    // The 6529 Network's name under the pre-genesis salt: not a network
    // operation (match_schema keeps it out of the network table).
    Schema {
      name: "pq-enrolment",
      primary_type: "PqEnrolment",
      domain: json!({ "name": network::DOMAIN_NAME, "version": "1", "salt": GRANT_SALT }),
      types: pq_enrolment_types(),
      check: check_pq_enrolment,
      safe_pin: None,
    },
  ]
}

/// viem's `getTypesForEIP712Domain`: the fields present in the domain, in
/// the order name, version, chainId, verifyingContract, salt.
pub fn domain_type(domain: &Map<String, Value>) -> Value {
  let order = [
    ("name", "string"),
    ("version", "string"),
    ("chainId", "uint256"),
    ("verifyingContract", "address"),
    ("salt", "bytes32"),
  ];
  Value::Array(
    order
      .iter()
      .filter(|(n, _)| domain.contains_key(*n))
      .map(|(n, t)| field(n, t))
      .collect(),
  )
}

/// Which schema the typed data is, or why it is refused.
pub fn match_schema(
  types: &Map<String, Value>,
  primary_type: &str,
  domain: &Map<String, Value>,
  message: &Map<String, Value>,
  ctx: &SchemaContext<'_>,
) -> Result<&'static str, SchemaProblem> {
  let mut rest = types.clone();
  if let Some(domain_fields) = rest.remove("EIP712Domain") {
    if domain_fields != domain_type(domain) {
      return Err(SchemaProblem::Unknown);
    }
  }
  let rest = Value::Object(rest);
  let domain_value = Value::Object(domain.clone());
  // The 6529 Network domain: exactly this build's network and an operation
  // on network.rs's list; nothing else in that domain is forwarded.
  // The pre-genesis salt is not a network: it goes to the allow-list below,
  // where only `PqEnrolment` matches.
  let pre_genesis = domain.get("salt").and_then(Value::as_str) == Some(GRANT_SALT);
  if domain.get("name").and_then(Value::as_str) == Some(network::DOMAIN_NAME) && !pre_genesis {
    let known = network::types(primary_type).is_some_and(|types| types == rest);
    if !known || domain_value != network::domain() {
      return Err(SchemaProblem::Unknown);
    }
    network::check(primary_type, message, ctx.address).map_err(|p| match p {
      NetworkProblem::WrongWallet => SchemaProblem::WrongWallet,
      NetworkProblem::Rule => SchemaProblem::NetworkRule,
    })?;
    return Ok("6529-network");
  }
  // A Seaport order: exactly the market's domain and types, then the
  // market rules (market.rs); nothing else named "Seaport" is forwarded.
  if primary_type == "OrderComponents"
    && domain_value == market::order_domain()
    && rest == market::order_type_set()
  {
    let order = market::check_order(message, ctx.address).map_err(|p| match p {
      OrderProblem::WrongWallet => SchemaProblem::WrongWallet,
      OrderProblem::Rule => SchemaProblem::MarketRule,
    })?;
    return Ok(if order.action == "list" {
      "market-list"
    } else {
      "market-offer"
    });
  }
  for schema in allowed_schemas(ctx.chain_id) {
    if schema.primary_type == primary_type && schema.domain == domain_value && schema.types == rest
    {
      if let Some(pin) = schema.safe_pin {
        safe_tx::check(pin, message).map_err(|_| SchemaProblem::SafeTxRule)?;
      }
      (schema.check)(message, ctx)?;
      return Ok(schema.name);
    }
  }
  Err(SchemaProblem::Unknown)
}

fn same_wallet(value: Option<&Value>, address: &Address) -> bool {
  value
    .and_then(Value::as_str)
    .and_then(crypto::parse_address)
    .is_some_and(|a| &a == address)
}

/// A uint64 as the wallet's JSON carries it: a decimal string or a number.
fn seconds(value: Option<&Value>) -> Option<u64> {
  match value? {
    Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => s.parse().ok(),
    Value::Number(n) => n.as_u64(),
    _ => None,
  }
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
  let z = z + 719_468;
  let era = z.div_euclid(146_097);
  let doe = z - era * 146_097;
  let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
  let y = yoe + era * 400;
  let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
  let mp = (5 * doy + 2) / 153;
  let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
  let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
  (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `getDeviceKeyFingerprint` / the grant statements' short key: lower case,
/// without `0x`, the first and last 8 characters (JavaScript `slice(0, 8)`
/// and `slice(-8)`, so short input repeats rather than fails).
fn fingerprint(key: &str) -> String {
  let lower = key.to_lowercase();
  let body: Vec<char> = lower.strip_prefix("0x").unwrap_or(&lower).chars().collect();
  let head: String = body.iter().take(8).collect();
  let tail: String = body[body.len().saturating_sub(8)..].iter().collect();
  format!("{head}...{tail}")
}

/// JavaScript `Date` covers +-8.64e15 ms; beyond it the website renders
/// "NaN", which no real statement contains.
const MAX_DATE_SECONDS: u64 = 8_640_000_000_000;

/// `renderGrantStatement(deviceKey, expiresAt)` (website `lib/e2ee/grant.ts`).
pub fn render_grant_statement(device_key: &str, expires_at: u64) -> String {
  let secs = expires_at.min(MAX_DATE_SECONDS) as i64;
  let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
  let rem = secs.rem_euclid(86_400);
  let when = format!(
    "{y:04}-{m:02}-{d:02} {:02}:{:02}",
    rem / 3600,
    (rem % 3600) / 60
  );
  format!(
    "Let this device send and read end-to-end encrypted messages as you until {when} UTC \
     (device key {}). 6529 cannot read these messages. This signature cannot move funds, \
     change your handle or act as an admin, and it does not create a blockchain transaction or \
     cost gas.",
    fingerprint(device_key)
  )
}

const MONTHS: [&str; 12] = [
  "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `formatGrantExpiryDate`: `14 Jul 2027` (UTC, day without padding).
fn format_expiry_date(expires_at: u64) -> String {
  let (y, m, d) = civil_from_days((expires_at.min(MAX_DATE_SECONDS) / 86_400) as i64);
  format!("{d} {} {y}", MONTHS[(m as usize).saturating_sub(1) % 12])
}

/// `describeDeviceScopes`: nouns joined as an English list.
fn describe_scopes(scopes: &[&str]) -> String {
  let nouns: Vec<&str> = scopes
    .iter()
    .map(|s| match *s {
      "post" => "posts",
      "edit" => "edits",
      "delete" => "deletes",
      "react" => "reactions",
      "vote" => "votes",
      other => other,
    })
    .collect();
  match nouns.split_last() {
    None => String::new(),
    Some((last, [])) => (*last).to_owned(),
    Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
  }
}

/// `renderAppGrantStatementDraft1` (website `lib/device-signing/app-grant.ts`).
pub fn render_app_grant_statement(
  device_key: &str,
  scopes: &[&str],
  mls_key: Option<&str>,
  expires_at: u64,
) -> String {
  let keys = match mls_key {
    None => format!("(Device key {})", fingerprint(device_key)),
    Some(mls) => format!(
      "(Device key {}, encrypted messages key {})",
      fingerprint(device_key),
      fingerprint(mls)
    ),
  };
  let mls_sentence = if mls_key.is_some() {
    "It will also encrypt (send) and decrypt (read) your end-to-end encrypted messages, \
     which 6529.io cannot read. "
  } else {
    ""
  };
  format!(
    "Turn on signed messages on this device until {}. This device will sign your {} so anyone \
     can verify they came from your wallet. {mls_sentence}It can't move funds, change your \
     handle, add devices or act as an admin. No transaction, no gas, no token approvals. {keys}",
    format_expiry_date(expires_at),
    describe_scopes(scopes)
  )
}

fn check_grant_identity(
  message: &Map<String, Value>,
  ctx: &SchemaContext<'_>,
) -> Result<(), SchemaProblem> {
  if !same_wallet(message.get("wallet"), ctx.address) {
    return Err(SchemaProblem::WrongWallet);
  }
  if message.get("origin").and_then(Value::as_str) != Some(DESKTOP_GRANT_ORIGIN) {
    return Err(SchemaProblem::WrongOrigin);
  }
  Ok(())
}

fn check_e2ee_grant(
  message: &Map<String, Value>,
  ctx: &SchemaContext<'_>,
) -> Result<(), SchemaProblem> {
  check_grant_identity(message, ctx)?;
  let statement = message.get("statement").and_then(Value::as_str);
  let device_key = message.get("deviceKey").and_then(Value::as_str);
  let expires_at = seconds(message.get("expiresAt")).filter(|v| *v <= 9_007_199_254_740_991);
  match (statement, device_key, expires_at) {
    (Some(s), Some(k), Some(e)) if render_grant_statement(k, e) == s => Ok(()),
    _ => Err(SchemaProblem::StatementMismatch),
  }
}

const ZERO_HASH: &str = "0x0000000000000000000000000000000000000000000000000000000000000000";

/// viem sends decimal text for uint64. Also accept an integer number.
fn fresh_enrolment(value: Option<&Value>, now: u64) -> bool {
  let Some(issued) = seconds(value) else {
    return false;
  };
  now > 0
    && issued > 0
    && !value
      .and_then(Value::as_str)
      .is_some_and(|v| v.starts_with('0'))
    && issued >= now.saturating_sub(PQ_ENROLMENT_MAX_AGE_SECONDS)
    && issued <= now.saturating_add(PQ_MAX_FUTURE_SKEW_SECONDS)
}

/// `PqEnrolment` (D258(b)), as the website's `describePqEnrolment` checks it:
/// the connected wallet, the exact statement, then key type 8, two different
/// nonzero key hashes, no previous root, a fresh issue time, a bytes32
/// device set and a nonzero bytes32 nonce.
fn check_pq_enrolment(
  message: &Map<String, Value>,
  ctx: &SchemaContext<'_>,
) -> Result<(), SchemaProblem> {
  if !same_wallet(message.get("wallet"), ctx.address) {
    return Err(SchemaProblem::WrongWallet);
  }
  if message.get("statement").and_then(Value::as_str) != Some(PQ_STATEMENT) {
    return Err(SchemaProblem::StatementMismatch);
  }
  let text = |k: &str| message.get(k).and_then(Value::as_str);
  let nonzero_bytes32 = |k: &str| text(k).is_some_and(|v| is_key(v) && v != ZERO_HASH);
  // The website compares `String(keyType)` with "8": the number 8 or exactly
  // the text "8", never "08". (A fractional number never gets here: the
  // EIP-712 encoder refuses it as unhashable.)
  let key_type_ok = match message.get("keyType") {
    Some(Value::Number(n)) => n.as_u64() == Some(PQ_KEY_TYPE),
    Some(Value::String(s)) => s.as_str() == PQ_KEY_TYPE_TEXT,
    _ => false,
  };
  let ok = text("profile").is_some_and(|p| !p.is_empty())
    && fresh_enrolment(message.get("issuedAt"), ctx.now_seconds)
    && key_type_ok
    && nonzero_bytes32("rootKeyHash")
    && nonzero_bytes32("controlKeyHash")
    && text("rootKeyHash") != text("controlKeyHash")
    && text("previousRootKeyHash") == Some(ZERO_HASH)
    && text("deviceSet").is_some_and(is_key)
    && nonzero_bytes32("nonce");
  if ok {
    Ok(())
  } else {
    Err(SchemaProblem::Unknown)
  }
}
const SCOPE_ORDER: [&str; 5] = ["post", "edit", "delete", "react", "vote"];

/// `0x` and 64 lower-case hex digits (the website's `KEY_PATTERN`).
fn is_key(value: &str) -> bool {
  value.len() == 66
    && value.starts_with("0x")
    && value[2..]
      .bytes()
      .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `areCanonicalDeviceScopes`: canonical order, no duplicates, has "post".
fn canonical_scopes(scopes: &[&str]) -> bool {
  let mut previous: Option<usize> = None;
  for scope in scopes {
    let Some(index) = SCOPE_ORDER.iter().position(|s| s == scope) else {
      return false;
    };
    if previous.is_some_and(|p| index <= p) {
      return false;
    }
    previous = Some(index);
  }
  scopes.contains(&"post")
}

/// An integer 1..=65535 (the website's `isUint16`).
fn uint16(value: &Value) -> Option<u64> {
  value.as_u64().filter(|v| (1..=0xffff).contains(v))
}

/// Signed-messages grant: the website's `parseAppGrantMessage` on the
/// signed fields: well-formed keys and suites, canonical scopes, a printable
/// origin, a minute-aligned expiry within 181 days of issue, and a statement
/// that is exactly the one rendered from those fields.
fn check_app_grant(
  message: &Map<String, Value>,
  ctx: &SchemaContext<'_>,
) -> Result<(), SchemaProblem> {
  check_grant_identity(message, ctx)?;
  let mismatch = Err(SchemaProblem::StatementMismatch);
  let text = |k: &str| message.get(k).and_then(Value::as_str);
  let (Some(statement), Some(device_key), Some(scopes), Some(mls_key), Some(origin)) = (
    text("statement"),
    text("deviceKey"),
    text("scopes"),
    text("mlsDeviceKey"),
    text("origin"),
  ) else {
    return mismatch;
  };
  let safe = |v: u64| v > 0 && v <= 9_007_199_254_740_991;
  let (Some(issued), Some(expires)) = (
    seconds(message.get("issuedAt")).filter(|v| safe(*v)),
    seconds(message.get("expiresAt")).filter(|v| safe(*v)),
  ) else {
    return mismatch;
  };
  // v1 signs `ciphersuite` (0: no key), v2 `ciphersuites` ([]: no key).
  let (v2, suites): (bool, Vec<&Value>) =
    match (message.get("ciphersuite"), message.get("ciphersuites")) {
      (Some(Value::Number(n)), None) if n.as_u64() == Some(0) => (false, Vec::new()),
      (Some(one @ Value::Number(_)), None) => (false, vec![one]),
      (None, Some(Value::Array(list))) => (true, list.iter().collect()),
      _ => return mismatch,
    };
  if !is_key(device_key) {
    return mismatch;
  }
  let without_mls = mls_key == ZERO_HASH && suites.is_empty();
  if !without_mls {
    let numbers: Option<Vec<u64>> = suites.iter().map(|v| uint16(v)).collect();
    let canonical = numbers.as_ref().is_some_and(|n| {
      !n.is_empty()
        && if v2 {
          n.len() <= 4 && n.windows(2).all(|w| w[0] < w[1])
        } else {
          n.len() == 1
        }
    });
    if !is_key(mls_key) || mls_key == ZERO_HASH || mls_key == device_key || !canonical {
      return mismatch;
    }
  }
  let scope_list: Vec<&str> = scopes.split(',').collect();
  let terms = canonical_scopes(&scope_list)
    && origin.len() <= 64
    && !origin.is_empty()
    && origin.bytes().all(|b| (0x20..=0x7e).contains(&b))
    && expires % 60 == 0
    && expires > issued
    && expires - issued <= MAX_GRANT_LIFETIME_SECONDS
    && expires <= MAX_DATE_SECONDS;
  let rendered = render_app_grant_statement(
    device_key,
    &scope_list,
    (!without_mls).then_some(mls_key),
    expires,
  );
  if terms && rendered == statement {
    Ok(())
  } else {
    mismatch
  }
}

fn check_memes_submission(
  message: &Map<String, Value>,
  ctx: &SchemaContext<'_>,
) -> Result<(), SchemaProblem> {
  let verification = message.get("Verification").and_then(Value::as_object);
  let Some(verification) = verification.filter(|v| same_wallet(v.get("Wallet"), ctx.address))
  else {
    return Err(SchemaProblem::WrongWallet);
  };
  if verification.get("Origin").and_then(Value::as_str) != Some(ctx.origin) {
    return Err(SchemaProblem::WrongOrigin);
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn salt_is_the_keccak_of_its_phrase() {
    assert_eq!(
      format!(
        "0x{}",
        crypto::hex(&crypto::keccak256(b"6529 Network pre-genesis interim 1"))
      ),
      GRANT_SALT
    );
  }

  #[test]
  fn grant_statement_dates() {
    assert_eq!(format_expiry_date(1_815_552_000), "14 Jul 2027");
    assert_eq!(describe_scopes(&["post"]), "posts");
    assert_eq!(
      describe_scopes(&["post", "edit", "react"]),
      "posts, edits and reactions"
    );
    assert_eq!(fingerprint("0xABCDEF0123456789aa"), "abcdef01...456789aa");
    assert_eq!(fingerprint("0x12"), "12...12");
    assert_eq!(fingerprint("é"), "é...é");
    let s = render_grant_statement(&format!("0x{}", "22".repeat(32)), 1_815_552_000);
    assert!(
      s.contains("until 2027-07-14 08:00 UTC (device key 22222222...22222222)"),
      "{s}"
    );
    assert_eq!(civil_from_days(0), (1970, 1, 1));
    assert_eq!(civil_from_days(19_782), (2024, 2, 29));
  }
}
