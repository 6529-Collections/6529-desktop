// OWNER: wallet-forwarding
//
// The few Ethereum primitives the host needs: keccak-256, EIP-191 message
// hashing, addresses with the EIP-55 checksum, the per-start request-signing
// key (secp256k1, recoverable signatures as wallets make them) and signature
// recovery. Built on the k256 / tiny-keccak / sha2 pins the updates module
// already uses.

use k256::ecdsa::{RecoveryId, Signature, SigningKey, VerifyingKey};

pub type Address = [u8; 20];

pub fn keccak256(data: &[u8]) -> [u8; 32] {
  use tiny_keccak::{Hasher, Keccak};
  let mut k = Keccak::v256();
  let mut out = [0u8; 32];
  k.update(data);
  k.finalize(&mut out);
  out
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
  use sha2::Digest;
  sha2::Sha256::digest(data).into()
}

/// EIP-191 version 0x45 (`personal_sign`): keccak-256 of
/// `"\x19Ethereum Signed Message:\n" || len(message) || message`.
pub fn eip191_hash(message: &[u8]) -> [u8; 32] {
  let mut data = format!("\x19Ethereum Signed Message:\n{}", message.len()).into_bytes();
  data.extend_from_slice(message);
  keccak256(&data)
}

/// Lower-case hex without a prefix.
pub fn hex(bytes: &[u8]) -> String {
  const DIGITS: &[u8; 16] = b"0123456789abcdef";
  let mut out = String::with_capacity(bytes.len() * 2);
  for b in bytes {
    out.push(DIGITS[(b >> 4) as usize] as char);
    out.push(DIGITS[(b & 0xf) as usize] as char);
  }
  out
}

/// `0x` followed by whole bytes (any case). `None` for anything else.
pub fn parse_hex_bytes(value: &str) -> Option<Vec<u8>> {
  let digits = value.strip_prefix("0x")?;
  if digits.len() % 2 != 0 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
    return None;
  }
  (0..digits.len())
    .step_by(2)
    .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).ok())
    .collect()
}

/// viem's `isAddress(value, { strict: false })`: `0x` and 40 hex digits in
/// any case (no checksum check).
pub fn parse_address(value: &str) -> Option<Address> {
  if value.len() != 42 {
    return None;
  }
  parse_hex_bytes(value)?.try_into().ok()
}

/// EIP-55 checksummed form.
pub fn checksum_address(address: &Address) -> String {
  let lower = hex(address);
  let check = hex(&keccak256(lower.as_bytes()));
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
  format!("0x{mixed}")
}

fn address_of(key: &VerifyingKey) -> Address {
  let point = key.to_encoded_point(false);
  let hash = keccak256(&point.as_bytes()[1..]);
  let mut out = [0u8; 20];
  out.copy_from_slice(&hash[12..]);
  out
}

/// The per-start key that signs request envelopes. Made from the OS RNG when
/// the app starts, held only in memory and never returned, logged or written:
/// only its address leaves the host (to the local web server, which the
/// browser page asks for it). k256 zeroes the secret when it is dropped.
pub struct RequestSigner {
  key: SigningKey,
  address: Address,
}

impl std::fmt::Debug for RequestSigner {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("RequestSigner")
      .field("address", &checksum_address(&self.address))
      .finish_non_exhaustive()
  }
}

impl RequestSigner {
  pub fn generate() -> Self {
    Self::from_key(SigningKey::random(&mut chacha20poly1305::aead::OsRng))
  }

  /// Tests only: a fixed key.
  #[cfg(test)]
  pub fn from_secret(secret: &[u8; 32]) -> Self {
    Self::from_key(SigningKey::from_slice(secret).expect("valid test key"))
  }

  fn from_key(key: SigningKey) -> Self {
    let address = address_of(key.verifying_key());
    Self { key, address }
  }

  pub fn address(&self) -> Address {
    self.address
  }

  /// EIP-191 signature over exactly `bytes`, as `0x || r || s || v` with
  /// `v` 27 or 28 (what viem's `signMessage({ message: { raw } })` returns
  /// and `recoverMessageAddress` accepts).
  pub fn sign_eip191(&self, bytes: &[u8]) -> Option<String> {
    let digest = eip191_hash(bytes);
    let (signature, recovery) = self.key.sign_prehash_recoverable(&digest).ok()?;
    let mut out = signature.to_bytes().to_vec();
    out.push(27 + u8::from(recovery.is_y_odd()));
    Some(format!("0x{}", hex(&out)))
  }
}

/// The address that made a 65-byte `r || s || v` signature over `digest`
/// (`v` 0, 1, 27 or 28). A high `s` is read as its low twin, as `ecrecover`
/// does. `None` for anything that does not recover.
pub fn recover(digest: &[u8; 32], signature: &[u8; 65]) -> Option<Address> {
  let v = match signature[64] {
    0 | 27 => false,
    1 | 28 => true,
    _ => return None,
  };
  let sig = Signature::from_slice(&signature[..64]).ok()?;
  let (sig, odd) = match sig.normalize_s() {
    Some(low) => (low, !v),
    None => (sig, v),
  };
  let key = VerifyingKey::recover_from_prehash(digest, &sig, RecoveryId::new(odd, false)).ok()?;
  Some(address_of(&key))
}

/// The canonical form of a 65-byte signature: low `s` and `v` 27 or 28
/// (what OpenZeppelin ECDSA and ethers v6 require). A high `s` becomes its
/// low twin with the other `v`. Both forms recover the same address; the
/// host returns only this one to the page.
pub fn canonical_signature(signature: &[u8; 65]) -> Option<[u8; 65]> {
  let odd = match signature[64] {
    0 | 27 => false,
    1 | 28 => true,
    _ => return None,
  };
  let sig = Signature::from_slice(&signature[..64]).ok()?;
  let (sig, odd) = match sig.normalize_s() {
    Some(low) => (low, !odd),
    None => (sig, odd),
  };
  let mut out = [0u8; 65];
  out[..64].copy_from_slice(&sig.to_bytes());
  out[64] = 27 + u8::from(odd);
  Some(out)
}

/// Equality that does not stop at the first differing byte (request ids).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
  if a.len() != b.len() {
    return false;
  }
  a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
