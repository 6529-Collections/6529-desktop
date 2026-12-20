// OWNER: signing
//
// The release list's post-quantum co-signature (docs/updates.md, section 3,
// "The post-quantum co-signature"), as the validator checks it (its
// `crates/releases/src/pq.rs` and `docs/releases-feed.md`, section 3.5),
// in Desktop's domain and with Desktop's own key.
//
// 6529 signs each list twice. The ECDSA signature of `sig.rs` covers the
// whole file. An ML-DSA-87 signature, made with a second key in AWS KMS,
// travels inside the list as its last member:
//
//   ...,"pq_signatures":[{"algorithm":"ml-dsa-87","key":"0x<key id>","signature":"<base64>"}]}
//
// The ML-DSA signature covers `DOMAIN || 0x00 ||` the list without that
// member (`split`, `signed_message`). The ECDSA signature covers the list
// with it. A release that doesn't know the member reads the list as before:
// feed.rs ignores the fields it does not use.
//
// From 0.1.0-rc.6 the co-signature is required (`require`, called by
// `sig::verify`, the check every list goes through): a list is taken only
// when its ECDSA signature verifies and `check` finds the co-signature
// `Verified` by a key the build trusts (`Trust::pq_keys`). A list without
// one, with one that fails, by a key the build doesn't know, or that can't
// be read is refused whole. 0.1.0-rc.5 only checked and logged it.

use super::Error;
use serde::Deserialize;

/// The member's name.
pub const FIELD: &str = "pq_signatures";

/// The algorithm's name in an entry: ML-DSA-87 (FIPS 204), pure, with an
/// empty context string.
pub const ML_DSA_87: &str = "ml-dsa-87";

/// The length of an ML-DSA-87 public key, in bytes.
pub const ML_DSA_87_PUBLIC_KEY_BYTES: usize = 2592;

/// The length of an ML-DSA-87 signature, in bytes.
pub const ML_DSA_87_SIGNATURE_BYTES: usize = 4627;

/// The most entries the member may hold.
pub const MAX_ENTRIES: usize = 8;

/// How the member starts. Its last occurrence in the list is where the
/// member starts.
const START: &[u8] = b",\"pq_signatures\":[";

/// The member's name in quotes: a list that holds it anywhere but at the
/// end has a member this check can't read.
const QUOTED: &[u8] = b"\"pq_signatures\"";

/// A key a co-signature may be made with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PqKey<'a> {
  /// The algorithm: [`ML_DSA_87`].
  pub algorithm: &'a str,
  /// The key's id, as an entry names it: `0x` and the first 20 bytes of
  /// keccak-256 of the public key, in hex.
  pub id: &'a str,
  /// The public key, raw.
  pub public_key: &'a [u8],
}

/// 6529 Desktop's key for the co-signature: AWS KMS
/// `alias/6529-desktop-releases-pq`, key spec `ML_DSA_87`, made 2026-12-06
/// in the release-signing account. The private key never leaves KMS. Only
/// the role `desktop-release-signer` may sign with it, and only with
/// `ML_DSA_SHAKE_256`; the account's administrators can't. The bytes are in
/// `keys/releases-pq.ml-dsa-87.hex`.
pub const RELEASES_PQ_KEY: [u8; ML_DSA_87_PUBLIC_KEY_BYTES] =
  hex_key(include_str!("keys/releases-pq.ml-dsa-87.hex"));

/// [`RELEASES_PQ_KEY`]'s id, as each list's entry names it.
pub const RELEASES_PQ_KEY_ID: &str = "0xcdf7fa6ca156f0ad41a782424ca1fb5ef843c30c";

/// [`RELEASES_PQ_KEY`] as an entry of a build's trusted keys.
pub const RELEASES_PQ: PqKey<'static> = PqKey {
  algorithm: ML_DSA_87,
  id: RELEASES_PQ_KEY_ID,
  public_key: &RELEASES_PQ_KEY,
};

/// 6529's keys for the co-signature: Desktop's one key. A release build
/// trusts exactly these (`updates::TRUSTED_PQ_KEYS`); a rehearsal build also
/// trusts `REHEARSAL_PQ`. A later release may add a successor before this
/// one is retired.
pub const PQ_KEYS: &[PqKey<'static>] = &[RELEASES_PQ];

/// The rehearsal key for the co-signature: ML-DSA-87 from the key-generation
/// seed `[0x65; 32]`, the key of `testdata/pq-cosign.json` and of the signing
/// tool's dry runs and rehearsals (packaging/signing/releases_feed.py,
/// `PQ_TEST_SEED`). Its seed is public on purpose, like the rehearsal ECDSA
/// key's (`updates::REHEARSAL_KEY`): only a rehearsal build trusts it. The
/// bytes are in `keys/rehearsal-pq.ml-dsa-87.hex`.
#[cfg(any(test, feature = "rehearsal"))]
pub const REHEARSAL_PQ_KEY: [u8; ML_DSA_87_PUBLIC_KEY_BYTES] =
  hex_key(include_str!("keys/rehearsal-pq.ml-dsa-87.hex"));

/// [`REHEARSAL_PQ_KEY`]'s id, as a rehearsal list's entry names it.
#[cfg(any(test, feature = "rehearsal"))]
pub const REHEARSAL_PQ_KEY_ID: &str = "0x1424d792f069405597873acf4f2970d2e8812501";

/// [`REHEARSAL_PQ_KEY`] as an entry of a build's trusted keys.
#[cfg(any(test, feature = "rehearsal"))]
pub const REHEARSAL_PQ: PqKey<'static> = PqKey {
  algorithm: ML_DSA_87,
  id: REHEARSAL_PQ_KEY_ID,
  public_key: &REHEARSAL_PQ_KEY,
};

/// What [`check`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PqCheck {
  /// The list has no co-signature.
  Absent,
  /// Every entry by a known key verifies. The keys' ids.
  Verified(Vec<String>),
  /// An entry by a known key doesn't verify: the list changed after it was
  /// co-signed, or the entry is broken. The keys' ids.
  Failed(Vec<String>),
  /// No entry is by a key and algorithm this release knows.
  Unknown,
  /// The member can't be read. Why.
  Malformed(String),
}

impl PqCheck {
  /// What the check found, as a clause for the log: "release list N: ...".
  pub fn words(&self) -> String {
    match self {
      PqCheck::Absent => "no post-quantum co-signature".into(),
      PqCheck::Verified(ids) => format!(
        "post-quantum co-signature verified (key {})",
        ids.join(", ")
      ),
      PqCheck::Failed(ids) => format!(
        "post-quantum co-signature does not verify (key {})",
        ids.join(", ")
      ),
      PqCheck::Unknown => "post-quantum co-signature by a key this version doesn't know".into(),
      PqCheck::Malformed(why) => format!("post-quantum co-signature can't be read ({why})"),
    }
  }

  /// Whether the log warns: the list has a co-signature that doesn't hold.
  pub fn warns(&self) -> bool {
    matches!(self, PqCheck::Failed(_) | PqCheck::Malformed(_))
  }

  /// The host log's line for list `sequence`, marked `warning:` when
  /// [`PqCheck::warns`] (the log has no levels).
  pub fn line(&self, sequence: u64) -> String {
    let words = self.words();
    if self.warns() {
      format!("warning: release list {sequence}: {words}")
    } else {
      format!("release list {sequence}: {words}")
    }
  }
}

/// One entry of the member. Fields a later release adds are ignored.
#[derive(Deserialize)]
struct Entry {
  algorithm: String,
  key: String,
  signature: String,
}

/// The rule (from 0.1.0-rc.6): `json` is taken only when [`check`] finds
/// its co-signature `Verified` with `keys`. Anything else is the error a
/// person reads: none, one that doesn't verify, one by a key this release
/// doesn't know, or one that can't be read.
///
/// # Errors
///
/// [`Error::PqAbsent`], [`Error::PqFailed`], [`Error::PqUnknown`] or
/// [`Error::PqMalformed`], as [`check`] found.
pub fn require(json: &[u8], keys: &[PqKey<'_>]) -> Result<(), Error> {
  match check(json, keys) {
    PqCheck::Verified(_) => Ok(()),
    PqCheck::Absent => Err(Error::PqAbsent),
    PqCheck::Failed(_) => Err(Error::PqFailed),
    PqCheck::Unknown => Err(Error::PqUnknown),
    PqCheck::Malformed(why) => Err(Error::PqMalformed(why)),
  }
}

/// Checks the co-signature of `json` (the bytes of `releases.json`) with
/// `keys`. Entries by other keys or algorithms are skipped.
///
/// The ECDSA signature is checked elsewhere (`sig::verify`, which then
/// calls [`require`]).
pub fn check(json: &[u8], keys: &[PqKey<'_>]) -> PqCheck {
  let (body, array) = match split(json) {
    Ok(Some(parts)) => parts,
    Ok(None) => return PqCheck::Absent,
    Err(why) => return PqCheck::Malformed(why),
  };
  let entries: Vec<Entry> = match serde_json::from_slice(array) {
    Ok(e) => e,
    Err(e) => return PqCheck::Malformed(capped(&format!("{FIELD}: {e}"))),
  };
  if entries.is_empty() || entries.len() > MAX_ENTRIES {
    return PqCheck::Malformed(format!(
      "{FIELD} holds {} entries, not 1 to {MAX_ENTRIES}",
      entries.len()
    ));
  }
  let message = signed_message(&body);
  let (mut good, mut bad) = (Vec::new(), Vec::new());
  for e in &entries {
    let Some(key) = keys
      .iter()
      .find(|k| k.algorithm == e.algorithm && k.id.eq_ignore_ascii_case(&e.key))
    else {
      continue;
    };
    if verifies(key, &message, &e.signature) {
      good.push(key.id.to_string());
    } else {
      bad.push(key.id.to_string());
    }
  }
  if !bad.is_empty() {
    PqCheck::Failed(bad)
  } else if !good.is_empty() {
    PqCheck::Verified(good)
  } else {
    PqCheck::Unknown
  }
}

/// A list cut at its member ([`split`]): the bytes the co-signature covers
/// (the list without the member) and the member's array, from `[` to `]`.
pub type Cut<'a> = (Vec<u8>, &'a [u8]);

/// The list cut at its member: the bytes the co-signature covers (the list
/// without the member) and the member's array, from `[` to `]`. `Ok(None)`
/// when the list has no member.
///
/// The member is the list's last: the list ends `]}`, and a line break may
/// follow. What the co-signature covers is the list with the member's bytes,
/// from its comma to its `]`, taken out.
///
/// # Errors
///
/// The member is there but isn't an array at the end of the list.
pub fn split(json: &[u8]) -> Result<Option<Cut<'_>>, String> {
  let Some(at) = json.windows(START.len()).rposition(|w| w == START) else {
    if json.windows(QUOTED.len()).any(|w| w == QUOTED) {
      return Err(format!("{FIELD} is not an array at the end of the list"));
    }
    return Ok(None);
  };
  let end = json.strip_suffix(b"\n").unwrap_or(json);
  if !end.ends_with(b"]}") {
    return Err(format!("{FIELD} is not the list's last member"));
  }
  // The list's final `}`, and the member's `[`.
  let close = end.len() - 1;
  let open = at + START.len() - 1;
  let (Some(array), Some(before), Some(after)) =
    (json.get(open..close), json.get(..at), json.get(close..))
  else {
    return Err(format!("{FIELD} is not the list's last member"));
  };
  let mut body = Vec::with_capacity(before.len() + after.len());
  body.extend_from_slice(before);
  body.extend_from_slice(after);
  Ok(Some((body, array)))
}

/// The most characters of a reason the log or the page says.
pub const MAX_REASON_CHARS: usize = 160;

/// `why`, cut to [`MAX_REASON_CHARS`] characters.
pub fn capped(why: &str) -> String {
  match why.char_indices().nth(MAX_REASON_CHARS) {
    Some((at, _)) => format!("{}...", &why[..at]),
    None => why.to_string(),
  }
}

/// What the co-signature is made over: `DOMAIN || 0x00 || body`, where
/// `body` is the list without its member ([`split`]). The same domain as
/// the ECDSA signature's ([`super::DOMAIN`]).
pub fn signed_message(body: &[u8]) -> Vec<u8> {
  let mut m = Vec::with_capacity(super::DOMAIN.len() + 1 + body.len());
  m.extend_from_slice(super::DOMAIN);
  m.push(0);
  m.extend_from_slice(body);
  m
}

/// Whether `signature` (base64, padded) is `key`'s signature of `message`.
/// The only place the ML-DSA implementation is named.
fn verifies(key: &PqKey<'_>, message: &[u8], signature: &str) -> bool {
  use base64::Engine as _;
  let Ok(sig) = base64::engine::general_purpose::STANDARD.decode(signature) else {
    return false;
  };
  match key.algorithm {
    ML_DSA_87 => {
      sig.len() == ML_DSA_87_SIGNATURE_BYTES
        && key.public_key.len() == ML_DSA_87_PUBLIC_KEY_BYTES
        && aws_lc_rs::signature::UnparsedPublicKey::new(
          &aws_lc_rs::signature::ML_DSA_87,
          key.public_key,
        )
        .verify(message, &sig)
        .is_ok()
    }
    _ => false,
  }
}

/// The key file's bytes, at build time: one line of lowercase hex, with or
/// without a line break after it.
const fn hex_key(text: &str) -> [u8; ML_DSA_87_PUBLIC_KEY_BYTES] {
  let b = text.as_bytes();
  let mut len = b.len();
  while len > 0 && (b[len - 1] == b'\n' || b[len - 1] == b'\r') {
    len -= 1;
  }
  assert!(
    len == 2 * ML_DSA_87_PUBLIC_KEY_BYTES,
    "the key file holds one ML-DSA-87 public key in hex"
  );
  let mut out = [0u8; ML_DSA_87_PUBLIC_KEY_BYTES];
  let mut i = 0;
  while i < ML_DSA_87_PUBLIC_KEY_BYTES {
    out[i] = (nibble(b[2 * i]) << 4) | nibble(b[2 * i + 1]);
    i += 1;
  }
  out
}

/// One lowercase hex digit's value, at build time.
const fn nibble(c: u8) -> u8 {
  match c {
    b'0'..=b'9' => c - b'0',
    b'a'..=b'f' => c - b'a' + 10,
    _ => panic!("the key file holds lowercase hex"),
  }
}
