// OWNER: wallet-forwarding
//
// `eth_signTypedData_v4` for Safe transactions (Wallet Complete step 3):
// a signer of a pinned Safe approves 6529 Provenance governance calls on
// the registries that Safe owns. The website's
// `lib/desktop/wallet-safe-tx/` is the source of truth; `table()` mirrors it
// and tests.rs checks it against the website's dump
// (`testdata/website-safetx.json`) and shared vectors. The `safeTx`
// capability is the SHA-256 of the canonical table, so a website and a host
// with different tables refuse Safe transactions.
//
// schemas.rs matches the SafeTx schema exactly per pinned Safe (domain
// `{chainId, verifyingContract}` with the Safe's EIP-55 address). This module
// then checks the message:
// - `value`, `safeTxGas`, `baseGas`, `gasPrice` are the string "0";
//   `gasToken`, `refundReceiver` the zero address; `nonce` a decimal string
//   up to 2^53-1; `to` an address; `data` hex;
// - `operation` 0: `to` is a registry the Safe owns (pinned), `data` one
//   governance call (transactions.rs rule format, decoded strictly);
// - `operation` 1: `to` is the chain's MultiSendCallOnly and `data` is
//   `multiSend(bytes)` (strict ABI), whose packed transactions
//   (`uint8 op | address to | uint256 value | uint256 len | bytes data`, no
//   bytes left over, 2 to 16 of them) are each op 0, value 0, to such a
//   registry, one governance call that is not single-call-only.
// The signature returned is checked against the EIP-712 digest the host
// computed itself (forwarder.rs), as for every typed-data request.

use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use super::abi::{Function, U256};
use super::contract::MAX_TYPED_DATA_CHARS;
use super::crypto::{self, Address};
use super::transactions::{self, RuleSet, Transaction};

const SEPOLIA: u64 = 11_155_111;
/// Inner calls of one MultiSend batch.
pub const MIN_BATCH: usize = 2;
pub const MAX_BATCH: usize = 16;
/// 2^53-1: a nonce the website reads exactly.
const MAX_NONCE: u64 = 9_007_199_254_740_991;

/// A pinned Safe: chain, EIP-55 Safe address (the exact domain value),
/// lower-case MultiSendCallOnly, lower-case registries it owns.
pub struct Pin {
  pub chain_id: u64,
  pub safe: &'static str,
  pub multi_send_call_only: &'static str,
  pub registries: &'static [&'static str],
}

/// Sepolia: the 2-of-3 test Safe (v1.4.1) and the two registries it owns
/// (6529-provenance tag v1.0.0-rc.1, `docs/deployments.md`).
pub const PINS: [Pin; 1] = [Pin {
  chain_id: SEPOLIA,
  safe: "0x87BD1Be4FbDEf9251C318b4870542217AA2AdB68",
  multi_send_call_only: "0x9641d764fc13c8b624c04430c7356c1c7c8102e2",
  registries: &[
    "0x0e289576c7565d29018134517309668946ffc912",
    "0xee91c45a1893fbb45ce8eea170ef05d8d85bb850",
  ],
}];

/// Governance calls a Safe transaction may carry only on its own.
pub const SINGLE_CALL_ONLY: [&str; 7] = [
  "governance.deleteVersion",
  "governance.deleteVersions",
  "governance.deleteSubject",
  "governance.freeze",
  "governance.declareSuccessor",
  "governance.transferOwnership",
  "governance.acceptOwnership",
];

/// The SafeTx struct fields, in order.
pub const FIELDS: [(&str, &str); 10] = [
  ("to", "address"),
  ("value", "uint256"),
  ("data", "bytes"),
  ("operation", "uint8"),
  ("safeTxGas", "uint256"),
  ("baseGas", "uint256"),
  ("gasPrice", "uint256"),
  ("gasToken", "address"),
  ("refundReceiver", "address"),
  ("nonce", "uint256"),
];

/// `{"SafeTx": [...]}` for schemas.rs.
pub fn types() -> Value {
  json!({ "SafeTx": FIELDS.iter().map(|(n, t)| json!({ "name": n, "type": t })).collect::<Vec<_>>() })
}

/// The governance calls on one registry (website `governanceRules`).
fn governance_rules(chain_id: u64, to: &str) -> Vec<Value> {
  use transactions::{any, hash_ref, rule, zero_value};
  let literal = || json!({ "readableAscii": true });
  let cid = || json!({ "lenMax": 128 });
  let not_zero = || json!({ "notZero": true });
  let high = || json!("high");
  let r = |id: &str, sig: &str, args: Vec<(&str, Value)>, risk: Value| {
    rule(id, chain_id, to, Some(sig), args, zero_value(), risk)
  };
  vec![
    r(
      "governance.registerCanonicalization",
      "registerCanonicalization(string,bytes)",
      vec![("literal", literal()), ("specCid", cid())],
      json!("normal"),
    ),
    r(
      "governance.registerRecordType",
      "registerRecordType(string)",
      vec![("literal", literal())],
      json!("normal"),
    ),
    {
      let mut schema = r(
        "governance.registerSchema",
        "registerSchema(string,(uint16,bytes32,bytes32),bytes,bytes)",
        vec![
          ("literal", literal()),
          ("documentHash", any()),
          ("cid", cid()),
          ("document", json!({ "emptyBytes": true })),
        ],
        json!("normal"),
      );
      // The HashRef argument with its fields' rules.
      if let Some(arg) = schema["args"].get_mut(1) {
        *arg = hash_ref("documentHash");
      }
      schema
    },
    r(
      "governance.setPublisher",
      "setPublisher(address,bool)",
      vec![("publisher", not_zero()), ("authorized", any())],
      json!({ "highIf": [{ "arg": "authorized", "is": { "equals": true } }] }),
    ),
    r(
      "governance.deleteVersion",
      "deleteVersion(bytes32,uint32,bytes32)",
      vec![
        ("subjectId", not_zero()),
        ("version", not_zero()),
        ("reasonDigest", any()),
      ],
      high(),
    ),
    r(
      "governance.deleteVersions",
      "deleteVersions(bytes32,uint32,uint32,bytes32)",
      vec![
        ("subjectId", not_zero()),
        ("fromVersion", not_zero()),
        ("toVersion", not_zero()),
        ("reasonDigest", any()),
      ],
      high(),
    ),
    r(
      "governance.deleteSubject",
      "deleteSubject(bytes32,bytes32)",
      vec![("subjectId", not_zero()), ("reasonDigest", any())],
      high(),
    ),
    r("governance.freeze", "freeze()", vec![], high()),
    r(
      "governance.declareSuccessor",
      "declareSuccessor(address)",
      vec![("successorRegistry", not_zero())],
      high(),
    ),
    r(
      "governance.transferOwnership",
      "transferOwnership(address)",
      vec![("newOwner", not_zero())],
      high(),
    ),
    r(
      "governance.acceptOwnership",
      "acceptOwnership()",
      vec![],
      high(),
    ),
  ]
}

/// Every pinned registry's governance rules, as a `{v, rules}` table.
fn governance_table() -> Value {
  let mut rules: Vec<Value> = PINS
    .iter()
    .flat_map(|pin| {
      pin
        .registries
        .iter()
        .flat_map(move |registry| governance_rules(pin.chain_id, registry))
    })
    .collect();
  transactions::sort_rules(&mut rules);
  json!({ "v": transactions::TABLE_VERSION, "rules": rules })
}

/// The SafeTx table in the website's form (`safeTxTable()`).
pub fn table() -> Value {
  json!({
    "v": 1,
    "primaryType": "SafeTx",
    "fields": FIELDS.iter().map(|(n, t)| json!({ "name": n, "type": t })).collect::<Vec<_>>(),
    "batch": { "min": MIN_BATCH, "max": MAX_BATCH },
    "singleCallOnly": SINGLE_CALL_ONLY,
    "pins": PINS.iter().map(|pin| json!({
      "chainId": pin.chain_id,
      "safe": pin.safe,
      "multiSendCallOnly": pin.multi_send_call_only,
      "registries": pin.registries,
    })).collect::<Vec<_>>(),
    "rules": governance_table()["rules"].clone(),
  })
}

/// `safeTx` for `capabilities()`: lower-case hex SHA-256 of the canonical
/// table.
pub fn safe_tx_hash() -> &'static str {
  static HASH: OnceLock<String> = OnceLock::new();
  HASH.get_or_init(|| {
    crypto::hex(&crypto::sha256(
      transactions::canonical_json(&table()).as_bytes(),
    ))
  })
}

fn governance() -> Option<&'static RuleSet> {
  static RULES: OnceLock<Option<RuleSet>> = OnceLock::new();
  RULES
    .get_or_init(|| RuleSet::parse(&governance_table()).ok())
    .as_ref()
}

/// Tests: the governance table parses.
#[cfg(test)]
pub fn governance_problem() -> Option<String> {
  RuleSet::parse(&governance_table()).err()
}

/// The pin whose Safe is `safe` (exact EIP-55 text) on `chain_id` (tests).
#[cfg(test)]
pub fn pin_for(chain_id: u64, safe: &str) -> Option<&'static Pin> {
  PINS
    .iter()
    .find(|p| p.chain_id == chain_id && p.safe == safe)
}

fn address_of(text: &str) -> Option<Address> {
  crypto::parse_address(text)
}

fn is_zero_address(value: Option<&Value>) -> bool {
  value
    .and_then(Value::as_str)
    .and_then(address_of)
    .is_some_and(|a| a == [0u8; 20])
}

/// A nonce: `0` or `[1-9][0-9]*`, at most 2^53-1.
fn nonce(value: Option<&Value>) -> Option<u64> {
  let text = value?.as_str()?;
  let bytes = text.as_bytes();
  if bytes.is_empty() || bytes.len() > 16 || !bytes.iter().all(u8::is_ascii_digit) {
    return None;
  }
  if bytes.len() > 1 && bytes[0] == b'0' {
    return None;
  }
  text.parse::<u64>().ok().filter(|n| *n <= MAX_NONCE)
}

/// Whether a call to `to` with `data` is a governance call on a registry
/// of `pin`; `Some(rule id)` when it is.
fn governance_call(pin: &Pin, to: &Address, data: &[u8]) -> Option<&'static str> {
  let registry = pin
    .registries
    .iter()
    .find(|r| address_of(r).as_ref() == Some(to))?;
  let safe = address_of(pin.safe)?;
  let tx = Transaction {
    chain_id: pin.chain_id,
    from: safe,
    to: address_of(registry)?,
    data: data.to_vec(),
    value: U256::ZERO,
  };
  governance()?.check(&tx).ok().map(|allowed| allowed.rule_id)
}

/// A packed MultiSend transaction.
#[derive(Debug, PartialEq, Eq)]
pub struct Packed {
  pub operation: u8,
  pub to: Address,
  pub value: U256,
  pub data: Vec<u8>,
}

/// The packed transactions in `multiSend(bytes)` calldata: the calldata
/// must be the strict ABI encoding, and the packed bytes must parse with
/// nothing left over.
pub fn decode_multi_send(data: &[u8]) -> Option<Vec<Packed>> {
  let function = Function::parse("multiSend(bytes)")?;
  let values = function.decode(data).ok()?;
  let [super::abi::Value::Bytes(packed)] = values.as_slice() else {
    return None;
  };
  let mut out = Vec::new();
  let mut at = 0usize;
  while at < packed.len() {
    let header = packed.get(at..at.checked_add(85)?)?;
    let operation = header[0];
    let to: Address = header[1..21].try_into().ok()?;
    let value = U256(header[21..53].try_into().ok()?);
    let len = U256(header[53..85].try_into().ok()?).to_u64()?;
    let len = usize::try_from(len).ok()?;
    at += 85;
    let body = packed.get(at..at.checked_add(len)?)?;
    out.push(Packed {
      operation,
      to,
      value,
      data: body.to_vec(),
    });
    at += len;
  }
  Some(out)
}

/// Why a SafeTx message was refused (one word for every rule).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafeTxRuleFailed;

/// Checks a SafeTx message for the pin its domain matched; the governance
/// rule id of each call, in order.
pub fn check(
  pin: &Pin,
  message: &Map<String, Value>,
) -> Result<Vec<&'static str>, SafeTxRuleFailed> {
  let fail = Err(SafeTxRuleFailed);
  if message.len() != FIELDS.len() || !FIELDS.iter().all(|(n, _)| message.contains_key(*n)) {
    return fail;
  }
  let zero = |k: &str| message.get(k).and_then(Value::as_str) == Some("0");
  let fields_ok = zero("value")
    && zero("safeTxGas")
    && zero("baseGas")
    && zero("gasPrice")
    && is_zero_address(message.get("gasToken"))
    && is_zero_address(message.get("refundReceiver"))
    && nonce(message.get("nonce")).is_some();
  if !fields_ok {
    return fail;
  }
  let Some(to) = message
    .get("to")
    .and_then(Value::as_str)
    .and_then(address_of)
  else {
    return fail;
  };
  // The request's typed data is already capped at MAX_TYPED_DATA_CHARS
  // (contract.rs), so `data` is at most half of that; checked here too so
  // this module never decodes more than that on its own.
  let Some(data) = message
    .get("data")
    .and_then(Value::as_str)
    .filter(|hex| hex.len() <= MAX_TYPED_DATA_CHARS)
    .and_then(crypto::parse_hex_bytes)
  else {
    return fail;
  };
  let operation = match message.get("operation") {
    Some(Value::Number(n)) => n.as_u64(),
    _ => None,
  };
  match operation {
    Some(0) => governance_call(pin, &to, &data)
      .map(|id| vec![id])
      .ok_or(SafeTxRuleFailed),
    Some(1) if address_of(pin.multi_send_call_only) == Some(to) => {
      let packed = decode_multi_send(&data).ok_or(SafeTxRuleFailed)?;
      if !(MIN_BATCH..=MAX_BATCH).contains(&packed.len()) {
        return fail;
      }
      let mut ids = Vec::with_capacity(packed.len());
      for call in &packed {
        if call.operation != 0 || !call.value.is_zero() {
          return fail;
        }
        let id = governance_call(pin, &call.to, &call.data).ok_or(SafeTxRuleFailed)?;
        if SINGLE_CALL_ONLY.contains(&id) {
          return fail;
        }
        ids.push(id);
      }
      Ok(ids)
    }
    _ => fail,
  }
}

#[test]
fn safe_tx_accepts_standalone_publisher_grants_and_revocations_on_each_registry() {
  use super::abi::Value as AbiValue;

  let function = Function::parse("setPublisher(address,bool)").unwrap();
  let zero = format!("0x{}", "0".repeat(40));
  for pin in &PINS {
    for registry in pin.registries {
      for authorized in [true, false] {
        let data = function.encode(&[AbiValue::Address([1; 20]), AbiValue::Bool(authorized)]);
        let message = json!({
          "to": registry,
          "value": "0",
          "data": format!("0x{}", crypto::hex(&data)),
          "operation": 0,
          "safeTxGas": "0",
          "baseGas": "0",
          "gasPrice": "0",
          "gasToken": zero,
          "refundReceiver": zero,
          "nonce": "1",
        });
        assert_eq!(
          check(pin, message.as_object().unwrap()),
          Ok(vec!["governance.setPublisher"])
        );
      }
    }
  }
}
