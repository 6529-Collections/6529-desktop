// OWNER: signing
//
// `releases.json.sig` and the check of the list's signature, as the
// validator makes it (`docs/releases-feed.md`, section 3;
// `crates/releases/src/sig.rs` and `keys::eip712::verify_prehash`):
//
//   {"format":1,"algorithm":"ecdsa-secp256k1-sha256",
//    "key":"0x<the key's Ethereum-style address>",
//    "signature":"0x<r || s, 128 hex digits>"}
//
// ECDSA over secp256k1 of `SHA-256(domain || 0x00 || releases.json)` (AWS
// KMS `Sign`, `ECDSA_SHA_256`, message type `DIGEST`). A high `s` is read
// as its low twin. `key` names the signing key by its address, so a later
// release can trust a successor key beside the current one.
//
// `verify` is the check every list goes through (the fetch, the list held
// on disk, the automatic update's install and way back): the ECDSA
// signature, then, from 0.1.0-rc.6, the post-quantum co-signature
// (`pq::require`), then the list's rules.

use super::feed::Feed;
use super::{digest, pq, Error, Trust, MAX_FEED_BYTES, MAX_SIG_BYTES};
use k256::ecdsa::signature::hazmat::PrehashVerifier;
use k256::ecdsa::{Signature, VerifyingKey};
use serde::Deserialize;

pub const ALGORITHM: &str = "ecdsa-secp256k1-sha256";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SigFile {
  pub format: u32,
  pub algorithm: String,
  pub key: String,
  pub signature: String,
}

impl SigFile {
  /// Parses the file: size, shape, format 1 and the algorithm.
  pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
    if bytes.len() > MAX_SIG_BYTES {
      return Err(Error::TooLarge("releases.json.sig"));
    }
    let s: SigFile = serde_json::from_slice(bytes)
      .map_err(|e| Error::Malformed(format!("releases.json.sig: {e}")))?;
    if s.format != 1 {
      return Err(Error::Format(s.format));
    }
    if s.algorithm != ALGORITHM {
      return Err(Error::Malformed(format!(
        "releases.json.sig: algorithm {:?}",
        s.algorithm
      )));
    }
    Ok(s)
  }

  /// `r || s`.
  fn signature(&self) -> Result<[u8; 64], Error> {
    let h = self.signature.strip_prefix("0x").unwrap_or("");
    let mut out = [0u8; 64];
    if h.len() != 128 {
      return Err(Error::Malformed(
        "releases.json.sig: a signature is 0x and 128 hex digits".into(),
      ));
    }
    for (i, b) in out.iter_mut().enumerate() {
      *b = h
        .get(2 * i..2 * i + 2)
        .and_then(|x| u8::from_str_radix(x, 16).ok())
        .ok_or_else(|| Error::Malformed("releases.json.sig: a signature is hex".into()))?;
    }
    Ok(out)
  }
}

pub(super) fn keccak256(data: &[u8]) -> [u8; 32] {
  use tiny_keccak::{Hasher, Keccak};
  let mut k = Keccak::v256();
  let mut out = [0u8; 32];
  k.update(data);
  k.finalize(&mut out);
  out
}

/// The Ethereum-style address of an uncompressed SEC1 key, with the EIP-55
/// checksum (`0xf005F32c...`), or None for a key that is not on the curve.
pub fn address_of_sec1(key: &[u8; 65]) -> Option<String> {
  VerifyingKey::from_sec1_bytes(key).ok()?;
  let h = keccak256(&key[1..]);
  let lower = super::hex(&h[12..]);
  let check = super::hex(&keccak256(lower.as_bytes()));
  let mixed: String = lower
    .chars()
    .zip(check.chars())
    .map(|(c, k)| {
      if c.is_ascii_alphabetic() && k >= '8' {
        c.to_ascii_uppercase()
      } else {
        c
      }
    })
    .collect();
  Some(format!("0x{mixed}"))
}

fn verify_prehash(key: &[u8; 65], digest: &[u8; 32], sig: &[u8; 64]) -> bool {
  let Ok(vk) = VerifyingKey::from_sec1_bytes(key) else {
    return false;
  };
  let Ok(s) = Signature::from_slice(sig) else {
    return false;
  };
  let s = s.normalize_s().unwrap_or(s);
  vk.verify_prehash(digest, &s).is_ok()
}

/// Checks `sig` over `json` with the trusted key its `key` field names, then
/// the post-quantum co-signature inside `json` with `trust.pq_keys`
/// ([`pq::require`]), then parses the list and checks its rules. Nothing of
/// a list is parsed before both signatures verified over the bytes as
/// received (the co-signature's check reads only its own member).
pub fn verify(json: &[u8], sig: &[u8], trust: &Trust) -> Result<Feed, Error> {
  verify_ecdsa(json, sig, trust)?;
  pq::require(json, trust.pq_keys)?;
  Feed::parse(json)
}

/// The ECDSA half of [`verify`] alone: the size, the signature file, and
/// `sig` over `json` with the trusted key its `key` field names. Tests use
/// it on lists signed before the co-signature existed; a list is taken
/// only through [`verify`].
pub(super) fn verify_ecdsa(json: &[u8], sig: &[u8], trust: &Trust) -> Result<(), Error> {
  if json.len() > MAX_FEED_BYTES {
    return Err(Error::TooLarge("releases.json"));
  }
  let file = SigFile::parse(sig)?;
  let signature = file.signature()?;
  let key = trust
    .keys
    .iter()
    .find(|k| address_of_sec1(k).is_some_and(|a| a.eq_ignore_ascii_case(file.key.trim())))
    .ok_or_else(|| Error::UnknownKey(file.key.clone()))?;
  if !verify_prehash(key, &digest(trust.domain, json), &signature) {
    return Err(Error::BadSignature);
  }
  Ok(())
}
