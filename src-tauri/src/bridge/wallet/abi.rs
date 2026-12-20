// OWNER: wallet-forwarding
//
// Strict Solidity ABI decoding of transaction calldata, for the
// transaction allow-list (transactions.rs) and later the SafeTx and
// MultiSend rules. No ABI crate: the lock file has none, and the subset the
// allow-list needs is small.
//
// Strict means: decode by the rule's function signature, then encode the
// decoded values again and require the result to equal the input byte for
// byte. That one check refuses dirty padding, high bits in narrow integers,
// booleans other than 0/1, non-canonical or overlapping offsets, gaps and
// trailing bytes, so two different byte strings never decode to the same
// call. The website does the same with viem (`decodeFunctionData` then
// `encodeFunctionData`).
//
// Types: `address`, `bool`, `uint8`..`uint256`, `bytes1`..`bytes32`,
// `bytes`, `string` (valid UTF-8 only), `T[]` of any supported `T`
// (`bytes32[][]` included) and tuples `(T,...)`. Nesting is capped at
// `MAX_DEPTH`, and decoding counts values against `MAX_VALUES`, so no input
// can make the decoder recurse or allocate without bound. Signed integers
// and fixed-size arrays `T[k]` are not supported (no rule needs them); a
// signature that uses them does not parse.

use super::crypto;

/// Array and tuple nesting allowed in a type (`bytes32[][]` is 2).
pub const MAX_DEPTH: usize = 4;
/// Values one call may decode to (every element of every array counts).
pub const MAX_VALUES: usize = 4096;
/// Parameters one function may have.
const MAX_PARAMS: usize = 32;

/// A 256-bit unsigned integer, big-endian. `Ord` on the bytes is numeric
/// order, so values compare without floating point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct U256(pub [u8; 32]);

impl U256 {
  pub const ZERO: U256 = U256([0; 32]);
  pub const MAX: U256 = U256([0xff; 32]);

  pub fn from_u64(v: u64) -> Self {
    let mut out = [0u8; 32];
    out[24..].copy_from_slice(&v.to_be_bytes());
    U256(out)
  }

  pub fn is_zero(&self) -> bool {
    self.0 == [0; 32]
  }

  /// The value if it fits in a `u64`.
  pub fn to_u64(self) -> Option<u64> {
    if self.0[..24].iter().any(|b| *b != 0) {
      return None;
    }
    Some(u64::from_be_bytes(self.0[24..].try_into().ok()?))
  }

  /// Bits needed to write the value (0 for zero).
  pub fn bits(&self) -> u32 {
    for (i, b) in self.0.iter().enumerate() {
      if *b != 0 {
        return (32 - i as u32) * 8 - b.leading_zeros();
      }
    }
    0
  }

  fn limbs(&self) -> [u64; 4] {
    // Little-endian limbs.
    let mut out = [0u64; 4];
    for (i, limb) in out.iter_mut().enumerate() {
      let at = 32 - (i + 1) * 8;
      *limb = u64::from_be_bytes(self.0[at..at + 8].try_into().unwrap_or([0; 8]));
    }
    out
  }

  fn from_limbs(limbs: [u64; 4]) -> Self {
    let mut out = [0u8; 32];
    for (i, limb) in limbs.iter().enumerate() {
      let at = 32 - (i + 1) * 8;
      out[at..at + 8].copy_from_slice(&limb.to_be_bytes());
    }
    U256(out)
  }

  /// `self * other`, or `None` above 2^256-1.
  pub fn checked_mul(self, other: U256) -> Option<U256> {
    let (a, b) = (self.limbs(), other.limbs());
    let mut wide = [0u128; 8];
    for (i, x) in a.iter().enumerate() {
      let mut carry = 0u128;
      for (j, y) in b.iter().enumerate() {
        let cur = wide[i + j] + u128::from(*x) * u128::from(*y) + carry;
        wide[i + j] = cur & u128::from(u64::MAX);
        carry = cur >> 64;
      }
      let mut k = i + b.len();
      while carry != 0 && k < wide.len() {
        let cur = wide[k] + carry;
        wide[k] = cur & u128::from(u64::MAX);
        carry = cur >> 64;
        k += 1;
      }
    }
    if wide[4..].iter().any(|w| *w != 0) {
      return None;
    }
    Some(Self::from_limbs([
      wide[0] as u64,
      wide[1] as u64,
      wide[2] as u64,
      wide[3] as u64,
    ]))
  }

  fn checked_add_small(self, v: u64) -> Option<U256> {
    let mut limbs = self.limbs();
    let mut carry = u128::from(v);
    for limb in limbs.iter_mut() {
      let cur = u128::from(*limb) + carry;
      *limb = cur as u64;
      carry = cur >> 64;
    }
    (carry == 0).then(|| Self::from_limbs(limbs))
  }

  /// A plain decimal string (`0` or `[1-9][0-9]*`, at most 78 digits) in
  /// the range; `None` for anything else.
  pub fn from_dec(text: &str) -> Option<U256> {
    let b = text.as_bytes();
    if b.is_empty() || b.len() > 78 || !b.iter().all(u8::is_ascii_digit) {
      return None;
    }
    if b.len() > 1 && b[0] == b'0' {
      return None;
    }
    let ten = U256::from_u64(10);
    b.iter().try_fold(U256::ZERO, |acc, d| {
      acc.checked_mul(ten)?.checked_add_small(u64::from(d - b'0'))
    })
  }

  /// A JSON-RPC quantity: `0x` and lower- or upper-case hex digits, at most
  /// 64 of them. With `minimal`, the form `eth_sendTransaction` requests
  /// must use: lower case, no leading zero (`0x0` for zero).
  pub fn from_quantity(text: &str, minimal: bool) -> Option<U256> {
    let digits = text.strip_prefix("0x")?;
    if digits.is_empty() || digits.len() > 64 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
      return None;
    }
    if minimal
      && ((digits.len() > 1 && digits.starts_with('0'))
        || digits.bytes().any(|b| b.is_ascii_uppercase()))
    {
      return None;
    }
    let padded = format!("{digits:0>64}");
    let bytes: [u8; 32] = crypto::parse_hex_bytes(&format!("0x{padded}"))?
      .try_into()
      .ok()?;
    Some(U256(bytes))
  }

  /// The minimal lower-case quantity (`0x0`, `0x1e`).
  #[cfg(test)]
  pub fn to_quantity(self) -> String {
    let hex = crypto::hex(&self.0);
    let trimmed = hex.trim_start_matches('0');
    if trimmed.is_empty() {
      "0x0".to_owned()
    } else {
      format!("0x{trimmed}")
    }
  }

  /// Decimal text (tests).
  #[cfg(test)]
  pub fn to_dec(self) -> String {
    let mut limbs = self.limbs();
    if limbs == [0; 4] {
      return "0".to_owned();
    }
    let mut digits = Vec::new();
    while limbs != [0; 4] {
      let mut rem = 0u128;
      for limb in limbs.iter_mut().rev() {
        let cur = (rem << 64) | u128::from(*limb);
        *limb = (cur / 10) as u64;
        rem = cur % 10;
      }
      digits.push(b'0' + rem as u8);
    }
    digits.reverse();
    String::from_utf8(digits).unwrap_or_default()
  }
}

/// An ABI type the decoder supports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
  Address,
  Bool,
  /// `uintN`, N in 8..=256 and a multiple of 8.
  Uint(u16),
  /// `bytesN`, N in 1..=32.
  FixedBytes(u8),
  Bytes,
  String,
  /// `T[]`.
  Array(Box<Type>),
  /// `(T,...)`.
  Tuple(Vec<Type>),
}

impl Type {
  /// The canonical type text (`uint256`, never `uint`); `None` for anything
  /// unsupported or nested deeper than `MAX_DEPTH`.
  pub fn parse(text: &str) -> Option<Type> {
    let ty = parse_type(text)?;
    (ty.depth() <= MAX_DEPTH).then_some(ty)
  }

  /// The canonical text, as the selector hashes it.
  pub fn canonical(&self) -> String {
    match self {
      Type::Address => "address".to_owned(),
      Type::Bool => "bool".to_owned(),
      Type::Uint(bits) => format!("uint{bits}"),
      Type::FixedBytes(n) => format!("bytes{n}"),
      Type::Bytes => "bytes".to_owned(),
      Type::String => "string".to_owned(),
      Type::Array(inner) => format!("{}[]", inner.canonical()),
      Type::Tuple(items) => format!(
        "({})",
        items
          .iter()
          .map(Type::canonical)
          .collect::<Vec<_>>()
          .join(",")
      ),
    }
  }

  pub fn is_dynamic(&self) -> bool {
    match self {
      Type::Bytes | Type::String | Type::Array(_) => true,
      Type::Tuple(items) => items.iter().any(Type::is_dynamic),
      _ => false,
    }
  }

  /// Bytes the type takes in its parent's head.
  fn head_size(&self) -> usize {
    match self {
      Type::Tuple(items) if !self.is_dynamic() => items.iter().map(Type::head_size).sum(),
      _ => 32,
    }
  }

  fn depth(&self) -> usize {
    match self {
      Type::Array(inner) => 1 + inner.depth(),
      Type::Tuple(items) => 1 + items.iter().map(Type::depth).max().unwrap_or(0),
      _ => 0,
    }
  }
}

fn parse_type(text: &str) -> Option<Type> {
  if let Some(inner) = text.strip_suffix("[]") {
    return Some(Type::Array(Box::new(parse_type(inner)?)));
  }
  if let Some(body) = text.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
    let items = split_top_level(body)?;
    if items.is_empty() || items.len() > MAX_PARAMS {
      return None;
    }
    return Some(Type::Tuple(
      items
        .into_iter()
        .map(parse_type)
        .collect::<Option<Vec<_>>>()?,
    ));
  }
  let number = |prefix: &str| -> Option<u16> {
    let digits = text.strip_prefix(prefix)?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
      return None;
    }
    digits.parse().ok()
  };
  match text {
    "address" => Some(Type::Address),
    "bool" => Some(Type::Bool),
    "bytes" => Some(Type::Bytes),
    "string" => Some(Type::String),
    _ => {
      if let Some(bits) = number("uint") {
        return (bits % 8 == 0 && (8..=256).contains(&bits)).then_some(Type::Uint(bits));
      }
      if let Some(n) = number("bytes") {
        return (1..=32).contains(&n).then_some(Type::FixedBytes(n as u8));
      }
      None
    }
  }
}

/// Splits `a,(b,c),d[]` at the commas outside parentheses. `""` is no
/// items; an empty item is `None`.
fn split_top_level(text: &str) -> Option<Vec<&str>> {
  if text.is_empty() {
    return Some(Vec::new());
  }
  let mut items = Vec::new();
  let (mut depth, mut start) = (0usize, 0usize);
  for (i, c) in text.char_indices() {
    match c {
      '(' => depth += 1,
      ')' => depth = depth.checked_sub(1)?,
      ',' if depth == 0 => {
        items.push(&text[start..i]);
        start = i + 1;
      }
      _ => {}
    }
  }
  if depth != 0 {
    return None;
  }
  items.push(&text[start..]);
  (!items.iter().any(|s| s.is_empty())).then_some(items)
}

/// A decoded value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
  Address(crypto::Address),
  Bool(bool),
  Uint(U256),
  FixedBytes(Vec<u8>),
  Bytes(Vec<u8>),
  String(String),
  Array(Vec<Value>),
  Tuple(Vec<Value>),
}

/// A function: name, parameter types and the 4-byte selector of its
/// canonical signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function {
  pub name: String,
  pub inputs: Vec<Type>,
  pub selector: [u8; 4],
}

impl Function {
  /// `name(type,...)` in canonical form (no spaces, no parameter names,
  /// `uint256` not `uint`): the text whose keccak-256 gives the selector.
  /// Anything else is `None`, so a table entry cannot carry a signature
  /// that hashes to a different selector than the one written.
  pub fn parse(signature: &str) -> Option<Function> {
    let open = signature.find('(')?;
    let name = &signature[..open];
    let params = signature[open + 1..].strip_suffix(')')?;
    let first = name.bytes().next()?;
    if !(first.is_ascii_alphabetic() || first == b'_')
      || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
      return None;
    }
    let items = split_top_level(params)?;
    if items.len() > MAX_PARAMS {
      return None;
    }
    let inputs = items
      .into_iter()
      .map(Type::parse)
      .collect::<Option<Vec<_>>>()?;
    let function = Function {
      name: name.to_owned(),
      selector: [0; 4],
      inputs,
    };
    let canonical = function.signature();
    if canonical != signature {
      return None;
    }
    let hash = crypto::keccak256(canonical.as_bytes());
    Some(Function {
      selector: [hash[0], hash[1], hash[2], hash[3]],
      ..function
    })
  }

  pub fn signature(&self) -> String {
    format!(
      "{}({})",
      self.name,
      self
        .inputs
        .iter()
        .map(Type::canonical)
        .collect::<Vec<_>>()
        .join(",")
    )
  }

  /// `0x` and 8 lower-case hex digits.
  pub fn selector_hex(&self) -> String {
    format!("0x{}", crypto::hex(&self.selector))
  }

  /// Decodes `data` (selector included) strictly; see the module comment.
  pub fn decode(&self, data: &[u8]) -> Result<Vec<Value>, DecodeError> {
    let Some(body) = data.strip_prefix(&self.selector[..]) else {
      return Err(DecodeError::Selector);
    };
    let values = decode_params(&self.inputs, body)?;
    if encode_params(&self.inputs, &values) != body {
      return Err(DecodeError::NonCanonical);
    }
    Ok(values)
  }

  /// The calldata for `values` (selector included). Values must match the
  /// input types; a mismatch encodes as nothing and so never equals real
  /// calldata. (Tests; the SafeTx and MultiSend checks will use it.)
  #[cfg(test)]
  pub fn encode(&self, values: &[Value]) -> Vec<u8> {
    let mut out = self.selector.to_vec();
    out.extend(encode_params(&self.inputs, values));
    out
  }
}

/// Why calldata did not decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
  /// Shorter than 4 bytes, or another function's selector.
  Selector,
  /// Out of bounds, a length or offset that cannot be right, a narrow
  /// integer with high bits, invalid UTF-8 in a string.
  Malformed,
  /// Decodes, but is not the one canonical encoding of what it decodes to.
  NonCanonical,
  /// More than `MAX_VALUES` values.
  TooLarge,
}

/// Decodes a parameter list (the bytes after the selector), without the
/// re-encoding check. Use `Function::decode` for calldata.
pub fn decode_params(types: &[Type], data: &[u8]) -> Result<Vec<Value>, DecodeError> {
  let mut decoder = Decoder { values: 0 };
  decoder.sequence(types.iter(), data)
}

struct Decoder {
  values: usize,
}

/// The 32-byte word at `at`.
fn word(data: &[u8], at: usize) -> Result<&[u8; 32], DecodeError> {
  data
    .get(at..at.checked_add(32).ok_or(DecodeError::Malformed)?)
    .and_then(|w| w.try_into().ok())
    .ok_or(DecodeError::Malformed)
}

/// A word read as a length or offset: at most `limit`.
fn small(data: &[u8], at: usize, limit: usize) -> Result<usize, DecodeError> {
  let value = U256(*word(data, at)?)
    .to_u64()
    .and_then(|v| usize::try_from(v).ok())
    .ok_or(DecodeError::Malformed)?;
  if value > limit {
    return Err(DecodeError::Malformed);
  }
  Ok(value)
}

/// Bytes the smallest encoding of a `ty` element takes in an array's
/// element area (bounds a claimed array length by the data left).
fn min_element_size(ty: &Type) -> usize {
  ty.head_size().max(32)
}

impl Decoder {
  /// A sequence of values encoded as a tuple starting at `data[0]`
  /// (heads first, dynamic values at offsets from `data[0]`).
  fn sequence<'t>(
    &mut self,
    types: impl Iterator<Item = &'t Type>,
    data: &[u8],
  ) -> Result<Vec<Value>, DecodeError> {
    let mut out = Vec::new();
    let mut head = 0usize;
    for ty in types {
      if ty.is_dynamic() {
        let offset = small(data, head, data.len())?;
        out.push(self.value(ty, &data[offset..])?);
        head += 32;
      } else {
        let rest = data.get(head..).ok_or(DecodeError::Malformed)?;
        out.push(self.value(ty, rest)?);
        head += ty.head_size();
      }
    }
    Ok(out)
  }

  /// One value whose encoding starts at `data[0]`.
  fn value(&mut self, ty: &Type, data: &[u8]) -> Result<Value, DecodeError> {
    self.values += 1;
    if self.values > MAX_VALUES {
      return Err(DecodeError::TooLarge);
    }
    Ok(match ty {
      Type::Address => {
        let w = word(data, 0)?;
        let mut a = [0u8; 20];
        a.copy_from_slice(&w[12..]);
        Value::Address(a)
      }
      Type::Bool => Value::Bool(word(data, 0)?.iter().any(|b| *b != 0)),
      Type::Uint(bits) => {
        let v = U256(*word(data, 0)?);
        if v.bits() > u32::from(*bits) {
          return Err(DecodeError::Malformed);
        }
        Value::Uint(v)
      }
      Type::FixedBytes(n) => Value::FixedBytes(word(data, 0)?[..usize::from(*n)].to_vec()),
      Type::Bytes | Type::String => {
        let len = small(data, 0, data.len().saturating_sub(32))?;
        let bytes = data[32..32 + len].to_vec();
        if *ty == Type::String {
          Value::String(String::from_utf8(bytes).map_err(|_| DecodeError::Malformed)?)
        } else {
          Value::Bytes(bytes)
        }
      }
      Type::Array(inner) => {
        let rest = data.get(32..).ok_or(DecodeError::Malformed)?;
        let len = small(data, 0, rest.len() / min_element_size(inner))?;
        if self.values + len > MAX_VALUES {
          return Err(DecodeError::TooLarge);
        }
        Value::Array(self.sequence(std::iter::repeat_n(inner.as_ref(), len), rest)?)
      }
      Type::Tuple(items) => Value::Tuple(self.sequence(items.iter(), data)?),
    })
  }
}

fn pad32(len: usize) -> usize {
  len.div_ceil(32) * 32
}

fn encode_value(ty: &Type, value: &Value, out: &mut Vec<u8>) -> bool {
  match (ty, value) {
    (Type::Address, Value::Address(a)) => {
      out.extend([0u8; 12]);
      out.extend(a);
    }
    (Type::Bool, Value::Bool(b)) => {
      out.extend([0u8; 31]);
      out.push(u8::from(*b));
    }
    (Type::Uint(_), Value::Uint(v)) => out.extend(v.0),
    (Type::FixedBytes(n), Value::FixedBytes(b)) if b.len() == usize::from(*n) => {
      out.extend(b);
      out.resize(out.len() + 32 - b.len(), 0);
    }
    (Type::Bytes, Value::Bytes(b)) => encode_dynamic_bytes(b, out),
    (Type::String, Value::String(s)) => encode_dynamic_bytes(s.as_bytes(), out),
    (Type::Array(inner), Value::Array(items)) => {
      out.extend(U256::from_u64(items.len() as u64).0);
      let types: Vec<&Type> = std::iter::repeat_n(inner.as_ref(), items.len()).collect();
      return encode_sequence(&types, items, out);
    }
    (Type::Tuple(types), Value::Tuple(items)) => {
      let types: Vec<&Type> = types.iter().collect();
      return encode_sequence(&types, items, out);
    }
    _ => return false,
  }
  true
}

fn encode_dynamic_bytes(bytes: &[u8], out: &mut Vec<u8>) {
  out.extend(U256::from_u64(bytes.len() as u64).0);
  out.extend(bytes);
  out.resize(out.len() + pad32(bytes.len()) - bytes.len(), 0);
}

fn encode_sequence(types: &[&Type], values: &[Value], out: &mut Vec<u8>) -> bool {
  if types.len() != values.len() {
    return false;
  }
  let head_len: usize = types.iter().map(|t| t.head_size()).sum();
  let mut head = Vec::with_capacity(head_len);
  let mut tail = Vec::new();
  for (ty, value) in types.iter().zip(values) {
    if ty.is_dynamic() {
      head.extend(U256::from_u64((head_len + tail.len()) as u64).0);
      if !encode_value(ty, value, &mut tail) {
        return false;
      }
    } else if !encode_value(ty, value, &mut head) {
      return false;
    }
  }
  out.extend(head);
  out.extend(tail);
  true
}

/// Encodes a parameter list (no selector). A value that does not match its
/// type gives an empty result.
pub fn encode_params(types: &[Type], values: &[Value]) -> Vec<u8> {
  let refs: Vec<&Type> = types.iter().collect();
  let mut out = Vec::new();
  if encode_sequence(&refs, values, &mut out) {
    out
  } else {
    Vec::new()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn f(sig: &str) -> Function {
    Function::parse(sig).unwrap_or_else(|| panic!("{sig}"))
  }

  fn hex(text: &str) -> Vec<u8> {
    let compact: String = text.split_whitespace().collect();
    crypto::parse_hex_bytes(&format!("0x{compact}")).unwrap()
  }

  fn w(n: u64) -> String {
    crypto::hex(&U256::from_u64(n).0)
  }

  #[test]
  fn selectors_are_keccak_of_the_canonical_signature() {
    for (sig, selector) in [
      ("transfer(address,uint256)", "0xa9059cbb"),
      ("approve(address,uint256)", "0x095ea7b3"),
      (
        "registerDelegationAddress(address,address,uint256,uint256,bool,uint256)",
        "0x2a243ce7",
      ),
      (
        "mint(address,uint256,uint32,bytes32[],address)",
        "0xfa2b068f",
      ),
      (
        "mintBatch(address,uint256,uint16,uint32[],bytes32[][],address)",
        "0x26c858a4",
      ),
      (
        "registerSchema(string,(uint16,bytes32,bytes32),bytes,bytes)",
        "0xdad47848",
      ),
      ("multiSend(bytes)", "0x8d80ff0a"),
      ("freeze()", "0x62a5af3b"),
    ] {
      assert_eq!(f(sig).selector_hex(), selector, "{sig}");
    }
  }

  #[test]
  fn signatures_must_be_canonical_and_supported() {
    for bad in [
      "transfer(address,uint)",
      "transfer(address, uint256)",
      "transfer(address to,uint256)",
      "transfer(address,int256)",
      "transfer(address,uint256[2])",
      "transfer(address,uint7)",
      "transfer(address,uint264)",
      "transfer(address,uint08)",
      "transfer(address,bytes0)",
      "transfer(address,bytes33)",
      "transfer(address,)",
      "transfer(,address)",
      "transfer((address)",
      "transfer(address))",
      "transfer(())",
      "1transfer(address)",
      "trans-fer(address)",
      "(address)",
      "transfer",
      "transfer(uint256[][][][][])",
      "transfer((((((uint256))))))",
    ] {
      assert!(Function::parse(bad).is_none(), "{bad}");
    }
    assert!(Function::parse("transfer(uint256[][][][])").is_some());
    assert!(Function::parse("f((uint16,bytes32)[])").is_some());
    assert!(Function::parse("f()").is_some());
  }

  #[test]
  fn round_trips_static_and_dynamic_values() {
    let func = f(
      "t(address,bool,uint32,bytes4,bytes,string,uint256[],bytes32[][],(uint16,bytes32,bytes32))",
    );
    let values = vec![
      Value::Address([0x11; 20]),
      Value::Bool(true),
      Value::Uint(U256::from_u64(0xffff_ffff)),
      Value::FixedBytes(vec![0xde, 0xad, 0xbe, 0xef]),
      Value::Bytes(vec![1, 2, 3]),
      Value::String("Grüße".to_owned()),
      Value::Array(vec![Value::Uint(U256::from_u64(7)), Value::Uint(U256::MAX)]),
      Value::Array(vec![
        Value::Array(vec![Value::FixedBytes(vec![0xaa; 32])]),
        Value::Array(vec![]),
      ]),
      Value::Tuple(vec![
        Value::Uint(U256::from_u64(2)),
        Value::FixedBytes(vec![0x01; 32]),
        Value::FixedBytes(vec![0x02; 32]),
      ]),
    ];
    let data = func.encode(&values);
    assert_eq!(func.decode(&data).unwrap(), values);
  }

  /// A known encoding (Solidity docs style): `f(uint256,uint32[],bytes10,bytes)`.
  #[test]
  fn matches_a_hand_written_encoding() {
    let func = f("f(uint256,uint32[],bytes10,bytes)");
    let body = hex(&format!(
      "{} {} {} {} {} {} {} {} {}",
      w(0x123),
      w(0x80),
      "3132333435363738393000000000000000000000000000000000000000000000",
      w(0xe0),
      w(2),
      w(0x456),
      w(0x789),
      w(13),
      "48656c6c6f2c20776f726c642100000000000000000000000000000000000000",
    ));
    let mut data = func.selector.to_vec();
    data.extend(&body);
    let values = func.decode(&data).unwrap();
    assert_eq!(values[0], Value::Uint(U256::from_u64(0x123)));
    assert_eq!(
      values[1],
      Value::Array(vec![
        Value::Uint(U256::from_u64(0x456)),
        Value::Uint(U256::from_u64(0x789))
      ])
    );
    assert_eq!(values[2], Value::FixedBytes(b"1234567890".to_vec()));
    assert_eq!(values[3], Value::Bytes(b"Hello, world!".to_vec()));
    assert_eq!(func.encode(&values), data);
  }

  #[test]
  fn refuses_every_non_canonical_encoding() {
    let func = f("g(address,bool,uint32,bytes4,bytes)");
    let good = func.encode(&[
      Value::Address([0x22; 20]),
      Value::Bool(false),
      Value::Uint(U256::from_u64(5)),
      Value::FixedBytes(vec![1, 2, 3, 4]),
      Value::Bytes(vec![9; 3]),
    ]);
    assert!(func.decode(&good).is_ok());
    let edit = |at: usize, byte: u8| {
      let mut d = good.clone();
      d[4 + at] = byte;
      func.decode(&d)
    };
    // Dirty address padding, bool 2, uint32 high bits, bytes4 padding,
    // bytes padding, an offset that points elsewhere.
    assert_eq!(edit(0, 1), Err(DecodeError::NonCanonical));
    assert_eq!(edit(63, 2), Err(DecodeError::NonCanonical));
    assert_eq!(edit(64 + 27, 1), Err(DecodeError::Malformed));
    assert_eq!(edit(96 + 31, 1), Err(DecodeError::NonCanonical));
    assert_eq!(edit(160 + 32 + 31, 1), Err(DecodeError::NonCanonical));
    // The same tail one word further on, with a gap before it.
    let mut moved = good[..4 + 160].to_vec();
    moved[4 + 128 + 31] = 0xc0;
    moved.extend([0u8; 32]);
    moved.extend(&good[4 + 160..]);
    assert_eq!(func.decode(&moved), Err(DecodeError::NonCanonical));
    // Trailing bytes, a missing word, a cut padding.
    let mut longer = good.clone();
    longer.push(0);
    assert_eq!(func.decode(&longer), Err(DecodeError::NonCanonical));
    let mut extra_word = good.clone();
    extra_word.extend([0u8; 32]);
    assert_eq!(func.decode(&extra_word), Err(DecodeError::NonCanonical));
    assert!(func.decode(&good[..good.len() - 1]).is_err());
    assert!(func.decode(&good[..100]).is_err());
    // Wrong selector, too short.
    let mut other = good.clone();
    other[0] ^= 1;
    assert_eq!(func.decode(&other), Err(DecodeError::Selector));
    assert_eq!(func.decode(&good[..3]), Err(DecodeError::Selector));
  }

  #[test]
  fn two_dynamic_values_sharing_one_offset_are_refused() {
    let func = f("h(bytes,bytes)");
    let body = hex(&format!(
      "{} {} {} {}",
      w(64),
      w(64),
      w(1),
      "ab".to_owned() + &"00".repeat(31)
    ));
    let mut data = func.selector.to_vec();
    data.extend(&body);
    // Both decode to 0xab, but the canonical encoding has two tails.
    assert_eq!(func.decode(&data), Err(DecodeError::NonCanonical));
  }

  #[test]
  fn lengths_and_offsets_are_bounded() {
    let func = f("k(uint256[])");
    // A huge claimed length with no data: refused before allocating.
    for len in [u64::MAX, 1 << 40, 4097, 2] {
      let data = [
        func.selector.to_vec(),
        hex(&format!("{} {}", w(32), w(len))),
      ]
      .concat();
      assert_eq!(func.decode(&data), Err(DecodeError::Malformed), "{len}");
    }
    let mut big_word = func.selector.to_vec();
    big_word.extend([0xff; 32]);
    assert_eq!(func.decode(&big_word), Err(DecodeError::Malformed));
    // More values than MAX_VALUES, all present: TooLarge.
    let n = MAX_VALUES as u64;
    let mut data = func.selector.to_vec();
    data.extend(hex(&format!("{} {}", w(32), w(n))));
    data.extend(vec![0u8; 32 * MAX_VALUES]);
    assert_eq!(func.decode(&data), Err(DecodeError::TooLarge));
    // Nested arrays: each inner offset must stay inside.
    let nested = f("m(bytes32[][])");
    let data = [
      nested.selector.to_vec(),
      hex(&format!("{} {} {}", w(32), w(1), w(0xffff))),
    ]
    .concat();
    assert_eq!(nested.decode(&data), Err(DecodeError::Malformed));
  }

  #[test]
  fn strings_must_be_utf8() {
    let func = f("s(string)");
    let mut data = func.encode(&[Value::String("ok".into())]);
    let at = data.len() - 32;
    data[at] = 0xff;
    assert_eq!(func.decode(&data), Err(DecodeError::Malformed));
  }

  #[test]
  fn never_panics_on_random_input() {
    let funcs = [
      f("a(address,uint256,uint32,bytes32[],address)"),
      f("b(address,uint256,uint16,uint32[],bytes32[][],address)"),
      f("c(uint256,uint256,uint256,string,address,bytes32[],address,uint256)"),
      f("d(string,(uint16,bytes32,bytes32),bytes,bytes)"),
      f("e(address[],address[],uint256[],uint256[],bool[],uint256[])"),
    ];
    let mut state = 0x6529_abcd_ef01_2345u64;
    let mut next = || {
      state ^= state << 13;
      state ^= state >> 7;
      state ^= state << 17;
      state
    };
    for round in 0..3000 {
      let func = &funcs[round % funcs.len()];
      let mut data = func.selector.to_vec();
      let words = (next() % 24) as usize;
      for _ in 0..words {
        let mut word = [0u8; 32];
        match next() % 4 {
          // Small numbers look like offsets and lengths.
          0 => word[31] = (next() % 0x200) as u8,
          1 => word[30..].copy_from_slice(&((next() % 0x400) as u16).to_be_bytes()),
          2 => word.iter_mut().for_each(|b| *b = next() as u8),
          _ => {}
        }
        data.extend(word);
      }
      if next() % 3 == 0 && !data.is_empty() {
        let cut = (next() as usize) % data.len();
        data.truncate(cut);
      }
      if let Ok(values) = func.decode(&data) {
        assert_eq!(func.encode(&values), data);
      }
    }
  }

  #[test]
  fn u256_arithmetic_and_text() {
    assert_eq!(U256::from_dec("0"), Some(U256::ZERO));
    assert_eq!(
      U256::from_dec("64060588800").unwrap().to_u64(),
      Some(64_060_588_800)
    );
    let max = "115792089237316195423570985008687907853269984665640564039457584007913129639935";
    assert_eq!(U256::from_dec(max), Some(U256::MAX));
    assert_eq!(U256::MAX.to_dec(), max);
    assert_eq!(
      U256::from_dec(
        "115792089237316195423570985008687907853269984665640564039457584007913129639936"
      ),
      None
    );
    for bad in ["", "01", "-1", "1.0", "1e3", " 1", "0x1"] {
      assert_eq!(U256::from_dec(bad), None, "{bad}");
    }
    assert_eq!(U256::from_quantity("0x0", true), Some(U256::ZERO));
    assert_eq!(U256::from_quantity("0x1e", true), Some(U256::from_u64(30)));
    for bad in [
      "0x",
      "0x01",
      "0x1E",
      "1e",
      "0x0g",
      &format!("0x1{}", "0".repeat(64)),
    ] {
      assert_eq!(U256::from_quantity(bad, true), None, "{bad}");
    }
    assert_eq!(
      U256::from_quantity("0x01E", false),
      Some(U256::from_u64(30))
    );
    assert_eq!(U256::from_u64(30).to_quantity(), "0x1e");
    assert_eq!(U256::ZERO.to_quantity(), "0x0");
    let eth = U256::from_dec("1000000000000000000").unwrap();
    assert_eq!(
      eth.checked_mul(U256::from_u64(100)).unwrap().to_dec(),
      "100000000000000000000"
    );
    assert_eq!(U256::MAX.checked_mul(U256::from_u64(2)), None);
    assert_eq!(U256::MAX.checked_mul(U256::from_u64(1)), Some(U256::MAX));
    // Carries across every limb: 10^38 * 10^38 = 10^76 (< 2^256 < 10^78).
    let e38 = U256::from_dec(&format!("1{}", "0".repeat(38))).unwrap();
    assert_eq!(
      e38.checked_mul(e38).unwrap().to_dec(),
      format!("1{}", "0".repeat(76))
    );
    let e39 = U256::from_dec(&format!("1{}", "0".repeat(39))).unwrap();
    assert_eq!(e39.checked_mul(e39), None);
    let mut two_128 = [0u8; 32];
    two_128[15] = 1;
    let mut two_127 = [0u8; 32];
    two_127[16] = 0x80;
    let mut two_255 = [0u8; 32];
    two_255[0] = 0x80;
    assert_eq!(
      U256(two_128).checked_mul(U256(two_127)),
      Some(U256(two_255))
    );
    assert_eq!(U256(two_128).checked_mul(U256(two_128)), None);
    assert!(U256::from_u64(2) > U256::from_u64(1));
    assert!(U256::MAX > eth);
    assert_eq!(U256::from_u64(255).bits(), 8);
    assert_eq!(U256::from_u64(256).bits(), 9);
    assert_eq!(U256::ZERO.bits(), 0);
    assert_eq!(U256::MAX.bits(), 256);
  }
}
