// OWNER: wallet-forwarding
//
// EIP-712 hashing for `eth_signTypedData_v4`, so the host can check a
// returned signature against the exact digest the wallet was asked to sign.
// Same encoding as viem's `hashTypedData` and MetaMask's eth-sig-util v4,
// with stricter inputs: the host refuses typed data it cannot hash
// unambiguously, before it opens the browser.
//
// Refused (on top of the shared contract's shape rules):
// - no `EIP712Domain` entry in `types` (viem always sends one; wallets differ
//   on what an absent one means);
// - a field type that is neither atomic nor a defined struct, a struct field
//   of type `EIP712Domain`, `$` in a type name (viem and eth-sig-util read
//   type names differently there);
// - a struct value with a missing field or a key that is not a field (a key
//   the signature does not cover could still be shown to the user);
// - numbers as fractions, floats or out of range for their type; addresses,
//   `bytes` and `bytesN` that are not exact hex of the right length;
// - integers written as JSON numbers beyond 2^53-1 (they must be strings);
// - a fixed-size array of the wrong length; nesting deeper than 32.

use serde_json::{Map, Value};

use super::crypto::{keccak256, parse_address, parse_hex_bytes};

const DOMAIN_TYPE: &str = "EIP712Domain";
const MAX_DEPTH: usize = 32;
/// 2^53-1, the largest integer JSON.parse reads exactly.
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unhashable;

pub type Types = Map<String, Value>;

/// The EIP-712 digest `keccak256(0x1901 || hashStruct(domain) ||
/// hashStruct(message))` of already shape-checked typed data.
pub fn hash_typed_data(
  types: &Types,
  primary_type: &str,
  domain: &Map<String, Value>,
  message: &Map<String, Value>,
) -> Result<[u8; 32], Unhashable> {
  let defs = Defs::new(types)?;
  if !defs.0.contains_key(DOMAIN_TYPE) || primary_type == DOMAIN_TYPE {
    return Err(Unhashable);
  }
  let domain_hash = defs.hash_struct(DOMAIN_TYPE, domain, 0)?;
  let message_hash = defs.hash_struct(primary_type, message, 0)?;
  let mut data = Vec::with_capacity(66);
  data.extend_from_slice(&[0x19, 0x01]);
  data.extend_from_slice(&domain_hash);
  data.extend_from_slice(&message_hash);
  Ok(keccak256(&data))
}

/// Type name -> ordered `(field name, field type)` list.
struct Defs<'a>(std::collections::BTreeMap<&'a str, Vec<(&'a str, &'a str)>>);

impl<'a> Defs<'a> {
  fn new(types: &'a Types) -> Result<Self, Unhashable> {
    let mut defs = std::collections::BTreeMap::new();
    for (name, fields) in types {
      if name.contains('$') {
        return Err(Unhashable);
      }
      let mut list = Vec::new();
      for field in fields.as_array().ok_or(Unhashable)? {
        let name = field
          .get("name")
          .and_then(Value::as_str)
          .ok_or(Unhashable)?;
        let ty = field
          .get("type")
          .and_then(Value::as_str)
          .ok_or(Unhashable)?;
        if list.iter().any(|(n, _)| *n == name) {
          return Err(Unhashable);
        }
        list.push((name, ty));
      }
      defs.insert(name.as_str(), list);
    }
    let defs = Self(defs);
    // Every field type resolves to an atomic type or a struct.
    for fields in defs.0.values() {
      for (_, ty) in fields {
        let base = base_type(ty);
        if base.contains('$') || base == DOMAIN_TYPE {
          return Err(Unhashable);
        }
        if !defs.0.contains_key(base) && !is_atomic(base) {
          return Err(Unhashable);
        }
      }
    }
    Ok(defs)
  }

  fn hash_struct(
    &self,
    ty: &str,
    value: &Map<String, Value>,
    depth: usize,
  ) -> Result<[u8; 32], Unhashable> {
    if depth > MAX_DEPTH {
      return Err(Unhashable);
    }
    let fields = self.0.get(ty).ok_or(Unhashable)?;
    if value.len() != fields.len() {
      return Err(Unhashable);
    }
    let mut data = Vec::with_capacity(32 * (fields.len() + 1));
    data.extend_from_slice(&keccak256(self.encode_type(ty).as_bytes()));
    for (name, field_ty) in fields {
      let field_value = value.get(*name).ok_or(Unhashable)?;
      data.extend_from_slice(&self.encode_field(field_ty, field_value, depth + 1)?);
    }
    Ok(keccak256(&data))
  }

  /// `Primary(type name,...)` followed by every referenced struct, sorted.
  fn encode_type(&self, primary: &str) -> String {
    let mut deps = std::collections::BTreeSet::new();
    self.collect_deps(primary, &mut deps);
    deps.remove(primary);
    let mut out = String::new();
    for name in std::iter::once(primary).chain(deps.iter().copied()) {
      let fields = &self.0[name];
      out.push_str(name);
      out.push('(');
      let parts: Vec<String> = fields.iter().map(|(n, t)| format!("{t} {n}")).collect();
      out.push_str(&parts.join(","));
      out.push(')');
    }
    out
  }

  fn collect_deps(&self, ty: &'a str, deps: &mut std::collections::BTreeSet<&'a str>) {
    let base = base_type(ty);
    let Some((name, fields)) = self.0.get_key_value(base) else {
      return;
    };
    if !deps.insert(name) {
      return;
    }
    for (_, field_ty) in fields {
      self.collect_deps(field_ty, deps);
    }
  }

  fn encode_field(&self, ty: &str, value: &Value, depth: usize) -> Result<[u8; 32], Unhashable> {
    if depth > MAX_DEPTH {
      return Err(Unhashable);
    }
    if let Some((inner, len)) = split_array(ty) {
      let items = value.as_array().ok_or(Unhashable)?;
      if len.is_some_and(|n| n != items.len()) {
        return Err(Unhashable);
      }
      let mut data = Vec::with_capacity(32 * items.len());
      for item in items {
        data.extend_from_slice(&self.encode_field(inner, item, depth + 1)?);
      }
      return Ok(keccak256(&data));
    }
    if self.0.contains_key(ty) {
      return self.hash_struct(ty, value.as_object().ok_or(Unhashable)?, depth);
    }
    match ty {
      "string" => Ok(keccak256(value.as_str().ok_or(Unhashable)?.as_bytes())),
      "bytes" => Ok(keccak256(&hex_value(value)?)),
      "bool" => {
        let mut word = [0u8; 32];
        word[31] = u8::from(value.as_bool().ok_or(Unhashable)?);
        Ok(word)
      }
      "address" => {
        let address = parse_address(value.as_str().ok_or(Unhashable)?).ok_or(Unhashable)?;
        let mut word = [0u8; 32];
        word[12..].copy_from_slice(&address);
        Ok(word)
      }
      _ => {
        if let Some(size) = fixed_bytes_size(ty) {
          let bytes = hex_value(value)?;
          if bytes.len() != size {
            return Err(Unhashable);
          }
          let mut word = [0u8; 32];
          word[..size].copy_from_slice(&bytes);
          return Ok(word);
        }
        let (signed, bits) = integer_type(ty).ok_or(Unhashable)?;
        encode_integer(value, signed, bits)
      }
    }
  }
}

/// The type without array suffixes (`Person[][2]` -> `Person`).
fn base_type(ty: &str) -> &str {
  ty.find('[').map_or(ty, |i| &ty[..i])
}

/// `T[]` -> (`T`, None), `T[3]` -> (`T`, Some(3)); the last suffix.
fn split_array(ty: &str) -> Option<(&str, Option<usize>)> {
  let inner_end = ty.strip_suffix(']')?.rfind('[')?;
  let len = &ty[inner_end + 1..ty.len() - 1];
  let len = if len.is_empty() {
    None
  } else {
    Some(len.parse::<usize>().ok()?)
  };
  Some((&ty[..inner_end], len))
}

fn is_atomic(ty: &str) -> bool {
  matches!(ty, "string" | "bytes" | "bool" | "address")
    || fixed_bytes_size(ty).is_some()
    || integer_type(ty).is_some()
}

fn fixed_bytes_size(ty: &str) -> Option<usize> {
  let size: usize = ty.strip_prefix("bytes")?.parse().ok()?;
  (1..=32).contains(&size).then_some(size)
}

/// `uint8`..`uint256`, `int8`..`int256` in steps of 8; bare `uint`/`int`
/// are 256 bits (as viem's ABI encoder reads them).
fn integer_type(ty: &str) -> Option<(bool, u32)> {
  let (signed, rest) = match ty.strip_prefix("uint") {
    Some(rest) => (false, rest),
    None => (true, ty.strip_prefix("int")?),
  };
  if rest.is_empty() {
    return Some((signed, 256));
  }
  if rest.starts_with('0') {
    return None;
  }
  let bits: u32 = rest.parse().ok()?;
  (bits.is_multiple_of(8) && (8..=256).contains(&bits)).then_some((signed, bits))
}

fn hex_value(value: &Value) -> Result<Vec<u8>, Unhashable> {
  parse_hex_bytes(value.as_str().ok_or(Unhashable)?).ok_or(Unhashable)
}

/// A JSON integer (number without fraction), a decimal string (optionally
/// negative) or a `0x` hex string, as a sign and a 256-bit magnitude.
fn read_integer(value: &Value) -> Result<(bool, [u8; 32]), Unhashable> {
  let text = match value {
    // Wallets read the payload with JSON.parse: a number beyond 2^53-1
    // would be rounded there and signed as another value. Those must be
    // strings (viem writes bigints as decimal strings).
    Value::Number(n)
      if n
        .as_i64()
        .is_some_and(|v| v.unsigned_abs() <= MAX_SAFE_INTEGER) =>
    {
      n.to_string()
    }
    Value::String(s) => s.clone(),
    _ => return Err(Unhashable),
  };
  let (negative, digits) = match text.strip_prefix('-') {
    Some(rest) => (true, rest),
    None => (false, text.as_str()),
  };
  let mut magnitude = [0u8; 32];
  if let Some(hex) = digits.strip_prefix("0x") {
    if negative || hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
      return Err(Unhashable);
    }
    let hex = hex.trim_start_matches('0');
    if hex.len() > 64 {
      return Err(Unhashable);
    }
    let padded = format!("{hex:0>64}");
    for (i, byte) in magnitude.iter_mut().enumerate() {
      *byte = u8::from_str_radix(&padded[2 * i..2 * i + 2], 16).map_err(|_| Unhashable)?;
    }
  } else {
    if digits.is_empty() || digits.len() > 80 || !digits.bytes().all(|b| b.is_ascii_digit()) {
      return Err(Unhashable);
    }
    for d in digits.bytes() {
      let mut carry = u32::from(d - b'0');
      for byte in magnitude.iter_mut().rev() {
        let v = u32::from(*byte) * 10 + carry;
        *byte = (v & 0xff) as u8;
        carry = v >> 8;
      }
      if carry != 0 {
        return Err(Unhashable);
      }
    }
  }
  Ok((negative, magnitude))
}

fn bit_length(magnitude: &[u8; 32]) -> u32 {
  match magnitude.iter().position(|b| *b != 0) {
    None => 0,
    Some(i) => (32 - i as u32) * 8 - magnitude[i].leading_zeros(),
  }
}

/// True for exactly 2^(bits-1).
fn is_power_of_two_at(magnitude: &[u8; 32], bits: u32) -> bool {
  bit_length(magnitude) == bits && magnitude.iter().map(|b| b.count_ones()).sum::<u32>() == 1
}

fn encode_integer(value: &Value, signed: bool, bits: u32) -> Result<[u8; 32], Unhashable> {
  let (negative, magnitude) = read_integer(value)?;
  let zero = magnitude.iter().all(|b| *b == 0);
  let negative = negative && !zero;
  let fits = match (signed, negative) {
    (false, true) => false,
    (false, false) => bit_length(&magnitude) <= bits,
    (true, false) => bit_length(&magnitude) < bits,
    (true, true) => bit_length(&magnitude) < bits || is_power_of_two_at(&magnitude, bits),
  };
  if !fits {
    return Err(Unhashable);
  }
  if !negative {
    return Ok(magnitude);
  }
  // Two's complement over 256 bits.
  let mut word = magnitude.map(|b| !b);
  for byte in word.iter_mut().rev() {
    let (sum, overflow) = byte.overflowing_add(1);
    *byte = sum;
    if !overflow {
      break;
    }
  }
  Ok(word)
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  fn word(value: Value, ty: &str) -> Result<[u8; 32], Unhashable> {
    let (signed, bits) = integer_type(ty).unwrap();
    encode_integer(&value, signed, bits)
  }

  #[test]
  fn integer_ranges() {
    assert!(word(json!(255), "uint8").is_ok());
    assert!(word(json!(256), "uint8").is_err());
    assert!(word(json!(-1), "uint8").is_err());
    assert!(word(json!(127), "int8").is_ok());
    assert!(word(json!(128), "int8").is_err());
    assert!(word(json!(-128), "int8").is_ok());
    assert!(word(json!(-129), "int8").is_err());
    assert_eq!(word(json!("-1"), "int256").unwrap(), [0xff; 32]);
    assert_eq!(word(json!("-0"), "uint8").unwrap(), [0; 32]);
    assert_eq!(word(json!("0x0"), "uint8").unwrap(), [0; 32]);
    assert!(word(json!("0x100"), "uint8").is_err());
    assert!(word(json!("-0x1"), "int8").is_err());
    assert!(word(json!(1.5), "uint8").is_err());
    assert!(word(json!(1.0), "uint8").is_err());
    assert!(word(json!(9_007_199_254_740_991u64), "uint64").is_ok());
    assert!(word(json!(9_007_199_254_740_992u64), "uint64").is_err());
    assert!(word(json!(-9_007_199_254_740_992i64), "int64").is_err());
    assert!(word(json!(u64::MAX), "uint64").is_err());
    assert!(word(json!("18446744073709551615"), "uint64").is_ok());
    assert!(word(json!(""), "uint8").is_err());
    assert!(word(json!("1e3"), "uint256").is_err());
    let max = "115792089237316195423570985008687907853269984665640564039457584007913129639935";
    assert_eq!(word(json!(max), "uint256").unwrap(), [0xff; 32]);
    let over = "115792089237316195423570985008687907853269984665640564039457584007913129639936";
    assert!(word(json!(over), "uint256").is_err());
  }

  #[test]
  fn type_names() {
    assert_eq!(integer_type("uint"), Some((false, 256)));
    assert_eq!(integer_type("int64"), Some((true, 64)));
    for bad in ["uint7", "uint264", "uint08", "uint0", "uintx", "int-8"] {
      assert_eq!(integer_type(bad), None, "{bad}");
    }
    assert_eq!(fixed_bytes_size("bytes32"), Some(32));
    assert_eq!(fixed_bytes_size("bytes33"), None);
    assert_eq!(fixed_bytes_size("bytes0"), None);
    assert_eq!(split_array("uint8[2][]"), Some(("uint8[2]", None)));
    assert_eq!(split_array("uint8[2]"), Some(("uint8", Some(2))));
    assert_eq!(split_array("uint8"), None);
    assert_eq!(split_array("uint8[x]"), None);
  }
}
