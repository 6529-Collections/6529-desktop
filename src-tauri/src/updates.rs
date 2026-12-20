// OWNER: signing
//
// The signed release list of 6529 Desktop (docs/updates.md): how the app
// learns that a newer release is out. It never downloads or installs
// anything; it feeds `window.updater`'s "update available" notice.
//
// The format, the signature and the check are the validator's (its
// `crates/releases` and `docs/releases-feed.md`, ported here with shared
// test vectors), with two differences that keep the two products' lists
// apart: Desktop's own domain string (`DOMAIN`) and Desktop's own key
// (`TRUSTED_KEYS`), so a validator list can never pass for a Desktop list,
// nor the reverse.
//
// The list also carries a post-quantum co-signature, made with a second key
// in AWS KMS (ML-DSA-87) and checked by `pq::check`. From 0.1.0-rc.6 it is
// required: `sig::verify` refuses a list whose co-signature isn't verified
// by a key in `TRUSTED_PQ_KEYS` (0.1.0-rc.5 only logged what it found).
//
// | Module | Contents |
// | --- | --- |
// | `version` | release numbers and their order (Semantic Versioning, rc below release) |
// | `time` | the UTC times and dates a list writes |
// | `feed` | `releases.json` and the rules every list obeys |
// | `sig` | `releases.json.sig` and `verify`, the check every list goes through: the ECDSA signature (secp256k1, the key named by its address), then the co-signature |
// | `pq` | the post-quantum co-signature inside the list (ML-DSA-87): `check` says what it found, `require` refuses all but a verified one |
// | `check` | what the app makes of a verified list: rollback, staleness, the newest release for this build |
// | `fetch` | HTTPS with size limits, and the list kept on disk (the floor) |
// | `gate` | one check at a time, and at most one fetch per `gate::MIN_INTERVAL` |
// | `notice` | the event and payload `window.updater` hears for each answer |
//
// Wired to `window.updater` with the Cargo feature `update-feed` (on in
// production packaging, off in dev builds), which refuses to compile while
// `TRUSTED_KEYS` or `TRUSTED_PQ_KEYS` is empty.

#![cfg_attr(not(feature = "update-feed"), allow(dead_code))]

pub mod auto;
pub mod check;
pub mod feed;
pub mod fetch;
pub mod gate;
pub mod notice;
pub mod pq;
pub mod sig;
pub mod time;
pub mod version;

use sha2::Digest;

/// The domain the signature is made in: KMS signs
/// `SHA-256(DOMAIN || 0x00 || releases.json)`. The validator's is
/// `6529 Validator releases v1`; no other 6529 signature uses this one.
pub const DOMAIN: &[u8] = b"6529 Desktop releases v1";

/// The list's format this build reads (the validator's format 1).
pub const FEED_FORMAT: u32 = 1;

/// Where the list is fetched from, unless the build sets
/// `DESKTOP_UPDATE_FEED_URL` (https only). Its signature is `<url>.sig`.
pub const DEFAULT_URL: &str = "https://6529.io/desktop/releases.json";

/// The page people download releases from, when the list names none.
pub const DOWNLOAD_PAGE: &str = "https://6529.io/desktop";

/// The largest `releases.json` read (as the validator's).
pub const MAX_FEED_BYTES: usize = 56 * 1024;

/// The largest `releases.json.sig` read.
pub const MAX_SIG_BYTES: usize = 1024;

/// A list signed longer ago than this is stale: it still raises the floor
/// and still announces what it lists, but the app never says "up to date"
/// on its word. 6529 re-signs the list (a new sequence, no other change) at
/// least every 30 days, so a healthy list is never near this.
pub const STALE_AFTER_SECS: u64 = 90 * 86_400;

/// 6529 Desktop's release-list key: AWS KMS `alias/6529-desktop-releases`
/// (key id `1cd19a3e-d4c7-46ee-bb45-7ab39381886a`, us-east-1,
/// `ECC_SECG_P256K1`, `SIGN_VERIFY`, not exportable), in the release-signing
/// account; only the role `desktop-release-signer` may sign with it, and only
/// with `ECDSA_SHA_256` (docs/updates.md, section 3). Uncompressed SEC1
/// (`04 || x || y`); its address is [`RELEASE_KEY_ADDRESS`].
pub const RELEASE_KEY: [u8; 65] = [
  0x04, 0xce, 0x7d, 0x54, 0x3f, 0xd0, 0xfc, 0x27, 0x11, 0xb5, 0x8d, 0x2a, 0x43, 0x98, 0x49, 0x77,
  0xe0, 0x84, 0x93, 0xda, 0x4c, 0xb3, 0xab, 0x6c, 0xd7, 0x32, 0x90, 0xae, 0x6d, 0x39, 0x17, 0xbe,
  0xbb, 0x02, 0x18, 0x2f, 0x0c, 0x54, 0xc0, 0x7a, 0x98, 0x5f, 0xf0, 0xe7, 0x46, 0x3f, 0xb9, 0x2e,
  0x9f, 0xd3, 0x39, 0x96, 0x3e, 0x95, 0xc9, 0x4d, 0x5a, 0xc1, 0xf2, 0x78, 0xdf, 0xc8, 0x5a, 0x29,
  0x92,
];

/// The Ethereum-style address of [`RELEASE_KEY`], as `releases.json.sig`
/// names it.
pub const RELEASE_KEY_ADDRESS: &str = "0xf91Ed41FE48448395Ac484f678a2E52fA922d055";

/// The keys whose lists this build trusts. A successor key is added beside
/// [`RELEASE_KEY`], and the old one removed only once no supported release
/// still depends on it. Never empty: the `update-feed` feature refuses to
/// compile without a key.
#[cfg(not(feature = "rehearsal"))]
pub const TRUSTED_KEYS: &[[u8; 65]] = &[RELEASE_KEY];

/// A rehearsal build (Cargo feature `rehearsal`, Desktop's form of the
/// validator's `test-feed`) also trusts [`REHEARSAL_KEY`], and installs only
/// rehearsal releases (`0.0.900-rehearsal.N`, auto::policy). Never shipped:
/// the release tool refuses a release folder whose programs hold
/// [`REHEARSAL_MARK`] (packaging/signing/releases_feed.py).
#[cfg(feature = "rehearsal")]
pub const TRUSTED_KEYS: &[[u8; 65]] = &[RELEASE_KEY, REHEARSAL_KEY];

/// The keys whose post-quantum co-signature this build takes (pq.rs): 6529's
/// ([`pq::PQ_KEYS`]). Every list needs one verified by a key here.
#[cfg(not(feature = "rehearsal"))]
pub const TRUSTED_PQ_KEYS: &[pq::PqKey<'static>] = pq::PQ_KEYS;

/// A rehearsal build also takes the co-signature of [`pq::REHEARSAL_PQ`],
/// the test key the release tool co-signs rehearsal lists with, as it takes
/// [`REHEARSAL_KEY`]'s signature.
#[cfg(feature = "rehearsal")]
pub const TRUSTED_PQ_KEYS: &[pq::PqKey<'static>] = &[pq::RELEASES_PQ, pq::REHEARSAL_PQ];

/// The rehearsal key: the public key of the repository's TEST secret
/// (`[0x65; 32]`, the validator's crates/releases TEST_SECRET), address
/// `0x601950F264f449538aF2c6342349F5DD3630F8b1`. Its secret is public on
/// purpose: rehearsal lists need no real signature, and only a rehearsal
/// build trusts them. (The validator keeps its test secret private.)
#[cfg(any(test, feature = "rehearsal"))]
pub const REHEARSAL_KEY: [u8; 65] = [
  0x04, 0x2e, 0x5f, 0xdd, 0x11, 0xaa, 0xc4, 0x37, 0x29, 0x15, 0xc9, 0x96, 0x04, 0x66, 0xb8, 0xb7,
  0xb5, 0xac, 0x74, 0xf3, 0xa9, 0x11, 0x80, 0xd6, 0x05, 0xf6, 0xe5, 0x1a, 0x87, 0x98, 0x37, 0x07,
  0x73, 0x53, 0x48, 0xf4, 0x13, 0x34, 0x27, 0x72, 0x0b, 0x0a, 0xfb, 0x27, 0x4c, 0x1b, 0x9c, 0xf3,
  0x78, 0x52, 0x18, 0x43, 0x4a, 0x16, 0x74, 0xf7, 0xea, 0xe2, 0x0f, 0x15, 0x1d, 0x91, 0x0b, 0xd7,
  0x7d,
];

/// The text a rehearsal build holds (and logs at start); the release tool
/// refuses any release folder whose programs contain it. Compiled only into
/// rehearsal builds, so a release build never holds the text.
#[cfg(feature = "rehearsal")]
pub const REHEARSAL_MARK: &str =
  "6529 Desktop REHEARSAL build: trusts the test release key; never ship";

/// True in a rehearsal build.
pub const REHEARSAL: bool = cfg!(feature = "rehearsal");

#[cfg(feature = "update-feed")]
const _: () = assert!(
  !TRUSTED_KEYS.is_empty(),
  "update-feed needs Desktop's release key in updates::TRUSTED_KEYS (docs/updates.md)"
);

#[cfg(feature = "update-feed")]
const _: () = assert!(
  !TRUSTED_PQ_KEYS.is_empty(),
  "update-feed needs Desktop's post-quantum key in updates::TRUSTED_PQ_KEYS (docs/updates.md)"
);

/// The release channel this build follows: `stable` unless the build sets
/// `DESKTOP_UPDATE_CHANNEL=test` (tester builds hear of test releases too).
pub fn channel() -> &'static str {
  match option_env!("DESKTOP_UPDATE_CHANNEL") {
    Some("test") => "test",
    _ => "stable",
  }
}

/// The list's address for this build.
pub fn feed_url() -> &'static str {
  option_env!("DESKTOP_UPDATE_FEED_URL").unwrap_or(DEFAULT_URL)
}

/// Whose lists a check accepts: the domain, the ECDSA keys and the
/// post-quantum keys, one of which must have verified the co-signature.
/// Desktop's is [`Trust::desktop`]; tests use the validator's domain and key
/// to check the port against the validator's own published list.
#[derive(Clone, Copy, Debug)]
pub struct Trust {
  pub domain: &'static [u8],
  pub keys: &'static [[u8; 65]],
  pub pq_keys: &'static [pq::PqKey<'static>],
}

impl Trust {
  pub const fn desktop() -> Self {
    Trust {
      domain: DOMAIN,
      keys: TRUSTED_KEYS,
      pq_keys: TRUSTED_PQ_KEYS,
    }
  }
}

/// What is signed: `SHA-256(domain || 0x00 || releases.json)`.
pub fn digest(domain: &[u8], feed: &[u8]) -> [u8; 32] {
  let mut h = sha2::Sha256::new();
  h.update(domain);
  h.update([0u8]);
  h.update(feed);
  h.finalize().into()
}

/// Lowercase hex, no prefix.
pub fn hex(bytes: &[u8]) -> String {
  bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Why a list was refused or could not be read, in words a person can read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
  /// Larger than [`MAX_FEED_BYTES`] or [`MAX_SIG_BYTES`].
  TooLarge(&'static str),
  /// Not JSON of the expected shape.
  Malformed(String),
  /// Another format of the list (a later release reads it).
  Format(u32),
  /// Breaks a rule of the format.
  Invalid(String),
  /// Signed by a key this build does not trust (named by its address).
  UnknownKey(String),
  /// The signature does not verify.
  BadSignature,
  /// No post-quantum co-signature (pq.rs), which this release requires.
  PqAbsent,
  /// The co-signature by a trusted key does not verify: the list changed
  /// after it was co-signed, or the entry is broken.
  PqFailed,
  /// No co-signature by a key and algorithm this release trusts.
  PqUnknown,
  /// The co-signature can't be read (why).
  PqMalformed(String),
  /// Replacing a legacy list requires a strictly higher sequence.
  SameSequence,
  /// Older than the list this app already holds (sequence held, sequence got).
  RolledBack(u64, u64),
  /// Signed more than [`STALE_AFTER_SECS`] ago (`published`).
  Stale(String),
  /// The list could not be fetched (no URL, network, mixed pair).
  Unavailable(String),
  /// The saved floor could not be read or replaced.
  Storage(&'static str),
}

impl Error {
  /// Stable translation keys for refusal messages. Never expose parser details.
  fn refusal_reason(&self) -> Option<&'static str> {
    match self {
      Self::PqAbsent => Some("pq_absent"),
      Self::PqFailed => Some("pq_failed"),
      Self::PqUnknown => Some("pq_unknown"),
      Self::PqMalformed(_) => Some("pq_malformed"),
      _ => None,
    }
  }
}

impl std::fmt::Display for Error {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Error::TooLarge(what) => write!(f, "{what} is larger than allowed"),
      Error::Malformed(m) => write!(f, "the release list is malformed: {m}"),
      Error::Format(n) => write!(
        f,
        "the release list has format {n}, which this version does not read"
      ),
      Error::Invalid(m) => write!(f, "the release list breaks a rule: {m}"),
      Error::UnknownKey(k) => write!(
        f,
        "the release list is signed by a key this version does not know ({k})"
      ),
      Error::BadSignature => write!(f, "the release list's signature does not verify"),
      Error::PqAbsent => write!(
        f,
        "6529's release list is missing a security signature this version needs"
      ),
      Error::PqFailed => write!(
        f,
        "6529's release list has a security signature that doesn't verify"
      ),
      Error::PqUnknown => write!(
        f,
        "6529's release list has a security signature by a key this version doesn't know"
      ),
      Error::PqMalformed(_) => write!(
        f,
        "6529's release list has a security signature that can't be read"
      ),
      Error::SameSequence => {
        f.write_str("6529's release list is not newer than the one this computer already has.")
      }
      Error::RolledBack(held, got) => write!(
        f,
        "the release list is older than the one already held (sequence {got} < {held})"
      ),
      Error::Stale(p) => write!(f, "the release list is out of date (signed {p})"),
      Error::Unavailable(m) => write!(f, "couldn't check for updates: {m}"),
      Error::Storage(m) => write!(f, "couldn't check for updates: {m}"),
    }
  }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests;
