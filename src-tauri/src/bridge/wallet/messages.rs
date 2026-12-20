// OWNER: wallet-forwarding
//
// `personal_sign`: what the host forwards. An ALLOW-list, mirroring the
// website's (lane notes "Contract changes", 2026-11-14 22:40 UTC; website
// `lib/desktop/walletRequestDescribe.ts`): a message is forwarded only if it
// is readable text and exactly one of the formats in `MESSAGE_FORMATS`.
// Everything else is refused before the browser opens, so nothing that could
// start a session (a login challenge in any format the backend accepts) can
// be signed through forwarding.
//
// Order of checks: valid UTF-8, then the login-like shapes (named, so logs
// and tests can tell them apart), then the readable-text rule, then the
// allow-list. If a format is ambiguous it is not on the list.

use serde_json::Value;

use super::crypto::{self, Address};
use super::network;

/// What a `personal_sign` message is, for the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageVerdict {
  /// One of `MESSAGE_FORMATS` (its name).
  Allowed(&'static str),
  /// Not valid UTF-8, or invisible / control characters, BOM, CR,
  /// leading or trailing spaces.
  Unreadable,
  /// Could be a login: a 6529 sign-in challenge, SIWE (EIP-4361), any
  /// `Action: login`, the legacy `/auth/nonce` text, a bare nonce or UUID.
  SignIn,
  /// Readable, not a login, but not on the allow-list.
  Unlisted,
}

/// What a message is checked against besides its own text.
pub struct MessageContext<'a> {
  /// The request's signer.
  pub address: &'a Address,
  /// `http://localhost:<port>`.
  pub origin: &'a str,
}

type FormatCheck = fn(&str, &MessageContext<'_>) -> bool;

/// THE allow-list: the only `personal_sign` formats forwarded in v1.
/// M1 and M2 of the website's list and the fee drip; anything else uses
/// "Continue in your browser" on the website.
pub const MESSAGE_FORMATS: &[(&str, FormatCheck)] = &[
  // M1: structured drop signature (`buildDropSignatureMessage`).
  ("structured-drop-v2", is_structured_drop),
  // M2: decision signature (`buildCompetitionSignatureMessage`).
  ("decision-v1", is_decision_signature),
  // The 6529 Network fee drip (`dripMessage`): this exact text for the
  // request's wallet, lower case.
  ("network-drip", is_network_drip),
];

fn is_network_drip(text: &str, ctx: &MessageContext<'_>) -> bool {
  text
    .strip_prefix(network::DRIP_PREFIX)
    .is_some_and(|wallet| wallet == format!("0x{}", crypto::hex(ctx.address)))
}

pub fn classify(bytes: &[u8], ctx: &MessageContext<'_>) -> MessageVerdict {
  let Ok(text) = std::str::from_utf8(bytes) else {
    return MessageVerdict::Unreadable;
  };
  if looks_like_login(text) {
    return MessageVerdict::SignIn;
  }
  if !is_readable(text) {
    return MessageVerdict::Unreadable;
  }
  for (name, check) in MESSAGE_FORMATS {
    if check(text, ctx) {
      return MessageVerdict::Allowed(name);
    }
  }
  MessageVerdict::Unlisted
}

// ---------------------------------------------------------------------------
// Login-like shapes, refused by name (defence in depth: none of them can
// match the allow-list either).

const SIWE_HEADER: &str = " wants you to sign in with your ethereum account";
const LEGACY_NONCE_MARKERS: [&str; 3] = [
  "seize the memes of production",
  "nonce (unique identifier)",
  "confirm ownership of this address",
];

fn looks_like_login(text: &str) -> bool {
  let lower = text.to_lowercase();
  let lines: Vec<&str> = lower.split('\n').map(|l| l.trim()).collect();
  let first = lines.iter().find(|l| !l.is_empty()).copied().unwrap_or("");
  first == "6529 authentication"
    || lines.contains(&"6529 authentication")
    || lower.contains(SIWE_HEADER)
    || lines.iter().any(|l| is_login_action_line(l))
    || LEGACY_NONCE_MARKERS.iter().any(|m| lower.contains(m))
    || is_nonce_like(text.trim())
    || lower.contains("\"action\":\"login\"")
}

/// `Action: login` with any spacing or case.
fn is_login_action_line(line: &str) -> bool {
  line
    .strip_prefix("action")
    .map(str::trim_start)
    .and_then(|r| r.strip_prefix(':'))
    .is_some_and(|v| v.trim() == "login")
}

/// A message that is only a token (a UUID, a hex or base64 nonce): what
/// `/auth/nonce?short_nonce=true` returns.
fn is_nonce_like(text: &str) -> bool {
  (6..=256).contains(&text.len())
    && text
      .bytes()
      .all(|b| b.is_ascii_alphanumeric() || b"-_.:+/=".contains(&b))
}

// ---------------------------------------------------------------------------
// readWalletMessageText (website contract, 2026-11-14 22:55 UTC): strict
// UTF-8 that keeps a leading BOM (and so refuses it); no invisible code
// point anywhere; no blank text, no whitespace at the start or end of the
// message, no line ending in whitespace. Two different byte strings can then
// never give the same preview.

/// Unicode general category Cf (format), Unicode 16.
const FORMAT_RANGES: &[(u32, u32)] = &[
  (0x00ad, 0x00ad),
  (0x0600, 0x0605),
  (0x061c, 0x061c),
  (0x06dd, 0x06dd),
  (0x070f, 0x070f),
  (0x0890, 0x0891),
  (0x08e2, 0x08e2),
  (0x180e, 0x180e),
  (0x200b, 0x200f),
  (0x202a, 0x202e),
  (0x2060, 0x2064),
  (0x2066, 0x206f),
  (0xfeff, 0xfeff),
  (0xfff9, 0xfffb),
  (0x110bd, 0x110bd),
  (0x110cd, 0x110cd),
  (0x13430, 0x1343f),
  (0x1bca0, 0x1bca3),
  (0x1d173, 0x1d17a),
  (0xe0001, 0xe0001),
  (0xe0020, 0xe007f),
];

/// The website's extra list: non-ASCII spaces, the combining grapheme
/// joiner, Hangul and Braille blanks, Mongolian and other variation
/// selectors.
const EXTRA_INVISIBLE_RANGES: &[(u32, u32)] = &[
  (0x00a0, 0x00a0),
  (0x034f, 0x034f),
  (0x115f, 0x1160),
  (0x1680, 0x1680),
  (0x180b, 0x180f),
  (0x2000, 0x200a),
  (0x202f, 0x202f),
  (0x205f, 0x205f),
  (0x2800, 0x2800),
  (0x3000, 0x3000),
  (0x3164, 0x3164),
  (0xfe00, 0xfe0f),
  (0xffa0, 0xffa0),
  (0xe0100, 0xe01ef),
];

/// The website's `isInvisible` for code points other than LF (the only line
/// break allowed; lines are split on it first): categories Cc (incl. tab and
/// CR), Cf, Co (private use), Zl, Zp (Cs cannot occur in Rust text), plus
/// `EXTRA_INVISIBLE_RANGES`.
pub fn is_invisible(c: char) -> bool {
  let c = c as u32;
  let within = |ranges: &[(u32, u32)]| ranges.iter().any(|(lo, hi)| (*lo..=*hi).contains(&c));
  (c != 0x0a && (c < 0x20 || (0x7f..=0x9f).contains(&c)))
    || within(FORMAT_RANGES)
    || (0xe000..=0xf8ff).contains(&c)
    || (0xf0000..=0xffffd).contains(&c)
    || (0x100000..=0x10fffd).contains(&c)
    || c == 0x2028
    || c == 0x2029
    || within(EXTRA_INVISIBLE_RANGES)
}

/// The website's `isShowableText`.
pub fn is_readable(text: &str) -> bool {
  !text.trim().is_empty()
    && text.trim() == text
    && text
      .split('\n')
      .all(|line| line.trim_end() == line && !line.chars().any(is_invisible))
}

// ---------------------------------------------------------------------------
// Shared value rules

/// `^[a-z0-9.-]+(:[0-9]{1,5})?$`
fn is_host(value: &str) -> bool {
  let (name, port) = match value.split_once(':') {
    Some((name, port)) => (name, Some(port)),
    None => (value, None),
  };
  !name.is_empty()
    && name
      .bytes()
      .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
    && port.is_none_or(|p| (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
}

/// UUID v4, lower case.
fn is_uuid_v4(value: &str) -> bool {
  let b = value.as_bytes();
  let hex = |c: &u8| c.is_ascii_digit() || (b'a'..=b'f').contains(c);
  b.len() == 36
    && [8, 13, 18, 23].iter().all(|&i| b[i] == b'-')
    && b[14] == b'4'
    && matches!(b[19], b'8' | b'9' | b'a' | b'b')
    && b
      .iter()
      .enumerate()
      .all(|(i, c)| [8, 13, 18, 23].contains(&i) || hex(c))
}

/// 64 lower-case hex digits, no `0x`.
fn is_sha256_hex(value: &str) -> bool {
  value.len() == 64
    && value
      .bytes()
      .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
  let y = if m <= 2 { y - 1 } else { y };
  let era = y.div_euclid(400);
  let yoe = y - era * 400;
  let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
  let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
  era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DDTHH:MM:SS.sssZ` (what `Date.toISOString` writes) as Unix ms.
fn parse_iso_ms(value: &str) -> Option<i64> {
  let b = value.as_bytes();
  if b.len() != 24
    || b[4] != b'-'
    || b[7] != b'-'
    || b[10] != b'T'
    || b[13] != b':'
    || b[16] != b':'
    || b[19] != b'.'
    || b[23] != b'Z'
  {
    return None;
  }
  let num = |r: std::ops::Range<usize>| -> Option<i64> {
    let s = value.get(r)?;
    s.bytes()
      .all(|c| c.is_ascii_digit())
      .then(|| s.parse().ok())?
  };
  let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
  let (h, mi, s, ms) = (num(11..13)?, num(14..16)?, num(17..19)?, num(20..23)?);
  let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
  let month_days = [
    31,
    if leap { 29 } else { 28 },
    31,
    30,
    31,
    30,
    31,
    31,
    30,
    31,
    30,
    31,
  ];
  if !(1..=12).contains(&mo)
    || d < 1
    || d > month_days[(mo - 1) as usize]
    || h > 23
    || mi > 59
    || s > 59
  {
    return None;
  }
  Some(((days_from_civil(y, mo, d) * 24 + h) * 60 + mi) * 60_000 + s * 1000 + ms)
}

// ---------------------------------------------------------------------------
// M1: structured drop signature

const M1_LINES: [&str; 13] = [
  "6529 Action",
  "Version",
  "Audience",
  "Domain",
  "Client Origin",
  "Wallet",
  "Chain ID",
  "Issued At",
  "Expiration Time",
  "Nonce",
  "Action",
  "Payload Hash",
  "Purpose",
];

fn is_structured_drop(text: &str, ctx: &MessageContext<'_>) -> bool {
  let lines: Vec<&str> = text.split('\n').collect();
  if lines.len() != M1_LINES.len() || lines[0] != M1_LINES[0] {
    return false;
  }
  let mut values = Vec::with_capacity(12);
  for (line, key) in lines[1..].iter().zip(&M1_LINES[1..]) {
    let Some(value) = line.strip_prefix(key).and_then(|r| r.strip_prefix(": ")) else {
      return false;
    };
    values.push(value);
  }
  let [version, audience, domain, client_origin, wallet, chain, issued, expires, nonce, action, payload_hash, purpose] =
    values[..]
  else {
    return false;
  };
  let host = ctx.origin.strip_prefix("http://").unwrap_or("");
  let times = parse_iso_ms(issued).zip(parse_iso_ms(expires));
  version == "2"
    && is_host(audience)
    && !host.is_empty()
    && domain == host
    && client_origin == ctx.origin
    && crypto::parse_address(wallet).is_some_and(|a| &a == ctx.address)
    && chain == "1"
    && times.is_some_and(|(i, e)| e - i == WALLET_MESSAGE_TTL_MS as i64)
    && is_uuid_v4(nonce)
    && action == "create_drop"
    && is_sha256_hex(payload_hash)
    && purpose == "Sign this message to create a 6529 drop."
}

// ---------------------------------------------------------------------------
// M2: decision signature (canonical JSON, one line)

const M2_KEYS: [&str; 15] = [
  "action",
  "actor_profile_id",
  "actor_wallet",
  "audience",
  "chain_id",
  "competition_entry_id",
  "competition_id",
  "config_version",
  "domain",
  "drop_id",
  "expires_at",
  "issued_at",
  "nonce",
  "payload_hash",
  "wave_id",
];

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// `WALLET_MESSAGE_TTL_MS` (website `lib/desktop/walletMessageTtl.ts`): M1 and
/// M2 expire exactly 5 minutes after they are issued.
pub const WALLET_MESSAGE_TTL_MS: u64 = 300_000;

fn safe_uint(value: &Value) -> Option<u64> {
  value.as_u64().filter(|v| *v <= MAX_SAFE_INTEGER)
}

fn non_empty_str(value: &Value) -> bool {
  value.as_str().is_some_and(|s| !s.is_empty())
}

/// Keys sorted by code unit (all ASCII here), no whitespace, JSON.stringify
/// escaping. Values are only strings, null and integers.
fn canonical(obj: &serde_json::Map<String, Value>) -> Option<String> {
  let mut keys: Vec<&String> = obj.keys().collect();
  keys.sort();
  let mut out = String::from("{");
  for (i, key) in keys.iter().enumerate() {
    if i > 0 {
      out.push(',');
    }
    let value = &obj[*key];
    if !matches!(value, Value::String(_) | Value::Null) && value.as_u64().is_none() {
      return None;
    }
    out.push_str(&serde_json::to_string(key).ok()?);
    out.push(':');
    out.push_str(&serde_json::to_string(value).ok()?);
  }
  out.push('}');
  Some(out)
}

fn is_decision_signature(text: &str, ctx: &MessageContext<'_>) -> bool {
  let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(text) else {
    return false;
  };
  if obj.len() != M2_KEYS.len() || !M2_KEYS.iter().all(|k| obj.contains_key(*k)) {
    return false;
  }
  let wallet = format!("0x{}", crypto::hex(ctx.address));
  // `isOptionalId`: null or a non-empty string (never "").
  let string_or_null = |v: &Value| v.is_null() || non_empty_str(v);
  let issued = safe_uint(&obj["issued_at"]).filter(|v| *v > 0);
  matches!(obj["action"].as_str(), Some("ENTRY_CREATE" | "VOTE_SET"))
    && non_empty_str(&obj["actor_profile_id"])
    && obj["actor_wallet"].as_str() == Some(wallet.as_str())
    && obj["audience"].as_str().is_some_and(is_host)
    && obj["chain_id"].as_u64() == Some(1)
    && string_or_null(&obj["competition_entry_id"])
    && non_empty_str(&obj["competition_id"])
    && safe_uint(&obj["config_version"]).is_some()
    && obj["domain"].as_str() == Some("6529-competition-v1")
    && string_or_null(&obj["drop_id"])
    && issued.is_some_and(|i| safe_uint(&obj["expires_at"]) == Some(i + WALLET_MESSAGE_TTL_MS))
    && obj["nonce"].as_str().is_some_and(is_uuid_v4)
    && obj["payload_hash"].as_str().is_some_and(is_sha256_hex)
    && non_empty_str(&obj["wave_id"])
    && canonical(&obj).as_deref() == Some(text)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn iso_times() {
    assert_eq!(parse_iso_ms("1970-01-01T00:00:00.000Z"), Some(0));
    assert_eq!(
      parse_iso_ms("2026-11-14T12:05:00.000Z").unwrap()
        - parse_iso_ms("2026-11-14T12:00:00.000Z").unwrap(),
      300_000
    );
    assert_eq!(
      parse_iso_ms("2024-02-29T00:00:00.000Z").unwrap() / 86_400_000,
      19_782
    );
    for bad in [
      "2026-11-14T12:00:00Z",
      "2026-13-01T00:00:00.000Z",
      "2025-02-29T00:00:00.000Z",
      "2026-11-14 12:00:00.000Z",
      "2026-11-14T24:00:00.000Z",
    ] {
      assert_eq!(parse_iso_ms(bad), None, "{bad}");
    }
  }

  #[test]
  fn value_rules() {
    assert!(is_uuid_v4("00000000-0000-4000-8000-000000000001"));
    assert!(!is_uuid_v4("00000000-0000-1000-8000-000000000001"));
    assert!(!is_uuid_v4("7F8E1A52-5C1E-4D55-9A49-7F4A2C6F0B11"));
    assert!(is_host("api.6529.io") && is_host("localhost:6529"));
    assert!(!is_host("API.6529.io") && !is_host("a b") && !is_host("x:123456") && !is_host(""));
    assert!(is_login_action_line("action: login") && is_login_action_line("action :login"));
    assert!(!is_login_action_line("action: create_drop"));
  }

  #[test]
  fn invisible_characters() {
    for c in [
      '\u{0}',
      '\t',
      '\r',
      '\u{7f}',
      '\u{85}',
      '\u{ad}',
      '\u{61c}',
      '\u{200b}',
      '\u{200d}',
      '\u{200e}',
      '\u{2028}',
      '\u{202e}',
      '\u{2060}',
      '\u{2066}',
      '\u{fe0f}',
      '\u{feff}',
      '\u{e0041}',
    ] {
      assert!(is_invisible(c), "{:x}", c as u32);
    }
    for c in ['a', '\n', ' ', 'ü', '😀'] {
      assert!(!is_invisible(c), "{:x}", c as u32);
    }
    assert!(is_readable("a\nb"));
    assert!(!is_readable("\u{feff}hello"));
    assert!(!is_readable(" lead"));
    assert!(!is_readable("trail \nx"));
    assert!(is_readable("a\n  indented"));
    assert!(!is_readable("x\u{a0}y") && !is_readable("x\u{3000}y") && !is_readable("x\u{2800}y"));
    assert!(!is_readable("x\u{e000}y") && !is_readable("x\u{600}y") && !is_readable("x\u{2029}y"));
    assert!(!is_readable("a\r\nb"));
    assert!(!is_readable("   "));
  }
}
