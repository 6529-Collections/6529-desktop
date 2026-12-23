// OWNER: wallet-forwarding
//
// Tests for the host side of wallet forwarding: the website contract's
// vectors (testdata/vectors.json, made with the website's
// lib/desktop/walletForwarding.ts rules and viem; see
// testdata/gen-vectors.mjs), every refusal path, the return link's single
// use, and that nothing secret leaves the forwarder.
//
// Keys: the public Hardhat/Anvil development keys 0 (envelope signer) and 1
// (the "browser wallet"), the same as the website's tests. Never funded.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Map, Value};

use super::abi;
use super::contract::{
  self, parse_request, parse_result_head, BridgeCode, BridgeResponse, Envelope, Problem,
  RequestInput, ResultBody, ResultFailure,
};
use super::crypto::{self, Address, RequestSigner};
use super::eip712;
use super::forwarder::{
  DropCounts, DropReason, Forwarder, Host, ReturnOutcome, LATE_WINDOW, MAX_PENDING, MAX_REOPENS,
  REOPEN_INTERVAL,
};
use super::market;
use super::messages::{self, MessageContext, MessageVerdict, MESSAGE_FORMATS};
use super::network;
use super::rpc::{TxCheck, TxVerifier, Verdict};
use super::safe_tx;
use super::schemas;
use super::transactions;

const SHELL_KEY: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
const WALLET_KEY: &str = "59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d";
const ID: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const ORIGIN: &str = "http://localhost:6529";
const CHAINS: [u64; 1] = [1];

fn vectors() -> Value {
  serde_json::from_str(include_str!("testdata/vectors.json")).unwrap()
}

fn secret(hex: &str) -> [u8; 32] {
  crypto::parse_hex_bytes(&format!("0x{hex}"))
    .unwrap()
    .try_into()
    .unwrap()
}

fn shell_signer() -> RequestSigner {
  RequestSigner::from_secret(&secret(SHELL_KEY))
}

/// The browser wallet: signs digests with the Hardhat account 1 key.
fn wallet_sign(digest: &[u8; 32]) -> String {
  sign_with(WALLET_KEY, digest)
}

fn sign_with(key_hex: &str, digest: &[u8; 32]) -> String {
  let key = k256::ecdsa::SigningKey::from_slice(&secret(key_hex)).unwrap();
  let (sig, rec) = key.sign_prehash_recoverable(digest).unwrap();
  let mut bytes = sig.to_bytes().to_vec();
  bytes.push(27 + u8::from(rec.is_y_odd()));
  format!("0x{}", crypto::hex(&bytes))
}

fn wallet_address() -> Address {
  crypto::parse_address(vectors()["otherAddress"].as_str().unwrap()).unwrap()
}

fn wallet_address_text() -> String {
  vectors()["otherAddress"].as_str().unwrap().to_owned()
}

fn hex_text(text: &str) -> String {
  format!("0x{}", crypto::hex(text.as_bytes()))
}

fn personal_input(message: &str) -> Value {
  let address = wallet_address_text();
  json!({
    "method": "personal_sign",
    "params": [hex_text(message), address],
    "address": address,
    "chainId": 1,
  })
}

/// An allow-listed message (M1, structured drop signature) for the wallet
/// address; `label` picks a distinct nonce so requests differ.
fn drop_message(label: &str) -> String {
  let tag = label.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
    (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
  }) & 0xffff_ffff_ffff;
  format!(
    "6529 Action\nVersion: 2\nAudience: api.6529.io\nDomain: localhost:6529\n\
     Client Origin: http://localhost:6529\nWallet: {}\nChain ID: 1\n\
     Issued At: 2026-11-14T12:00:00.000Z\nExpiration Time: 2026-11-14T12:05:00.000Z\n\
     Nonce: 00000000-0000-4000-8000-{tag:012x}\nAction: create_drop\n\
     Payload Hash: {}\nPurpose: Sign this message to create a 6529 drop.",
    wallet_address_text(),
    "2c".repeat(32)
  )
}

/// A request the host forwards (an allow-listed message).
fn flow_input(label: &str) -> Value {
  personal_input(&drop_message(label))
}

fn typed_input(payload: &str) -> Value {
  let address = wallet_address_text();
  json!({
    "method": "eth_signTypedData_v4",
    "params": [address, payload],
    "address": address,
    "chainId": 1,
  })
}

fn problem(value: &Value) -> Option<Problem> {
  parse_request(value, &CHAINS, ORIGIN).err()
}

// ---------------------------------------------------------------------------
// The shared contract's vectors

#[test]
fn signer_address_matches_the_contract_vector() {
  let v = vectors();
  assert_eq!(
    crypto::checksum_address(&shell_signer().address()),
    v["shellAddress"].as_str().unwrap()
  );
}

/// Same envelope -> same bytes, same signature (RFC 6979, as viem), same
/// fragment as the website's `encodeWalletRequestEnvelope`,
/// `signMessage({ message: { raw } })` and `buildWalletRequestFragment`.
#[test]
fn envelopes_match_the_contract_byte_for_byte() {
  let v = vectors();
  for name in ["envPersonal", "envTyped"] {
    let expected = &v[name];
    let json: Value = serde_json::from_str(expected["json"].as_str().unwrap()).unwrap();
    let request = &json["request"];
    let input = RequestInput {
      method: request["method"].as_str().unwrap().to_owned(),
      params: request["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect::<Vec<_>>()
        .into(),
      address: request["address"].as_str().unwrap().to_owned(),
      chain_id: request["chainId"].as_u64().unwrap(),
      context: None,
    };
    let bytes = contract::encode_envelope(&Envelope {
      v: 1,
      id: ID,
      scheme: "core6529",
      origin: ORIGIN,
      issued_at: 1_800_000_000_000,
      expires_at: 1_800_000_120_000,
      request: &input,
    });
    assert_eq!(
      std::str::from_utf8(&bytes).unwrap(),
      expected["json"].as_str().unwrap(),
      "{name} bytes"
    );
    let signature = shell_signer().sign_eip191(&bytes).unwrap();
    assert_eq!(signature, expected["signature"].as_str().unwrap(), "{name}");
    assert_eq!(
      contract::request_fragment(&bytes, &signature),
      expected["fragment"].as_str().unwrap(),
      "{name} fragment"
    );
    // And the website's verifier side: the signature recovers to the signer.
    let sig: [u8; 65] = crypto::parse_hex_bytes(&signature)
      .unwrap()
      .try_into()
      .unwrap();
    assert_eq!(
      crypto::recover(&crypto::eip191_hash(&bytes), &sig),
      Some(shell_signer().address())
    );
  }
}

#[test]
fn request_codes_match_the_contract() {
  let v = vectors();
  assert_eq!(contract::request_code(ID), v["codeA"].as_str().unwrap());
  assert_eq!(
    contract::request_code(&"B".repeat(43)),
    v["codeB"].as_str().unwrap()
  );
  let code = contract::request_code(ID);
  assert!(code.len() == 7 && code.as_bytes()[3] == b'-');
}

/// The EIP-712 digest of a serialized payload, straight from eip712.rs.
fn digest_of_payload(payload: &str) -> Result<[u8; 32], eip712::Unhashable> {
  let v: Value = serde_json::from_str(payload).unwrap();
  eip712::hash_typed_data(
    v["types"].as_object().unwrap(),
    v["primaryType"].as_str().unwrap(),
    v["domain"].as_object().unwrap(),
    v["message"].as_object().unwrap(),
  )
}

#[test]
fn typed_data_digests_match_viem() {
  let v = vectors();
  for (name, t) in v["typed"].as_object().unwrap() {
    let digest = digest_of_payload(t["payload"].as_str().unwrap()).unwrap();
    assert_eq!(
      format!("0x{}", crypto::hex(&digest)),
      t["digest"].as_str().unwrap(),
      "{name}"
    );
    let sig: [u8; 65] = crypto::parse_hex_bytes(t["signature"].as_str().unwrap())
      .unwrap()
      .try_into()
      .unwrap();
    assert_eq!(
      crypto::recover(&digest, &sig),
      Some(wallet_address()),
      "{name}"
    );
    // Our own wallet stand-in makes the same signature as viem.
    assert_eq!(wallet_sign(&digest), t["signature"].as_str().unwrap());
    // None of these generic schemas is on the allow-list (review F7).
    assert_eq!(
      problem(&typed_input(t["payload"].as_str().unwrap())),
      Some(Problem::UnknownTypedData),
      "{name}"
    );
  }
}

#[test]
fn personal_sign_digest_and_recovery_match_viem() {
  let v = vectors();
  let p = &v["personal"];
  let bytes = crypto::parse_hex_bytes(p["message"].as_str().unwrap()).unwrap();
  let digest = crypto::eip191_hash(&bytes);
  assert_eq!(
    format!("0x{}", crypto::hex(&digest)),
    p["hash"].as_str().unwrap()
  );
  let sig: [u8; 65] = crypto::parse_hex_bytes(p["signature"].as_str().unwrap())
    .unwrap()
    .try_into()
    .unwrap();
  assert_eq!(crypto::recover(&digest, &sig), Some(wallet_address()));
  // v as 0/1 recovers the same address; other v values do not.
  let mut v01 = sig;
  v01[64] -= 27;
  assert_eq!(crypto::recover(&digest, &v01), Some(wallet_address()));
  let mut bad_v = sig;
  bad_v[64] = 29;
  assert_eq!(crypto::recover(&digest, &bad_v), None);
  assert_eq!(crypto::recover(&digest, &[0u8; 65]), None);
}

// ---------------------------------------------------------------------------
// Request refusals (contract.rs), ported from the website's tests

#[test]
fn refuses_methods_that_are_not_forwarded() {
  // eth_sendTransaction is forwarded since Wallet Complete step 2 (its own
  // tests below); wallet_sendTransaction, viem's retry name, never is.
  for method in [
    "wallet_sendTransaction",
    "eth_sign",
    "eth_signTypedData",
    "eth_signTypedData_v3",
    "wallet_sendCalls",
    "eth_accounts",
    "",
  ] {
    let mut input = personal_input("hi");
    input["method"] = json!(method);
    assert_eq!(
      problem(&input),
      Some(Problem::UnsupportedMethod),
      "{method}"
    );
  }
  let mut input = personal_input("hi");
  input["method"] = json!(7);
  assert_eq!(problem(&input), Some(Problem::UnsupportedMethod));
  assert_eq!(Problem::UnsupportedMethod.code(), BridgeCode::Unsupported);
}

#[test]
fn refuses_a_bad_bound_address_or_chain() {
  let mut input = personal_input("hi");
  input["address"] = json!("0x12");
  assert_eq!(problem(&input), Some(Problem::WrongAddress));
  input["address"] = json!(null);
  assert_eq!(problem(&input), Some(Problem::WrongAddress));
  for chain in [
    json!(11_155_111),
    json!(0),
    json!(1.5),
    json!("1"),
    json!(null),
  ] {
    let mut input = personal_input("hi");
    input["chainId"] = chain.clone();
    assert_eq!(problem(&input), Some(Problem::WrongChain), "{chain}");
  }
  let mut sepolia = flow_input("hi");
  sepolia["chainId"] = json!(11_155_111);
  assert!(parse_request(&sepolia, &contract::ALLOWED_CHAIN_IDS, ORIGIN).is_ok());
  let mut float_one = flow_input("hi");
  float_one["chainId"] = json!(1.0);
  assert!(parse_request(&float_one, &CHAINS, ORIGIN).is_ok());
  assert_eq!(Problem::WrongChain.code(), BridgeCode::WrongChain);
}

#[test]
fn refuses_non_array_params_non_object_input_and_extra_keys() {
  let mut input = personal_input("hi");
  input["params"] = json!({"0": "0x"});
  assert_eq!(problem(&input), Some(Problem::InvalidParams));
  assert_eq!(problem(&json!(null)), Some(Problem::InvalidParams));
  assert_eq!(problem(&json!([])), Some(Problem::InvalidParams));
  let mut extra = personal_input("hi");
  extra["id"] = json!("mine");
  assert_eq!(problem(&extra), Some(Problem::InvalidParams));
}

#[test]
fn personal_sign_keeps_the_exact_bytes_and_binds_the_signer() {
  let message = hex_text(&drop_message("exact bytes"));
  let upper = wallet_address_text().to_uppercase().replacen("0X", "0x", 1);
  let request = parse_request(
    &json!({
      "method": "personal_sign",
      "params": [message, upper],
      "address": wallet_address_text().to_lowercase(),
      "chainId": 1,
    }),
    &CHAINS,
    ORIGIN,
  )
  .unwrap();
  assert_eq!(request.input.params, vec![message.clone(), upper].into());
  assert_eq!(request.address, wallet_address());
  let bytes = crypto::parse_hex_bytes(&message).unwrap();
  assert_eq!(request.digest, crypto::eip191_hash(&bytes));
}

#[test]
fn personal_sign_refusals() {
  let address = wallet_address_text();
  let other = "0x2222222222222222222222222222222222222222";
  let mut wrong = personal_input("hi");
  wrong["params"][1] = json!(other);
  assert_eq!(problem(&wrong), Some(Problem::WrongAddress));
  for params in [
    json!(["hi", address]),
    json!(["0xabc", address]),
    json!(["0x", address]),
    json!(["0xzz", address]),
    json!([hex_text("hi")]),
    json!([hex_text("hi"), address, "extra"]),
    json!([7, address]),
  ] {
    let mut input = personal_input("hi");
    input["params"] = params.clone();
    assert_eq!(problem(&input), Some(Problem::InvalidParams), "{params}");
  }
  let mut big = personal_input("hi");
  big["params"][0] = json!(format!("0x{}", "61".repeat(8 * 1024 + 1)));
  assert_eq!(problem(&big), Some(Problem::TooLarge));
  let mut max = personal_input("hi");
  max["params"][0] = json!(format!("0x{}", "61".repeat(8 * 1024)));
  assert_eq!(problem(&max), Some(Problem::UnlistedMessage));
  let mut max_text = personal_input("hi");
  max_text["params"][0] = json!(format!(
    "0x{}",
    "6120".repeat(4 * 1024).trim_end_matches("20")
  ));
  assert_eq!(problem(&max_text), Some(Problem::UnlistedMessage));
  // Unreadable text (the page's readWalletMessageText) and sign-in
  // challenges are refused before the browser opens.
  for bytes in [
    "0xff".to_owned(),
    hex_text("   "),
    hex_text("a\u{0}b"),
    hex_text("pay \u{202e}evil"),
    hex_text("x\u{2066}y"),
    hex_text("del\u{7f}"),
    hex_text("\u{feff}"),
    hex_text("Line 1\nLine 2\tend"),
    hex_text("a\r\nb"),
  ] {
    let mut input = personal_input("hi");
    input["params"][0] = json!(bytes);
    assert_eq!(problem(&input), Some(Problem::UnreadableMessage), "{bytes}");
  }
  assert_eq!(
    problem(&personal_input("Grüße 6529")),
    Some(Problem::UnlistedMessage)
  );
  assert_eq!(Problem::UnlistedMessage.code(), BridgeCode::Refused);
  assert_eq!(Problem::SignInChallenge.code(), BridgeCode::Refused);
  let challenge = "6529 Authentication\nVersion: 2\nAudience: api.6529.io\nAction: login";
  assert_eq!(
    problem(&personal_input(challenge)),
    Some(Problem::SignInChallenge)
  );
  assert_eq!(
    problem(&personal_input("6529 Authentication\r\nx")),
    Some(Problem::SignInChallenge)
  );
  assert_eq!(
    problem(&personal_input("6529 Action\nVersion: 2\nAction: vote")),
    Some(Problem::UnlistedMessage)
  );
}

fn grant_payload() -> Value {
  serde_json::from_str(vectors()["typed"]["grant"]["payload"].as_str().unwrap()).unwrap()
}

fn typed_problem(payload: &Value) -> Option<Problem> {
  problem(&typed_input(&payload.to_string()))
}

fn website_typed(name: &str) -> Value {
  let v: Value = serde_json::from_str(include_str!("testdata/website-typed-data.json")).unwrap();
  v[name].clone()
}

fn website_payload(name: &str) -> Value {
  serde_json::from_str(website_typed(name)["payload"].as_str().unwrap()).unwrap()
}

#[test]
fn typed_data_signer_size_and_chain() {
  let payload = website_payload("profileCms").to_string();
  assert!(problem(&typed_input(&payload)).is_none());
  let mut wrong = typed_input(&payload);
  wrong["params"][0] = json!("0x2222222222222222222222222222222222222222");
  assert_eq!(problem(&wrong), Some(Problem::WrongAddress));
  let big = typed_input(&"x".repeat(16 * 1024 + 1));
  assert_eq!(problem(&big), Some(Problem::TooLarge));
  // JavaScript string length: a two-unit character counts twice.
  let wide = typed_input(&"😀".repeat(8 * 1024 + 1));
  assert_eq!(problem(&wide), Some(Problem::TooLarge));
  let mut sepolia = website_payload("profileCms");
  sepolia["domain"]["chainId"] = json!(11_155_111);
  assert_eq!(typed_problem(&sepolia), Some(Problem::WrongChain));
  // The chain id parses as the contract reads it, but the allow-listed
  // domain is the exact object (`chainId: 1` as a number).
  for chain in [json!("0x1"), json!("1")] {
    let mut p = website_payload("profileCms");
    p["domain"]["chainId"] = chain.clone();
    assert_eq!(
      typed_problem(&p),
      Some(Problem::UnknownTypedData),
      "{chain}"
    );
  }
  // Out of range (contract: 1..2^53-1) is invalid, not another chain.
  for chain in [
    json!("9007199254740992"),
    json!("0x20000000000000"),
    json!("0x0"),
  ] {
    let mut p = website_payload("profileCms");
    p["domain"]["chainId"] = chain.clone();
    assert_eq!(typed_problem(&p), Some(Problem::InvalidParams), "{chain}");
  }
  // The contract accepts `domain: { chainId }` while the domain type still
  // lists name and version; the host cannot hash that and refuses it.
  let mut partial = website_payload("profileCms");
  partial["domain"] = json!({"chainId": "0x1"});
  assert_eq!(typed_problem(&partial), Some(Problem::UnhashableTypedData));
}

#[test]
fn typed_data_shape_refusals() {
  let base = grant_payload();
  let with = |key: &str, value: Value| {
    let mut p = base.clone();
    p[key] = value;
    p
  };
  let cases = vec![
    ("no domain", with("domain", json!(null))),
    ("no message", with("message", json!("x"))),
    ("primary type missing", with("primaryType", json!("Other"))),
    (
      "primary type inherited name",
      with("primaryType", json!("constructor")),
    ),
    (
      "primary type is the domain",
      with("primaryType", json!("EIP712Domain")),
    ),
    ("bad type name", with("types", json!({"bad name": []}))),
    (
      "bad field",
      with(
        "types",
        json!({"Grant": [{"name": "a", "type": "uint256 x"}]}),
      ),
    ),
    ("fields not a list", with("types", json!({"Grant": {}}))),
    ("no types", with("types", json!({}))),
    (
      "bad domain chain",
      with("domain", json!({"chainId": "one"})),
    ),
    (
      "zero domain chain",
      with("domain", json!({"chainId": "0x0"})),
    ),
  ];
  for (label, payload) in cases {
    assert_eq!(
      typed_problem(&payload),
      Some(Problem::InvalidParams),
      "{label}"
    );
  }
  for raw in ["{", "[]", "null"] {
    assert_eq!(
      problem(&typed_input(raw)),
      Some(Problem::InvalidParams),
      "{raw}"
    );
  }
  // An object instead of a JSON string.
  let mut object = typed_input("x");
  object["params"][1] = base.clone();
  assert_eq!(problem(&object), Some(Problem::InvalidParams));
  let many_types: serde_json::Map<String, Value> =
    (0..33).map(|i| (format!("T{i}"), json!([]))).collect();
  let many_fields: Vec<Value> = (0..65)
    .map(|i| json!({"name": format!("f{i}"), "type": "uint8"}))
    .collect();
  for types in [Value::Object(many_types), json!({ "Grant": many_fields })] {
    let payload = json!({"domain": {}, "types": types, "primaryType": "Grant", "message": {}});
    assert_eq!(typed_problem(&payload), Some(Problem::InvalidParams));
  }
}

#[test]
fn typed_data_the_host_cannot_hash_is_refused() {
  let base = grant_payload();
  let mut no_domain_type = base.clone();
  no_domain_type["types"]
    .as_object_mut()
    .unwrap()
    .remove("EIP712Domain");
  let mut extra_field = base.clone();
  extra_field["message"]["note"] = json!("not signed");
  let mut missing_field = base.clone();
  missing_field["message"]
    .as_object_mut()
    .unwrap()
    .remove("items");
  let mut unknown_type = base.clone();
  unknown_type["types"]["Grant"][1]["type"] = json!("Thing");
  let mut dollar = base.clone();
  dollar["types"]["G$"] = json!([{"name": "a", "type": "uint8"}]);
  let mut bad_address = base.clone();
  bad_address["message"]["wallet"] = json!("0x12");
  let mut float_item = base.clone();
  float_item["message"]["items"] = json!([1.5]);
  let mut negative_uint = base.clone();
  negative_uint["message"]["items"] = json!(["-1"]);
  let mut domain_extra = base.clone();
  domain_extra["domain"]["salt"] = json!(format!("0x{}", "00".repeat(32)));
  for (label, payload) in [
    ("no EIP712Domain type", no_domain_type),
    ("message key outside the type", extra_field),
    ("missing field", missing_field),
    ("undefined struct", unknown_type),
    ("$ in a type name", dollar),
    ("bad address", bad_address),
    ("fractional number", float_item),
    ("negative uint", negative_uint),
    ("domain key outside the type", domain_extra),
  ] {
    assert_eq!(
      typed_problem(&payload),
      Some(Problem::UnhashableTypedData),
      "{label}"
    );
  }
  assert_eq!(Problem::UnhashableTypedData.code(), BridgeCode::Invalid);
}

// ---------------------------------------------------------------------------
// Results (parseWalletResult)

fn signature_hex() -> String {
  format!("0x{}", "ab".repeat(65))
}

fn body_of(value: &Value) -> Option<ResultBody> {
  parse_result_head(value)?.body()
}

#[test]
fn result_parsing_matches_the_contract() {
  let ok = |value: &str| json!({"v": 1, "id": ID, "ok": true, "value": value});
  let sig = signature_hex();
  match body_of(&ok(&sig.to_uppercase().replacen("0X", "0x", 1))) {
    Some(ResultBody::Signature(value, _)) => assert_eq!(value, sig),
    other => panic!("{other:?}"),
  }
  let tx_hash = format!("0x{}", "cd".repeat(32));
  assert_eq!(body_of(&ok(&tx_hash)), None);
  for (code, failure) in [
    ("rejected", ResultFailure::Rejected),
    ("failed", ResultFailure::Failed),
    ("wrong-account", ResultFailure::WrongAccount),
    ("wrong-chain", ResultFailure::WrongChain),
    ("refused", ResultFailure::Refused),
  ] {
    assert_eq!(
      body_of(&json!({"v": 1, "id": ID, "ok": false, "code": code})),
      Some(ResultBody::Failure(failure))
    );
  }
  let malformed = [
    json!(null),
    json!([]),
    json!("x"),
    json!({"v": 2, "id": ID, "ok": true, "value": sig}),
    json!({"v": 1, "id": "short", "ok": true, "value": sig}),
    json!({"v": 1, "id": ID, "ok": "yes", "value": sig}),
    json!({"v": 1, "id": ID, "ok": true, "value": sig, "pad": "x".repeat(2000)}),
    json!({"v": 1, "id": ID, "ok": false, "code": "busy"}),
    json!({"v": 1, "id": ID, "ok": true, "value": "0X".to_owned() + &sig[2..]}),
  ];
  for value in malformed {
    assert_eq!(body_of(&value), None, "{value}");
  }
}

#[test]
fn bridge_responses_have_the_contract_shape() {
  let sig = signature_hex();
  assert_eq!(
    BridgeResponse::Ok(sig.clone()).to_value(),
    json!({"ok": true, "value": sig})
  );
  assert_eq!(
    BridgeResponse::fail(BridgeCode::NotSignedIn, "no-session").to_value(),
    json!({"ok": false, "code": "not-signed-in", "reason": "no-session"})
  );
  // Every code is one the website's parseWalletBridgeResponse knows.
  let known = [
    "rejected",
    "failed",
    "wrong-account",
    "wrong-chain",
    "refused",
    "cancelled",
    "expired",
    "busy",
    "invalid",
    "unsupported",
    "not-signed-in",
  ];
  for code in [
    BridgeCode::Rejected,
    BridgeCode::Failed,
    BridgeCode::WrongAccount,
    BridgeCode::WrongChain,
    BridgeCode::Refused,
    BridgeCode::Cancelled,
    BridgeCode::Expired,
    BridgeCode::Busy,
    BridgeCode::Invalid,
    BridgeCode::Unsupported,
    BridgeCode::NotSignedIn,
  ] {
    assert!(known.contains(&code.as_str()));
  }
}

// ---------------------------------------------------------------------------
// The forwarder, with a fake host

struct FakeHost {
  session: Mutex<Option<Address>>,
  after_session_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
  opened: Mutex<Vec<String>>,
  logs: Mutex<Vec<String>>,
  statuses: Mutex<Vec<Value>>,
  saved: Mutex<Vec<(Address, Value)>>,
  late: Mutex<Vec<Value>>,
  fail_open: AtomicBool,
}

impl FakeHost {
  fn new() -> Arc<Self> {
    Arc::new(Self {
      session: Mutex::new(Some(wallet_address())),
      after_session_read: Mutex::new(None),
      opened: Mutex::new(Vec::new()),
      logs: Mutex::new(Vec::new()),
      statuses: Mutex::new(Vec::new()),
      saved: Mutex::default(),
      late: Mutex::new(Vec::new()),
      fail_open: AtomicBool::new(false),
    })
  }

  fn opened(&self) -> Vec<String> {
    self.opened.lock().unwrap().clone()
  }

  fn set_session(&self, address: Option<Address>) {
    *self.session.lock().unwrap() = address;
  }
}

impl Host for FakeHost {
  fn active_session(&self) -> Option<Address> {
    let address = *self.session.lock().unwrap();
    let hook = self.after_session_read.lock().unwrap().take();
    if let Some(run) = hook {
      run();
    }
    address
  }
  fn origin(&self) -> Option<String> {
    Some(ORIGIN.to_owned())
  }
  fn scheme(&self) -> String {
    "localcore6529".to_owned()
  }
  fn open_browser(&self, url: &str) -> Result<(), String> {
    self.opened.lock().unwrap().push(url.to_owned());
    if self.fail_open.load(Ordering::SeqCst) {
      Err("no browser".into())
    } else {
      Ok(())
    }
  }
  fn log(&self, line: &str) {
    self.logs.lock().unwrap().push(line.to_owned());
  }
  fn status_changed(&self, status: Value) {
    self.statuses.lock().unwrap().push(status);
  }
  fn save_transaction(&self, address: Address, event: Value) {
    self.saved.lock().unwrap().push((address, event));
  }
  fn late_transaction(&self, event: Value) {
    self.late.lock().unwrap().push(event);
  }
}

struct Setup {
  host: Arc<FakeHost>,
  fwd: Arc<Forwarder>,
}

fn setup() -> Setup {
  setup_with_ttl(Duration::from_secs(60))
}

fn setup_with_ttl(ttl: Duration) -> Setup {
  let host = FakeHost::new();
  let fwd = Arc::new(Forwarder::with_ttl(host.clone(), shell_signer(), ttl));
  Setup { host, fwd }
}

/// Runs `request` on its own thread (it blocks until answered). Ends any
/// cancel cool-down first, so tests can run requests back to back
/// (`a_request_cancel_burst_opens_one_tab` tests the cool-down itself).
fn start(s: &Setup, input: Value) -> std::thread::JoinHandle<BridgeResponse> {
  s.fwd.test_end_cooldown();
  let fwd = s.fwd.clone();
  std::thread::spawn(move || fwd.request(&input))
}

/// Waits until the forwarder opened `count` URLs; returns the last.
fn wait_opened(s: &Setup, count: usize) -> String {
  let deadline = Instant::now() + Duration::from_secs(10);
  loop {
    let opened = s.host.opened();
    if opened.len() >= count && s.fwd.test_pending_id().is_some() {
      return opened[count - 1].clone();
    }
    assert!(Instant::now() < deadline, "the browser was never opened");
    std::thread::sleep(Duration::from_millis(5));
  }
}

/// What the browser page does with the URL: check the envelope against the
/// signer address and read it.
fn browser_reads(url: &str) -> Value {
  let fragment = url
    .strip_prefix(&format!("{ORIGIN}/browser-connector#"))
    .expect("the host opens the app's own browser-connector page");
  assert!(fragment.len() < contract::MAX_ENVELOPE_CHARS);
  let (w, s) = fragment.split_once("&s=").unwrap();
  let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
    .decode(w.strip_prefix("w=").unwrap())
    .unwrap();
  let sig: [u8; 65] = crypto::parse_hex_bytes(s).unwrap().try_into().unwrap();
  assert_eq!(
    crypto::recover(&crypto::eip191_hash(&bytes), &sig),
    Some(shell_signer().address()),
    "the envelope verifies against the signer address the server reports"
  );
  serde_json::from_slice(&bytes).unwrap()
}

fn answer_ok(id: &str, signature: &str) -> Value {
  json!({"v": 1, "id": id, "ok": true, "value": signature})
}

fn digest_of(input: &Value) -> [u8; 32] {
  parse_request(input, &CHAINS, ORIGIN).unwrap().digest
}

#[test]
fn personal_sign_round_trip() {
  let s = setup();
  let input = flow_input("Vote for entry 7");
  let handle = start(&s, input.clone());
  let url = wait_opened(&s, 1);
  let envelope = browser_reads(&url);
  // The envelope as the website's parseWalletRequestFragment expects it.
  assert_eq!(envelope["v"], 1);
  assert_eq!(envelope["scheme"], "localcore6529");
  assert_eq!(envelope["origin"], ORIGIN);
  let id = envelope["id"].as_str().unwrap().to_owned();
  assert!(contract::is_request_id(&id));
  let lifetime = envelope["expiresAt"].as_u64().unwrap() - envelope["issuedAt"].as_u64().unwrap();
  assert!(lifetime <= contract::REQUEST_TTL_MS);
  assert_eq!(envelope["request"], input);
  // The app shows the same code as the browser page.
  let status = s.fwd.status();
  assert_eq!(status["pending"], true);
  assert_eq!(status["code"], contract::request_code(&id));
  assert_eq!(status["method"], "personal_sign");
  assert!(s.host.statuses.lock().unwrap().contains(&status));

  let signature = wallet_sign(&digest_of(&input));
  let upper = signature.to_uppercase().replacen("0X", "0x", 1);
  assert_eq!(
    s.fwd.receive_return(&answer_ok(&id, &upper)),
    ReturnOutcome::Completed
  );
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::Ok(signature.clone())
  );
  assert_eq!(s.fwd.status(), json!({"pending": false}));
  // Consumed once: the same link again is a duplicate and changes nothing.
  assert_eq!(
    s.fwd.receive_return(&answer_ok(&id, &signature)),
    ReturnOutcome::Dropped(DropReason::Duplicate)
  );
  assert_eq!(s.fwd.drop_counts().duplicate, 1);
}

#[test]
fn typed_data_round_trip() {
  let s = setup();
  let payload = website_typed("e2eeGrant")["payload"]
    .as_str()
    .unwrap()
    .to_owned();
  let input = typed_input(&payload);
  let handle = start(&s, input.clone());
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  let signature = website_typed("e2eeGrant")["signature"]
    .as_str()
    .unwrap()
    .to_owned();
  s.fwd.receive_return(&answer_ok(&id, &signature));
  assert_eq!(handle.join().unwrap(), BridgeResponse::Ok(signature));
}

#[test]
fn refusals_never_open_the_browser() {
  let s = setup();
  let unsupported = json!({
    "method": "wallet_sendTransaction",
    "params": [{"from": wallet_address_text(), "to": wallet_address_text()}],
    "address": wallet_address_text(),
    "chainId": 1,
  });
  assert_eq!(
    s.fwd.request(&unsupported),
    BridgeResponse::fail(BridgeCode::Unsupported, "unsupported-method")
  );
  // A transaction no rule covers, and one with a gas field.
  let mut off_list = tx_input(&tx_params(SUBSCRIPTIONS, "0x", "0x1"));
  off_list["params"][0]["to"] = json!("0x2222222222222222222222222222222222222222");
  assert_eq!(
    s.fwd.request(&off_list),
    BridgeResponse::fail(BridgeCode::Refused, "unknown-transaction")
  );
  let mut gas = tx_input(&tx_params(SUBSCRIPTIONS, "0x", "0x1"));
  gas["params"][0]["gas"] = json!("0x5208");
  assert_eq!(
    s.fwd.request(&gas),
    BridgeResponse::fail(BridgeCode::Invalid, "invalid-params")
  );
  let mut chain = flow_input("hi");
  chain["chainId"] = json!(5);
  assert_eq!(
    s.fwd.request(&chain),
    BridgeResponse::fail(BridgeCode::WrongChain, "wrong-chain")
  );
  let mut big = flow_input("hi");
  big["params"][0] = json!(format!("0x{}", "61".repeat(9000)));
  assert_eq!(
    s.fwd.request(&big),
    BridgeResponse::fail(BridgeCode::Invalid, "too-large")
  );
  // Signed in as someone else: the request names an address that is not
  // the active profile.
  s.host.set_session(crypto::parse_address(
    "0x2222222222222222222222222222222222222222",
  ));
  assert_eq!(
    s.fwd.request(&flow_input("hi")),
    BridgeResponse::fail(BridgeCode::NotSignedIn, "not-active-address")
  );
  s.host.set_session(None);
  assert_eq!(
    s.fwd.request(&flow_input("hi")),
    BridgeResponse::fail(BridgeCode::NotSignedIn, "no-session")
  );
  assert!(s.host.opened().is_empty());
}

#[test]
fn a_second_request_is_busy_and_the_first_is_unaffected() {
  assert_eq!(MAX_PENDING, 1);
  let s = setup();
  let first = flow_input("first");
  let handle = start(&s, first.clone());
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  assert_eq!(
    s.fwd.request(&flow_input("second")),
    BridgeResponse::fail(BridgeCode::Busy, "request-in-flight")
  );
  assert_eq!(s.host.opened().len(), 1);
  let signature = wallet_sign(&digest_of(&first));
  s.fwd.receive_return(&answer_ok(&id, &signature));
  assert_eq!(handle.join().unwrap(), BridgeResponse::Ok(signature));
}

#[test]
fn cancel_from_the_page_then_a_late_answer_is_dropped() {
  let s = setup();
  let input = flow_input("cancel me");
  let handle = start(&s, input.clone());
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  assert_eq!(s.fwd.cancel(), 1);
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::fail(BridgeCode::Cancelled, "cancelled-in-app")
  );
  let signature = wallet_sign(&digest_of(&input));
  assert_eq!(
    s.fwd.receive_return(&answer_ok(&id, &signature)),
    ReturnOutcome::Dropped(DropReason::Late)
  );
  assert_eq!(s.fwd.cancel(), 0);
}

#[test]
fn expiry_is_the_hosts_clock_and_late_answers_are_dropped() {
  let s = setup_with_ttl(Duration::from_millis(300));
  let input = flow_input("too slow");
  let handle = start(&s, input.clone());
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::fail(BridgeCode::Expired, "timed-out")
  );
  let signature = wallet_sign(&digest_of(&input));
  assert_eq!(
    s.fwd.receive_return(&answer_ok(&id, &signature)),
    ReturnOutcome::Dropped(DropReason::Late)
  );
}

#[test]
fn an_answer_after_the_deadline_never_completes_even_before_the_timer() {
  let s = setup();
  let input = flow_input("deadline");
  let handle = start(&s, input.clone());
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  let signature = wallet_sign(&digest_of(&input));
  // Nothing in the link decides the time: one minute later on the host's
  // clock, the request is over.
  let later = Instant::now() + Duration::from_secs(61);
  assert_eq!(
    s.fwd.test_consume_at(&answer_ok(&id, &signature), later),
    ReturnOutcome::Dropped(DropReason::Late)
  );
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::fail(BridgeCode::Expired, "timed-out")
  );
}

#[test]
fn sign_out_and_profile_switch_cancel_the_request() {
  let s = setup();
  let handle = start(&s, flow_input("switch"));
  wait_opened(&s, 1);
  s.fwd.session_changed(); // same profile: nothing happens
  assert!(s.fwd.test_pending_id().is_some());
  s.host.set_session(crypto::parse_address(
    "0x2222222222222222222222222222222222222222",
  ));
  s.fwd.session_changed();
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::fail(BridgeCode::Cancelled, "profile-changed")
  );

  s.host.set_session(Some(wallet_address()));
  let handle = start(&s, flow_input("sign out"));
  wait_opened(&s, 2);
  s.host.set_session(None);
  s.fwd.session_changed();
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::fail(BridgeCode::NotSignedIn, "signed-out")
  );

  let cancellations: Vec<_> = s
    .host
    .logs
    .lock()
    .unwrap()
    .iter()
    .filter(|line| line.starts_with("wallet forwarding: cancelled "))
    .cloned()
    .collect();
  assert_eq!(
    cancellations,
    [
      "wallet forwarding: cancelled 1 request(s) (profile-changed)",
      "wallet forwarding: cancelled 1 request(s) (signed-out)",
    ]
  );

  s.host.set_session(Some(wallet_address()));
  let handle = start(&s, flow_input("reload"));
  wait_opened(&s, 3);
  assert_eq!(s.fwd.cancel_all(BridgeCode::Cancelled, "page-changed"), 1);
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::fail(BridgeCode::Cancelled, "page-changed")
  );
}

#[test]
fn a_signature_that_does_not_recover_to_the_bound_address_fails() {
  let s = setup();
  let input = flow_input("verify me");
  let handle = start(&s, input.clone());
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  // Signed by another key over the right payload.
  let forged = sign_with(SHELL_KEY, &digest_of(&input));
  s.fwd.receive_return(&answer_ok(&id, &forged));
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::fail(BridgeCode::Failed, "unverified-signature")
  );

  // The right key over another payload.
  let handle = start(&s, input.clone());
  let id = browser_reads(&wait_opened(&s, 2))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  let other_payload = wallet_sign(&digest_of(&flow_input("something else")));
  s.fwd.receive_return(&answer_ok(&id, &other_payload));
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::fail(BridgeCode::Failed, "unverified-signature")
  );
}

#[test]
fn browser_failures_are_passed_on() {
  for (code, expected) in [
    ("rejected", BridgeCode::Rejected),
    ("wrong-account", BridgeCode::WrongAccount),
    ("refused", BridgeCode::Refused),
  ] {
    let s = setup();
    let handle = start(&s, flow_input("no"));
    let id = browser_reads(&wait_opened(&s, 1))["id"]
      .as_str()
      .unwrap()
      .to_owned();
    s.fwd
      .receive_return(&json!({"v": 1, "id": id, "ok": false, "code": code}));
    assert_eq!(
      handle.join().unwrap(),
      BridgeResponse::fail(expected, "answered-in-browser")
    );
  }
}

#[test]
fn malformed_and_unknown_answers_leave_the_request_alone() {
  let s = setup();
  let input = flow_input("patience");
  let handle = start(&s, input.clone());
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  let drops = [
    (
      json!({"v": 1, "id": id, "ok": "yes"}),
      DropReason::Malformed,
    ),
    (
      json!({"v": 1, "id": id, "ok": true, "value": "0x12"}),
      DropReason::Malformed,
    ),
    (
      json!({"v": 1, "id": id, "ok": false, "code": "busy"}),
      DropReason::Malformed,
    ),
    (
      json!({"v": 2, "id": id, "ok": false, "code": "rejected"}),
      DropReason::Malformed,
    ),
    (json!({"id": id}), DropReason::Malformed),
    (json!([]), DropReason::Malformed),
    (
      json!({"v": 1, "id": "B".repeat(43), "ok": false, "code": "rejected"}),
      DropReason::Unknown,
    ),
  ];
  for (data, reason) in drops {
    assert_eq!(
      s.fwd.receive_return(&data),
      ReturnOutcome::Dropped(reason),
      "{data}"
    );
    assert_eq!(s.fwd.test_pending_id().as_deref(), Some(id.as_str()));
  }
  assert_eq!(
    s.fwd.drop_counts(),
    DropCounts {
      malformed: 6,
      unknown: 1,
      duplicate: 0,
      late: 0
    }
  );
  let signature = wallet_sign(&digest_of(&input));
  s.fwd.receive_return(&answer_ok(&id, &signature));
  assert_eq!(handle.join().unwrap(), BridgeResponse::Ok(signature));
}

#[test]
fn a_browser_that_cannot_open_fails_the_request() {
  let s = setup();
  s.host.fail_open.store(true, Ordering::SeqCst);
  assert_eq!(
    s.fwd.request(&flow_input("no browser")),
    BridgeResponse::fail(BridgeCode::Failed, "browser-not-opened")
  );
  assert_eq!(s.fwd.status(), json!({"pending": false}));
}

#[test]
fn reopen_opens_the_same_page_again() {
  let s = setup();
  assert!(!s.fwd.reopen());
  let handle = start(&s, flow_input("again"));
  let first = wait_opened(&s, 1);
  // F4: not right after the first open; after the interval, the same page.
  assert!(!s.fwd.reopen());
  s.fwd.test_age_last_open(REOPEN_INTERVAL);
  assert!(s.fwd.reopen());
  assert_eq!(s.host.opened(), vec![first.clone(), first]);
  s.fwd.cancel();
  handle.join().unwrap();
  assert!(!s.fwd.reopen());
}

/// Small deterministic generator for the property test (no extra crates).
struct XorShift(u64);

impl XorShift {
  fn next(&mut self) -> u64 {
    let mut x = self.0;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    self.0 = x;
    x
  }

  fn id(&mut self) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    (0..43)
      .map(|_| ALPHABET[(self.next() % 64) as usize] as char)
      .collect()
  }

  fn signature(&mut self) -> String {
    let bytes: Vec<u8> = (0..65).map(|_| self.next() as u8).collect();
    format!("0x{}", crypto::hex(&bytes))
  }
}

/// A return link completes only the request it was issued for: random ids,
/// ids one character away, another instance's ids and every failure code
/// never complete or disturb a pending request.
#[test]
fn a_return_link_never_completes_a_request_it_was_not_issued_for() {
  let a = setup();
  let b = setup();
  let mut rng = XorShift(0x6529_6529_dead_beef);
  for round in 0..20 {
    let input = flow_input(&format!("round {round}"));
    let handle_a = start(&a, input.clone());
    let handle_b = start(&b, input.clone());
    let id_a = browser_reads(&wait_opened(&a, round + 1))["id"]
      .as_str()
      .unwrap()
      .to_owned();
    let id_b = browser_reads(&wait_opened(&b, round + 1))["id"]
      .as_str()
      .unwrap()
      .to_owned();
    assert_ne!(id_a, id_b);
    let good = wallet_sign(&digest_of(&input));
    let mut tries: Vec<String> = (0..25).map(|_| rng.id()).collect();
    // One character changed, in every position class.
    for pos in [0, 21, 42] {
      let mut chars: Vec<char> = id_a.chars().collect();
      chars[pos] = if chars[pos] == 'A' { 'B' } else { 'A' };
      tries.push(chars.into_iter().collect());
    }
    tries.push(id_a.to_lowercase());
    tries.push(id_b.clone()); // another instance's live id
    for id in tries.iter().filter(|id| **id != id_a) {
      for data in [
        answer_ok(id, &good),
        answer_ok(id, &rng.signature()),
        json!({"v": 1, "id": id, "ok": false, "code": "rejected"}),
      ] {
        assert!(matches!(
          a.fwd.receive_return(&data),
          ReturnOutcome::Dropped(_)
        ));
      }
      assert_eq!(a.fwd.test_pending_id().as_deref(), Some(id_a.as_str()));
    }
    // A's answer goes to A only; B is still waiting, then cancelled.
    assert_eq!(
      a.fwd.receive_return(&answer_ok(&id_a, &good)),
      ReturnOutcome::Completed
    );
    assert_eq!(handle_a.join().unwrap(), BridgeResponse::Ok(good.clone()));
    assert_eq!(
      b.fwd.receive_return(&answer_ok(&id_a, &good)),
      ReturnOutcome::Dropped(DropReason::Unknown)
    );
    assert_eq!(b.fwd.test_pending_id().as_deref(), Some(id_b.as_str()));
    b.fwd.cancel();
    handle_b.join().unwrap();
  }
}

/// Nothing secret in any response, log line, status event or Debug output:
/// not the request id, not the URL or envelope, not the signing key.
#[test]
fn nothing_secret_leaves_the_forwarder() {
  let s = setup_with_ttl(Duration::from_millis(400));
  let mut responses = Vec::new();
  let mut secrets = vec![SHELL_KEY.to_owned()];

  // A completed request, a duplicate, an unknown, a malformed and a late
  // answer, a cancel, an expiry, a forged signature and every refusal.
  let input = flow_input("secret check");
  let handle = start(&s, input.clone());
  let url = wait_opened(&s, 1);
  let id = browser_reads(&url)["id"].as_str().unwrap().to_owned();
  secrets.push(id.clone());
  secrets.push(url.clone());
  secrets.push(url.split("#w=").nth(1).unwrap()[..40].to_owned());
  let signature = wallet_sign(&digest_of(&input));
  s.fwd.receive_return(&json!({"v": 1, "id": id, "ok": "x"}));
  s.fwd.receive_return(&answer_ok(&id, &signature));
  responses.push(handle.join().unwrap());
  s.fwd.receive_return(&answer_ok(&id, &signature));
  s.fwd
    .receive_return(&answer_ok(&"Z".repeat(43), &signature));
  s.fwd.receive_return(&json!({"garbage": true}));

  let handle = start(&s, input.clone());
  let url = wait_opened(&s, 2);
  let id = browser_reads(&url)["id"].as_str().unwrap().to_owned();
  secrets.push(id.clone());
  s.fwd
    .receive_return(&answer_ok(&id, &sign_with(SHELL_KEY, &digest_of(&input))));
  responses.push(handle.join().unwrap());

  let handle = start(&s, input.clone());
  let url = wait_opened(&s, 3);
  secrets.push(browser_reads(&url)["id"].as_str().unwrap().to_owned());
  s.fwd.cancel();
  responses.push(handle.join().unwrap());

  let handle = start(&s, input.clone());
  let url = wait_opened(&s, 4);
  let id = browser_reads(&url)["id"].as_str().unwrap().to_owned();
  secrets.push(id.clone());
  responses.push(handle.join().unwrap());
  s.fwd.receive_return(&answer_ok(&id, &signature));

  for bad in [json!(null), json!({"method": "eth_sign"}), {
    let mut i = flow_input("x");
    i["chainId"] = json!(5);
    i
  }] {
    responses.push(s.fwd.request(&bad));
  }
  s.host.set_session(None);
  responses.push(s.fwd.request(&input));

  let mut texts: Vec<String> = s.host.logs.lock().unwrap().clone();
  texts.extend(s.host.statuses.lock().unwrap().iter().map(Value::to_string));
  texts.extend(responses.iter().map(|r| r.to_value().to_string()));
  texts.push(format!("{:?}", s.fwd));
  texts.push(format!("{:?}", shell_signer()));
  texts.push(format!("{:?}", responses));
  assert!(texts.len() > 15, "{texts:?}");
  for text in &texts {
    for secret in &secrets {
      assert!(!text.contains(secret.as_str()), "secret in {text:?}");
      // No 12-character piece of an id either.
      if secret.len() == 43 {
        for start in 0..=31 {
          assert!(
            !text.contains(&secret[start..start + 12]),
            "id piece in {text:?}"
          );
        }
      }
    }
  }
  // The logs do say what happened.
  let logs = s.host.logs.lock().unwrap().join("\n");
  assert!(logs.contains("dropped a return link (duplicate)"));
  assert!(logs.contains("dropped a return link (unknown)"));
  assert!(logs.contains("dropped a return link (malformed)"));
  assert!(logs.contains("dropped a return link (late)"));
  assert!(logs.contains("request ended: ok"));
  assert!(logs.contains("request ended: expired (timed-out)"));
}

#[test]
fn capabilities_list_the_methods_and_the_rules_hash() {
  assert_eq!(
    Forwarder::capabilities(),
    json!({
      "version": 1,
      "methods": ["personal_sign", "eth_signTypedData_v4", "eth_sendTransaction"],
      "context": true,
      "transactionRules": transactions::rules_hash(),
      "safeTx": safe_tx::safe_tx_hash(),
      "networkSignatures": network::network_hash(),
      "marketOrders": market::market_hash(),
    })
  );
}

#[test]
fn every_start_makes_a_new_signing_key() {
  let a = RequestSigner::generate();
  let b = RequestSigner::generate();
  assert_ne!(a.address(), b.address());
  assert!(!format!("{a:?}").contains("key"));
}

// ---------------------------------------------------------------------------
// REVIEW (wallet-forwarding-host-review): each test asserts the secure
// behaviour; at 9c140ca all six failed. Inputs that must reach the browser
// use an allow-listed message (`flow_input`), since the allow-list (F1) now
// refuses free text.

#[test]
fn review_legacy_login_nonce_is_refused() {
  let legacy = "\nAre you ready to Seize The Memes of Production?\n\nPlease sign to confirm ownership of this address to allow use of the social features of 6529.io.\n\nThe signature does not generate a blockchain transaction, cost gas, or give any token approvals. \n\nYour use of the site is subject to the TOS (https://www.6529.io/tos) and Privacy (https://6529.io/privacy) policies.\n\nWallet Address That You Are Verifying\n0x70997970c51812dc3a010c7d01b50e0d17dc79c8\n\nNonce (Unique Identifier)\n7f8e1a52-5c1e-4d55-9a49-7f4a2c6f0b11";
  assert_eq!(
    problem(&personal_input(legacy)),
    Some(Problem::SignInChallenge),
    "legacy /auth/nonce text"
  );
}

#[test]
fn review_short_uuid_nonce_is_refused() {
  assert_eq!(
    problem(&personal_input("7f8e1a52-5c1e-4d55-9a49-7f4a2c6f0b11")),
    Some(Problem::SignInChallenge),
    "/auth/nonce?short_nonce=true is a bare UUID"
  );
}

#[test]
fn review_siwe_message_is_refused() {
  let siwe = "6529.io wants you to sign in with your Ethereum account:\n0x70997970C51812dc3A010C7d01b50e0d17dc79C8\n\nSign in to 6529\n\nURI: https://6529.io\nVersion: 1\nChain ID: 1\nNonce: abcdefgh12345678\nIssued At: 2026-11-14T00:00:00Z";
  assert_eq!(
    problem(&personal_input(siwe)),
    Some(Problem::SignInChallenge)
  );
}

fn high_s_twin(signature: &str) -> String {
  let bytes = crypto::parse_hex_bytes(signature).unwrap();
  let sig = k256::ecdsa::Signature::from_slice(&bytes[..64]).unwrap();
  let neg = -(*sig.s());
  let twin = k256::ecdsa::Signature::from_scalars(sig.r().to_bytes(), neg.to_bytes()).unwrap();
  let mut out = twin.to_bytes().to_vec();
  out.push(if bytes[64] == 27 { 28 } else { 27 });
  format!("0x{}", crypto::hex(&out))
}

#[test]
fn review_high_s_signature_is_not_passed_to_the_page() {
  let s = setup();
  let input = flow_input("high s");
  let handle = start(&s, input.clone());
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  let low = wallet_sign(&digest_of(&input));
  let high = high_s_twin(&low);
  assert_ne!(low, high);
  assert_eq!(
    s.fwd.receive_return(&answer_ok(&id, &high)),
    ReturnOutcome::Completed
  );
  let got = handle.join().unwrap();
  assert_ne!(
    got,
    BridgeResponse::Ok(high.clone()),
    "host returned a high-s signature verbatim"
  );
  // F5: the canonical twin (low s, v 27/28) is what the page gets.
  assert_eq!(got, BridgeResponse::Ok(low));
}

#[test]
fn review_reopen_is_rate_limited() {
  let s = setup();
  let _handle = start(&s, flow_input("reopen flood"));
  wait_opened(&s, 1);
  for _ in 0..50 {
    s.fwd.reopen();
  }
  let opened = s.host.opened().len();
  s.fwd.cancel();
  assert!(opened <= 5, "reopen opened {opened} browser tabs");
}

/// A profile switch that lands between the session check and the pending
/// record is missed by session_changed (nothing pending yet).
struct RaceHost {
  inner: Arc<FakeHost>,
  fwd: Mutex<Option<std::sync::Weak<Forwarder>>>,
  fired: AtomicBool,
}

impl Host for RaceHost {
  fn active_session(&self) -> Option<Address> {
    let current = self.inner.active_session();
    if !self.fired.swap(true, Ordering::SeqCst) {
      // The page's saveProfiles switches to another profile right now.
      self.inner.set_session(crypto::parse_address(
        "0x2222222222222222222222222222222222222222",
      ));
      if let Some(f) = self.fwd.lock().unwrap().as_ref().and_then(|w| w.upgrade()) {
        f.session_changed();
      }
    }
    current
  }
  fn origin(&self) -> Option<String> {
    self.inner.origin()
  }
  fn scheme(&self) -> String {
    self.inner.scheme()
  }
  fn open_browser(&self, url: &str) -> Result<(), String> {
    self.inner.open_browser(url)
  }
  fn log(&self, line: &str) {
    self.inner.log(line)
  }
  fn status_changed(&self, status: Value) {
    self.inner.status_changed(status)
  }
  fn save_transaction(&self, address: Address, event: Value) {
    self.inner.save_transaction(address, event);
  }
  fn late_transaction(&self, event: Value) {
    self.inner.late_transaction(event)
  }
}

#[test]
fn review_profile_switch_during_start_does_not_leave_a_stale_request() {
  let inner = FakeHost::new();
  let host = Arc::new(RaceHost {
    inner: inner.clone(),
    fwd: Mutex::new(None),
    fired: AtomicBool::new(false),
  });
  let fwd = Arc::new(Forwarder::with_ttl(
    host.clone(),
    shell_signer(),
    Duration::from_secs(60),
  ));
  *host.fwd.lock().unwrap() = Some(Arc::downgrade(&fwd));
  let f2 = fwd.clone();
  let handle = std::thread::spawn(move || f2.request(&flow_input("race")));
  let deadline = Instant::now() + Duration::from_secs(5);
  while inner.opened().is_empty() && Instant::now() < deadline && !handle.is_finished() {
    std::thread::sleep(Duration::from_millis(5));
  }
  let pending = fwd.status()["pending"] == true;
  let opened = inner.opened().len();
  fwd.cancel();
  let response = handle.join().unwrap();
  assert!(
    !pending && opened == 0,
    "request bound to the old profile was opened after the switch (pending={pending}, opened={opened})"
  );
  assert_eq!(
    response,
    BridgeResponse::fail(BridgeCode::Cancelled, "profile-changed")
  );
}

// ---------------------------------------------------------------------------
// F1: the personal_sign allow-list

fn verdict(text: &str, address: &Address) -> MessageVerdict {
  messages::classify(
    text.as_bytes(),
    &MessageContext {
      address,
      origin: ORIGIN,
    },
  )
}

#[test]
fn the_message_allow_list_is_exactly_m1_m2_and_the_fee_drip() {
  let names: Vec<&str> = MESSAGE_FORMATS.iter().map(|(n, _)| *n).collect();
  assert_eq!(names, ["structured-drop-v2", "decision-v1", "network-drip"]);
}

/// The website's own samples (lane notes, "Contract changes" 22:40 UTC) and
/// messages built by the website's builders (testdata/website-messages.json).
#[test]
fn website_message_vectors() {
  let sample_address = crypto::parse_address("0x1111111111111111111111111111111111111111").unwrap();
  let m1 = "6529 Action\nVersion: 2\nAudience: api.6529.io\nDomain: localhost:6529\nClient Origin: http://localhost:6529\nWallet: 0x1111111111111111111111111111111111111111\nChain ID: 1\nIssued At: 2026-11-14T12:00:00.000Z\nExpiration Time: 2026-11-14T12:05:00.000Z\nNonce: 00000000-0000-4000-8000-000000000001\nAction: create_drop\nPayload Hash: 2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae\nPurpose: Sign this message to create a 6529 drop.";
  assert_eq!(
    verdict(m1, &sample_address),
    MessageVerdict::Allowed("structured-drop-v2")
  );
  let m2 = r#"{"action":"VOTE_SET","actor_profile_id":"p-1","actor_wallet":"0x1111111111111111111111111111111111111111","audience":"api.6529.io","chain_id":1,"competition_entry_id":"e-1","competition_id":"c-1","config_version":3,"domain":"6529-competition-v1","drop_id":null,"expires_at":1800000300000,"issued_at":1800000000000,"nonce":"00000000-0000-4000-8000-000000000001","payload_hash":"2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae","wave_id":"w-1"}"#;
  assert_eq!(
    verdict(m2, &sample_address),
    MessageVerdict::Allowed("decision-v1")
  );
  // The same messages for another wallet are not allowed.
  assert_eq!(verdict(m1, &wallet_address()), MessageVerdict::Unlisted);
  assert_eq!(verdict(m2, &wallet_address()), MessageVerdict::Unlisted);

  let built: Value = serde_json::from_str(include_str!("testdata/website-messages.json")).unwrap();
  let text = |k: &str| built[k].as_str().unwrap().to_owned();
  // Built with nonce 7f8e1a52-... (a v4 UUID) for the wallet address.
  assert_eq!(
    verdict(&text("createDrop"), &wallet_address()),
    MessageVerdict::Allowed("structured-drop-v2")
  );
  for k in ["addRememe", "nextgenAdmin"] {
    assert_eq!(
      verdict(&text(k), &wallet_address()),
      MessageVerdict::Unlisted,
      "{k}"
    );
  }
  for k in ["authentication", "actionLogin"] {
    assert_eq!(
      verdict(&text(k), &wallet_address()),
      MessageVerdict::SignIn,
      "{k}"
    );
  }
}

/// Every refused shape the review names, and the near misses of M1 and M2.
#[test]
fn messages_off_the_allow_list_are_refused() {
  let a = wallet_address();
  let m1 = drop_message("shapes");
  let m2 = format!(
    r#"{{"action":"ENTRY_CREATE","actor_profile_id":"p-1","actor_wallet":"0x{}","audience":"api.6529.io","chain_id":1,"competition_entry_id":null,"competition_id":"c-1","config_version":0,"domain":"6529-competition-v1","drop_id":"d-1","expires_at":1800000300000,"issued_at":1800000000000,"nonce":"00000000-0000-4000-8000-000000000002","payload_hash":"{}","wave_id":"w-1"}}"#,
    crypto::hex(&a),
    "ab".repeat(32)
  );
  assert_eq!(
    verdict(&m1, &a),
    MessageVerdict::Allowed("structured-drop-v2")
  );
  assert_eq!(verdict(&m2, &a), MessageVerdict::Allowed("decision-v1"));

  use MessageVerdict::{SignIn, Unlisted, Unreadable};
  let nonce_line = m1
    .lines()
    .find(|l| l.starts_with("Nonce: "))
    .unwrap()
    .to_owned();
  let cases: Vec<(&str, String, MessageVerdict)> = vec![
    // Login shapes.
    (
      "6529 Authentication first line",
      m1.replacen("6529 Action", "6529 Authentication", 1),
      SignIn,
    ),
    (
      "Action: login",
      m1.replacen("Action: create_drop", "Action: login", 1),
      SignIn,
    ),
    (
      "Action: login, spaced",
      m1.replacen("Action: create_drop", "action :  LOGIN", 1),
      SignIn,
    ),
    (
      "SIWE header",
      format!(
        "example.com wants you to sign in with your Ethereum account:\n{}",
        wallet_address_text()
      ),
      SignIn,
    ),
    (
      "legacy nonce text",
      "Please sign to confirm ownership of this address\nNonce (Unique Identifier)\nabc".into(),
      SignIn,
    ),
    (
      "bare UUID",
      "7f8e1a52-5c1e-4d55-9a49-7f4a2c6f0b11".into(),
      SignIn,
    ),
    ("bare hex nonce", "0x8f3a9b2c1d4e5f60".into(), SignIn),
    ("bare base64 token", "c2Vzc2lvbi1ub25jZQ==".into(), SignIn),
    (
      "JSON login action",
      m2.replacen("\"action\":\"ENTRY_CREATE\"", "\"action\":\"login\"", 1),
      SignIn,
    ),
    // Unreadable.
    ("leading BOM", format!("\u{feff}{m1}"), Unreadable),
    (
      "zero-width space",
      m1.replacen("create_drop", "create\u{200b}_drop", 1),
      Unreadable,
    ),
    (
      "bidi override",
      m1.replacen("6529 drop", "6529 \u{202e}drop", 1),
      Unreadable,
    ),
    ("CRLF", m1.replace('\n', "\r\n"), Unreadable),
    (
      "trailing space",
      m1.replacen("Version: 2", "Version: 2 ", 1),
      Unreadable,
    ),
    (
      "C1 control",
      m1.replacen("Version: 2", "Version: 2\u{85}", 1),
      Unreadable,
    ),
    // M1 near misses.
    (
      "Session Type line",
      m1.replacen("Wallet:", "Session Type: first_party_web\nWallet:", 1),
      Unlisted,
    ),
    (
      "other domain",
      m1.replacen("Domain: localhost:6529", "Domain: localhost:6530", 1),
      Unlisted,
    ),
    (
      "other client origin",
      m1.replacen(
        "Client Origin: http://localhost:6529",
        "Client Origin: https://6529.io",
        1,
      ),
      Unlisted,
    ),
    (
      "no client origin",
      m1.replacen("Client Origin: http://localhost:6529\n", "", 1),
      Unlisted,
    ),
    (
      "other wallet",
      m1.replacen(
        &wallet_address_text(),
        "0x2222222222222222222222222222222222222222",
        1,
      ),
      Unlisted,
    ),
    (
      "chain 5",
      m1.replacen("Chain ID: 1", "Chain ID: 5", 1),
      Unlisted,
    ),
    (
      "expiry not +300 s",
      m1.replacen("12:05:00.000Z", "12:06:00.000Z", 1),
      Unlisted,
    ),
    (
      "uppercase nonce",
      m1.replacen(
        &nonce_line,
        &nonce_line.to_uppercase().replacen("NONCE", "Nonce", 1),
        1,
      ),
      Unlisted,
    ),
    (
      "UUID v1 nonce",
      m1.replacen("-4000-8000-", "-1000-8000-", 1),
      Unlisted,
    ),
    (
      "add_rememe",
      m1.replacen("create_drop", "add_rememe", 1),
      Unlisted,
    ),
    (
      "other purpose",
      m1.replacen("create a 6529 drop.", "do anything.", 1),
      Unlisted,
    ),
    ("extra line", format!("{m1}\nNote: hi"), Unlisted),
    (
      "audience upper case",
      m1.replacen("api.6529.io", "API.6529.io", 1),
      Unlisted,
    ),
    (
      "payload hash with 0x",
      m1.replacen("Payload Hash: ", "Payload Hash: 0x", 1),
      Unlisted,
    ),
    // M2 near misses.
    (
      "M2 with spaces",
      m2.replacen("\"chain_id\":1", "\"chain_id\": 1", 1),
      Unlisted,
    ),
    (
      "M2 unsorted keys",
      m2.replacen(
        "{\"action\":\"ENTRY_CREATE\",\"actor_profile_id\":\"p-1\"",
        "{\"actor_profile_id\":\"p-1\",\"action\":\"ENTRY_CREATE\"",
        1,
      ),
      Unlisted,
    ),
    (
      "M2 other wallet",
      m2.replacen(
        &crypto::hex(&a),
        "2222222222222222222222222222222222222222",
        1,
      ),
      Unlisted,
    ),
    (
      "M2 checksummed wallet",
      m2.replacen(&format!("0x{}", crypto::hex(&a)), &wallet_address_text(), 1),
      Unlisted,
    ),
    (
      "M2 extra key",
      m2.replacen("\"wave_id\":\"w-1\"", "\"wave_id\":\"w-1\",\"x\":1", 1),
      Unlisted,
    ),
    (
      "M2 expiry",
      m2.replacen("1800000300000", "1800000300001", 1),
      Unlisted,
    ),
    (
      "M2 float",
      m2.replacen("\"config_version\":0", "\"config_version\":0.0", 1),
      Unlisted,
    ),
    (
      "M2 other domain",
      m2.replacen("6529-competition-v1", "6529-competition-v2", 1),
      Unlisted,
    ),
    ("free text", "Hello from 6529".into(), Unlisted),
  ];
  for (label, text, expected) in cases {
    assert_eq!(verdict(&text, &a), expected, "{label}: {text:?}");
  }
  // Invalid UTF-8.
  assert_eq!(
    messages::classify(
      &[0xff, 0xfe],
      &MessageContext {
        address: &a,
        origin: ORIGIN
      }
    ),
    Unreadable
  );
}

// ---------------------------------------------------------------------------
// F7: the typed-data allow-list

#[test]
fn the_typed_data_table_matches_the_website_constants() {
  let web: Value = serde_json::from_str(include_str!("testdata/website-schemas.json")).unwrap();
  assert_eq!(web["DESKTOP_GRANT_ORIGIN"], schemas::DESKTOP_GRANT_ORIGIN);
  let table = schemas::allowed_schemas(1);
  let find = |name: &str| table.iter().find(|s| s.name == name).unwrap();
  let strip_domain = |types: &Value| {
    let mut t = types.as_object().unwrap().clone();
    t.remove("EIP712Domain");
    Value::Object(t)
  };
  for (name, key, version) in [
    ("encrypted-messages-grant-v1", "grant", "v1"),
    ("encrypted-messages-grant-v2", "grant", "v2"),
    ("signed-messages-grant-v1", "appGrant", "v1"),
    ("signed-messages-grant-v2", "appGrant", "v2"),
  ] {
    let s = find(name);
    assert_eq!(s.primary_type, web[key]["primaryType"], "{name}");
    assert_eq!(s.domain, web[key][version]["domain"], "{name}");
    assert_eq!(s.types, strip_domain(&web[key][version]["types"]), "{name}");
  }
  let memes = find("memes-submission");
  assert_eq!(memes.primary_type, web["memes"]["primaryType"]);
  assert_eq!(memes.domain, web["memes"]["domain"]);
  assert_eq!(memes.types, strip_domain(&web["memes"]["types"]));
  let cms = find("profile-site-publish");
  assert_eq!(cms.primary_type, web["profileCms"]["primaryType"]);
  assert_eq!(
    cms.domain,
    json!({"name": web["profileCms"]["name"], "version": web["profileCms"]["version"], "chainId": 1})
  );
  assert_eq!(cms.types, web["profileCms"]["types"]);
  // Plus one SafeTx schema per pinned Safe (checked against website-safetx.json).
  let safe = find("safe-tx");
  assert_eq!(safe.primary_type, "SafeTx");
  assert_eq!(safe.types, safe_tx::types());
  let pq = find("pq-enrolment");
  assert_eq!(pq.primary_type, web["pqEnrolment"]["primaryType"]);
  assert_eq!(pq.domain, web["pqEnrolment"]["domain"]);
  assert_eq!(pq.types, strip_domain(&web["pqEnrolment"]["types"]));
  assert_eq!(schemas::PQ_STATEMENT, web["pqEnrolment"]["statement"]);
  assert_eq!(table.len(), 7 + safe_tx::PINS.len());
}

#[test]
fn allow_listed_typed_data_is_forwarded_and_verifies() {
  for name in ["e2eeGrant", "appGrant", "memesSubmission", "profileCms"] {
    let t = website_typed(name);
    let request = parse_request(
      &typed_input(t["payload"].as_str().unwrap()),
      &CHAINS,
      ORIGIN,
    )
    .unwrap_or_else(|p| panic!("{name}: {p:?}"));
    assert_eq!(
      format!("0x{}", crypto::hex(&request.digest)),
      t["digest"].as_str().unwrap(),
      "{name}"
    );
    let sig: [u8; 65] = crypto::parse_hex_bytes(t["signature"].as_str().unwrap())
      .unwrap()
      .try_into()
      .unwrap();
    assert_eq!(
      crypto::recover(&request.digest, &sig),
      Some(wallet_address())
    );
  }
}

#[test]
fn typed_data_off_the_allow_list_is_refused() {
  let other = "0x2222222222222222222222222222222222222222";
  let edit = |name: &str, f: &dyn Fn(&mut Value)| {
    let mut p = website_payload(name);
    f(&mut p);
    typed_problem(&p)
  };
  let with_domain_type = |p: &mut Value| {
    let t = schemas::domain_type(p["domain"].as_object().unwrap());
    p["types"]["EIP712Domain"] = t;
  };
  let cases: Vec<(&str, Option<Problem>, Problem)> = vec![
    (
      "e2ee other wallet",
      edit("e2eeGrant", &|p| p["message"]["wallet"] = json!(other)),
      Problem::WrongWallet,
    ),
    (
      "e2ee web origin",
      edit("e2eeGrant", &|p| p["message"]["origin"] = json!("6529.io")),
      Problem::WrongOrigin,
    ),
    (
      "e2ee statement",
      edit("e2eeGrant", &|p| {
        p["message"]["statement"] = json!("Let me in.")
      }),
      Problem::StatementMismatch,
    ),
    (
      "e2ee expiry vs statement",
      edit("e2eeGrant", &|p| {
        p["message"]["expiresAt"] = json!("1815552060")
      }),
      Problem::StatementMismatch,
    ),
    (
      "e2ee other salt",
      edit("e2eeGrant", &|p| {
        p["domain"]["salt"] = json!(format!("0x{}", "00".repeat(32)))
      }),
      Problem::UnknownTypedData,
    ),
    (
      "e2ee extra domain field",
      edit("e2eeGrant", &|p| {
        p["domain"]["chainId"] = json!(1);
        with_domain_type(p);
      }),
      Problem::UnknownTypedData,
    ),
    (
      "app grant other wallet",
      edit("appGrant", &|p| p["message"]["wallet"] = json!(other)),
      Problem::WrongWallet,
    ),
    (
      "app grant web origin",
      edit("appGrant", &|p| p["message"]["origin"] = json!("6529.io")),
      Problem::WrongOrigin,
    ),
    (
      "app grant unaligned expiry",
      edit("appGrant", &|p| {
        p["message"]["expiresAt"] = json!("1815552001")
      }),
      Problem::StatementMismatch,
    ),
    (
      "app grant over 181 days",
      edit("appGrant", &|p| {
        p["message"]["expiresAt"] = json!("1818000000")
      }),
      Problem::StatementMismatch,
    ),
    (
      "memes other wallet",
      edit("memesSubmission", &|p| {
        p["message"]["Verification"]["Wallet"] = json!(other)
      }),
      Problem::WrongWallet,
    ),
    (
      "memes other origin",
      edit("memesSubmission", &|p| {
        p["message"]["Verification"]["Origin"] = json!("https://6529.io")
      }),
      Problem::WrongOrigin,
    ),
    (
      "memes field renamed",
      edit("memesSubmission", &|p| {
        p["types"]["MemeCardSubmission"][0]["name"] = json!("Act");
        let m = p["message"].as_object_mut().unwrap();
        let v = m.remove("Action").unwrap();
        m.insert("Act".into(), v);
      }),
      Problem::UnknownTypedData,
    ),
    (
      "cms with verifyingContract",
      edit("profileCms", &|p| {
        p["domain"]["verifyingContract"] = json!(other);
        with_domain_type(p);
      }),
      Problem::UnknownTypedData,
    ),
    (
      "EIP712Domain type out of order",
      edit("profileCms", &|p| {
        p["types"]["EIP712Domain"] = json!([
          {"name": "version", "type": "string"},
          {"name": "name", "type": "string"},
          {"name": "chainId", "type": "uint256"},
        ]);
      }),
      Problem::UnknownTypedData,
    ),
  ];
  for (label, got, want) in cases {
    assert_eq!(got, Some(want), "{label}");
    assert_eq!(want.code(), BridgeCode::Refused);
  }
  // Permit-style typed data (any generic payload) is refused.
  let domain =
    json!({"name": "USD Coin", "version": "2", "chainId": 1, "verifyingContract": other});
  let permit = json!({
    "domain": domain,
    "types": {
      "EIP712Domain": schemas::domain_type(domain.as_object().unwrap()),
      "Permit": [
        {"name": "owner", "type": "address"}, {"name": "spender", "type": "address"},
        {"name": "value", "type": "uint256"}, {"name": "nonce", "type": "uint256"},
        {"name": "deadline", "type": "uint256"}
      ]
    },
    "primaryType": "Permit",
    "message": {"owner": wallet_address_text(), "spender": other, "value": "1", "nonce": "0", "deadline": "1"}
  });
  assert_eq!(typed_problem(&permit), Some(Problem::UnknownTypedData));
}

/// F8: wallets JSON.parse the payload, so integers beyond 2^53-1 must be
/// strings; as JSON numbers they are refused.
#[test]
fn big_integers_must_be_strings() {
  let mut p = website_payload("profileCms");
  p["message"]["deadline"] = json!(9_007_199_254_740_993u64);
  assert_eq!(typed_problem(&p), Some(Problem::UnhashableTypedData));
  p["message"]["deadline"] = json!("9007199254740993");
  assert_eq!(typed_problem(&p), None);
}

// ---------------------------------------------------------------------------
// Contract changes: chain ids, result keys, lifetime

#[test]
fn chain_ids_are_read_exactly_within_the_safe_range() {
  let ok = [
    (json!(1), 1),
    (json!("0x1"), 1),
    (json!("0xaa36a7"), 11_155_111),
    (json!("11155111"), 11_155_111),
    (json!(9_007_199_254_740_991u64), 9_007_199_254_740_991),
    (json!("9007199254740991"), 9_007_199_254_740_991),
    (json!("0x1fffffffffffff"), 9_007_199_254_740_991),
    (json!("0x000000000000001"), 1),
  ];
  for (value, want) in ok {
    assert_eq!(contract::read_chain_id(&value), Some(want), "{value}");
  }
  for value in [
    json!(0),
    json!(-1),
    json!(1.5),
    json!(9_007_199_254_740_992u64),
    json!("9007199254740992"),
    json!("0x20000000000000"),
    json!("0xffffffffffffffff"),
    json!("0x00000000000000001"),
    json!("99999999999999999999"),
    json!("123456789012345678901"),
    json!("0"),
    json!("01"),
    json!("0x"),
    json!("1e3"),
    json!(null),
  ] {
    assert_eq!(contract::read_chain_id(&value), None, "{value}");
  }
}

#[test]
fn results_must_have_exactly_the_contract_keys() {
  let sig = signature_hex();
  assert!(body_of(&json!({"v": 1, "id": ID, "ok": true, "value": sig})).is_some());
  for value in [
    json!({"v": 1, "id": ID, "ok": true, "value": sig, "code": "rejected"}),
    json!({"v": 1, "id": ID, "ok": false, "code": "rejected", "value": sig}),
    json!({"v": 1, "id": ID, "ok": false, "code": "rejected", "x": 1}),
    json!({"v": 1, "id": ID, "ok": true}),
    json!({"v": 1, "ok": false, "code": "rejected"}),
  ] {
    assert!(parse_result_head(&value).is_none(), "{value}");
  }
}

#[test]
fn the_host_never_emits_an_envelope_that_has_already_expired() {
  let s = setup();
  let handle = start(&s, flow_input("lifetime"));
  let envelope = browser_reads(&wait_opened(&s, 1));
  let issued = envelope["issuedAt"].as_u64().unwrap();
  let expires = envelope["expiresAt"].as_u64().unwrap();
  assert!(expires > issued && expires - issued <= contract::REQUEST_TTL_MS);
  s.fwd.cancel();
  handle.join().unwrap();
}

// ---------------------------------------------------------------------------
// F4, F5, F9

#[test]
fn reopen_is_limited_per_interval_and_per_request() {
  let s = setup();
  let handle = start(&s, flow_input("reopen limits"));
  wait_opened(&s, 1);
  assert!(!s.fwd.reopen(), "too soon after the first open");
  for i in 0..MAX_REOPENS {
    s.fwd.test_age_last_open(REOPEN_INTERVAL);
    assert!(s.fwd.reopen(), "reopen {i}");
    assert!(!s.fwd.reopen(), "a second reopen in the same interval");
  }
  s.fwd.test_age_last_open(REOPEN_INTERVAL);
  assert!(!s.fwd.reopen(), "more than MAX_REOPENS");
  assert_eq!(s.host.opened().len(), 1 + MAX_REOPENS as usize);
  s.fwd.cancel();
  handle.join().unwrap();
}

#[test]
fn a_request_cancel_burst_opens_one_tab() {
  let s = setup();
  for i in 0..30 {
    let fwd = s.fwd.clone();
    let input = flow_input(&format!("burst {i}"));
    let handle = std::thread::spawn(move || fwd.request(&input));
    // Either it opened (first round) or it is refused during the cool-down.
    let deadline = Instant::now() + Duration::from_secs(5);
    while s.fwd.test_pending_id().is_none() && !handle.is_finished() && Instant::now() < deadline {
      std::thread::sleep(Duration::from_millis(1));
    }
    s.fwd.cancel();
    let response = handle.join().unwrap();
    if i > 0 {
      assert_eq!(
        response,
        BridgeResponse::fail(BridgeCode::Busy, "cooling-down"),
        "round {i}"
      );
    }
  }
  // At most the first round opened a tab (none if it was cancelled first).
  let opened = s.host.opened().len();
  assert!(opened <= 1, "{opened} tabs");
  // After the cool-down a new request opens again.
  s.fwd.test_end_cooldown();
  let handle = start(&s, flow_input("after cool-down"));
  wait_opened(&s, opened + 1);
  s.fwd.cancel();
  handle.join().unwrap();
}

#[test]
fn signatures_reach_the_page_in_canonical_form() {
  let s = setup();
  for (round, form) in ["v0", "high-s", "low"].iter().enumerate() {
    s.fwd.test_end_cooldown();
    let input = flow_input(&format!("canonical {form}"));
    let handle = start(&s, input.clone());
    let id = browser_reads(&wait_opened(&s, round + 1))["id"]
      .as_str()
      .unwrap()
      .to_owned();
    let low = wallet_sign(&digest_of(&input));
    let sent = match *form {
      "v0" => {
        let mut b = crypto::parse_hex_bytes(&low).unwrap();
        b[64] -= 27;
        format!("0x{}", crypto::hex(&b))
      }
      "high-s" => high_s_twin(&low),
      _ => low.clone(),
    };
    s.fwd.receive_return(&answer_ok(&id, &sent));
    assert_eq!(handle.join().unwrap(), BridgeResponse::Ok(low), "{form}");
  }
}

#[test]
fn dropped_link_lines_are_rate_limited() {
  let s = setup();
  for i in 0..200 {
    let data = json!({"v": 1, "id": format!("{:0>43}", i), "ok": false, "code": "rejected"});
    assert_eq!(
      s.fwd.receive_return(&data),
      ReturnOutcome::Dropped(DropReason::Unknown)
    );
  }
  assert_eq!(s.fwd.drop_counts().unknown, 200);
  let lines = s
    .host
    .logs
    .lock()
    .unwrap()
    .iter()
    .filter(|l| l.contains("return link"))
    .count();
  assert_eq!(lines, 11, "10 single lines and one summary");
  // A later summary only after the interval.
  let later = Instant::now() + Duration::from_secs(61);
  assert!(s
    .fwd
    .test_drop_log_line(DropReason::Unknown, later)
    .is_some());
  assert!(s
    .fwd
    .test_drop_log_line(DropReason::Unknown, later)
    .is_none());
}

/// Contract change 23:25 UTC (FINAL size rule): acceptance uses the
/// website's worst-case formula (every envelope field at its longest).
/// Vectors from the website's own test (`longestFitting` for a three-byte
/// character and for one JSON escapes twice), computed with its rule.
#[test]
fn the_size_rule_matches_the_website_boundaries() {
  let address = "0x1111111111111111111111111111111111111111";
  let typed = |text: String| {
    let payload = json!({
      "domain": {"name": "6529", "version": "1", "chainId": 1},
      "types": {
        "EIP712Domain": [
          {"name": "name", "type": "string"},
          {"name": "version", "type": "string"},
          {"name": "chainId", "type": "uint256"}
        ],
        "Note": [{"name": "text", "type": "string"}]
      },
      "primaryType": "Note",
      "message": {"text": text}
    });
    RequestInput {
      method: "eth_signTypedData_v4".into(),
      params: vec![address.into(), payload.to_string()].into(),
      address: address.into(),
      chain_id: 1,
      context: None,
    }
  };
  // website: euro 7935, quote 5951 (testdata comment in this test).
  for (ch, longest) in [("€", 7935usize), ("\"", 5951)] {
    assert!(contract::fits_fragment(&typed(ch.repeat(longest))), "{ch}");
    assert!(
      !contract::fits_fragment(&typed(ch.repeat(longest + 1))),
      "{ch}"
    );
  }
}

/// The host refuses `too-large` exactly when the website's rule does, and
/// the fragment it then builds always fits the page's cap.
#[test]
fn the_fragment_cap_is_exact() {
  let input_for = |quotes: usize| {
    let mut p = website_payload("profileCms");
    p["message"]["storageUri"] = json!("\"".repeat(quotes));
    typed_input(&p.to_string())
  };
  let fits = |quotes: usize| {
    let input = input_for(quotes);
    let params = input["params"]
      .as_array()
      .unwrap()
      .iter()
      .map(|p| p.as_str().unwrap().to_owned())
      .collect::<Vec<_>>();
    contract::fits_fragment(&RequestInput {
      method: "eth_signTypedData_v4".into(),
      params: params.into(),
      address: wallet_address_text(),
      chain_id: 1,
      context: None,
    })
  };
  let boundary = (5000..7000)
    .find(|n| !fits(*n))
    .expect("the cap is reachable within the typed-data size limit");
  for n in [boundary - 2, boundary - 1, boundary, boundary + 1] {
    let input = input_for(n);
    let expect_fit = fits(n);
    assert_eq!(
      problem(&input),
      if expect_fit {
        None
      } else {
        Some(Problem::TooLarge)
      },
      "quotes {n}"
    );
    let s = setup();
    let handle = start(&s, input);
    let deadline = Instant::now() + Duration::from_secs(5);
    while s.host.opened().is_empty() && !handle.is_finished() && Instant::now() < deadline {
      std::thread::sleep(Duration::from_millis(1));
    }
    let opened = s.host.opened();
    s.fwd.cancel();
    let response = handle.join().unwrap();
    assert_eq!(!opened.is_empty(), expect_fit, "quotes {n}");
    if expect_fit {
      let fragment = &opened[0][opened[0].find('#').unwrap()..];
      assert!(fragment.len() <= contract::MAX_ENVELOPE_CHARS);
    } else {
      assert_eq!(
        response,
        BridgeResponse::fail(BridgeCode::Invalid, "too-large")
      );
    }
  }
}

/// Website review round (01:36 UTC): impossible calendar dates, the 5-minute
/// message lifetime, and empty entry or drop ids are refused.
#[test]
fn message_dates_lifetime_and_ids_follow_the_website() {
  let a = wallet_address();
  let m1 = drop_message("dates");
  for time in [
    "2026-13-14T12:00:00.000Z",
    "2026-02-30T12:00:00.000Z",
    "2026-11-14T25:00:00.000Z",
    "2026-11-14T12:60:00.000Z",
    "2026-11-14T12:00:60.000Z",
    "2026-11-31T12:00:00.000Z",
  ] {
    let text = m1.replacen(
      "Issued At: 2026-11-14T12:00:00.000Z",
      &format!("Issued At: {time}"),
      1,
    );
    assert_eq!(verdict(&text, &a), MessageVerdict::Unlisted, "{time}");
  }
  // A leap day is a real date.
  let leap = m1
    .replacen("2026-11-14T12:00:00.000Z", "2028-02-29T23:57:00.000Z", 1)
    .replacen("2026-11-14T12:05:00.000Z", "2028-03-01T00:02:00.000Z", 1);
  assert_eq!(
    verdict(&leap, &a),
    MessageVerdict::Allowed("structured-drop-v2")
  );
  assert_eq!(messages::WALLET_MESSAGE_TTL_MS, 300_000);

  let m2 = |entry: &str, drop: &str| {
    format!(
      r#"{{"action":"VOTE_SET","actor_profile_id":"p-1","actor_wallet":"0x{}","audience":"api.6529.io","chain_id":1,"competition_entry_id":{entry},"competition_id":"c-1","config_version":3,"domain":"6529-competition-v1","drop_id":{drop},"expires_at":1800000300000,"issued_at":1800000000000,"nonce":"00000000-0000-4000-8000-000000000001","payload_hash":"{}","wave_id":"w-1"}}"#,
      crypto::hex(&a),
      "2c".repeat(32)
    )
  };
  assert_eq!(
    verdict(&m2("\"e-1\"", "null"), &a),
    MessageVerdict::Allowed("decision-v1")
  );
  assert_eq!(
    verdict(&m2("null", "\"d-1\""), &a),
    MessageVerdict::Allowed("decision-v1")
  );
  assert_eq!(verdict(&m2("\"\"", "null"), &a), MessageVerdict::Unlisted);
  assert_eq!(verdict(&m2("null", "\"\""), &a), MessageVerdict::Unlisted);
  // Website refusal words for messages.
  assert_eq!(Problem::UnlistedMessage.reason(), "unknown-message");
  assert_eq!(Problem::SignInChallenge.reason(), "sign-in-message");
}

/// The website's "every signed field is checked" cases for the
/// signed-messages grant: the statement is re-rendered from the fields.
#[test]
fn signed_messages_grant_every_field_is_checked() {
  let edit = |f: &dyn Fn(&mut Map<String, Value>)| {
    let mut p = website_payload("appGrant");
    f(p["message"].as_object_mut().unwrap());
    typed_problem(&p)
  };
  let new_prefix = |key: &str| format!("0x{}{}", "ef".repeat(4), &key[10..]);
  let num = |m: &Map<String, Value>, k: &str| m[k].as_str().unwrap().parse::<u64>().unwrap();
  let mismatch = Some(Problem::StatementMismatch);
  assert_eq!(edit(&|_| {}), None);
  assert_eq!(
    edit(&|m| {
      m.insert("scopes".into(), json!("post,edit,delete,react,vote"));
    }),
    mismatch
  );
  assert_eq!(
    edit(&|m| {
      let e = num(m, "expiresAt") + 86_400;
      m.insert("expiresAt".into(), json!(e.to_string()));
    }),
    mismatch
  );
  assert_eq!(
    edit(&|m| {
      let k = new_prefix(m["deviceKey"].as_str().unwrap());
      m.insert("deviceKey".into(), json!(k));
    }),
    mismatch
  );
  assert_eq!(
    edit(&|m| {
      let k = new_prefix(m["mlsDeviceKey"].as_str().unwrap());
      m.insert("mlsDeviceKey".into(), json!(k));
    }),
    mismatch
  );
  assert_eq!(
    edit(&|m| {
      m.insert(
        "mlsDeviceKey".into(),
        json!(format!("0x{}", "00".repeat(32))),
      );
    }),
    mismatch
  );
  assert_eq!(
    edit(&|m| {
      m.insert("ciphersuites".into(), json!([3, 3]));
    }),
    mismatch
  );
  assert_eq!(
    edit(&|m| {
      m.insert("issuedAt".into(), json!("1"));
    }),
    mismatch
  );
  assert_eq!(
    edit(&|m| {
      let e = num(m, "expiresAt") + 60;
      m.insert("issuedAt".into(), json!(e.to_string()));
    }),
    mismatch
  );
  assert_eq!(
    edit(&|m| {
      m.insert(
        "wallet".into(),
        json!("0x2222222222222222222222222222222222222222"),
      );
    }),
    Some(Problem::WrongWallet)
  );
  assert_eq!(
    edit(&|m| {
      m.insert("origin".into(), json!("6529.io"));
    }),
    Some(Problem::WrongOrigin)
  );
  // An issue time within the lifetime is fine (the statement names only the expiry).
  assert_eq!(
    edit(&|m| {
      let i = num(m, "issuedAt") - 60;
      m.insert("issuedAt".into(), json!(i.to_string()));
    }),
    None
  );
}

/// Never panic on any input: random bytes and mutated valid requests go
/// through every parser (deep links, results, requests, messages, typed
/// data) and come back as a value or a typed refusal.
#[test]
fn no_parser_panics_on_random_or_mutated_input() {
  let mut rng = XorShift(0x5eed_6529_0bad_cafe);
  let seeds: Vec<String> = vec![
    flow_input("fuzz").to_string(),
    with_context(
      flow_input("fuzz"),
      json!("{\"v\":1,\"kind\":\"drop\",\"terms\":null}"),
    )
    .to_string(),
    typed_input(website_typed("e2eeGrant")["payload"].as_str().unwrap()).to_string(),
    typed_input(website_typed("appGrant")["payload"].as_str().unwrap()).to_string(),
    typed_input(
      website_typed("memesSubmission")["payload"]
        .as_str()
        .unwrap(),
    )
    .to_string(),
    typed_input(website_typed("profileCms")["payload"].as_str().unwrap()).to_string(),
    json!({"v": 1, "id": ID, "ok": true, "value": signature_hex()}).to_string(),
  ];
  let alphabet: &[u8] = b"{}[]\":,0123456789abcdefx-.\\ \nuAZ\x00\xff\xc3\xa9\xe2\x82\xac";
  let mutate = |rng: &mut XorShift, s: &str| -> Vec<u8> {
    let mut b = s.as_bytes().to_vec();
    for _ in 0..(1 + rng.next() % 6) {
      if b.is_empty() {
        break;
      }
      let i = (rng.next() as usize) % b.len();
      match rng.next() % 4 {
        0 => b[i] = alphabet[(rng.next() as usize) % alphabet.len()],
        1 => {
          b.remove(i);
        }
        2 => b.insert(i, alphabet[(rng.next() as usize) % alphabet.len()]),
        _ => b.truncate(i),
      }
    }
    b
  };
  let check_text = |text: &str| {
    let _ = crate::deeplink::parse(
      &format!("localcore6529://wallet?data={text}"),
      "localcore6529",
    );
    let _ = crate::deeplink::parse(text, "localcore6529");
    if let Ok(v) = serde_json::from_str::<Value>(text) {
      let _ = parse_request(&v, &contract::ALLOWED_CHAIN_IDS, ORIGIN);
      if let Some(head) = parse_result_head(&v) {
        let _ = head.body();
      }
      // The same value as a typed-data payload and as a message.
      let _ = problem(&typed_input(text));
      let _ = messages::classify(
        text.as_bytes(),
        &MessageContext {
          address: &wallet_address(),
          origin: ORIGIN,
        },
      );
    }
  };
  for round in 0..4000 {
    let bytes = if round % 4 == 0 {
      (0..(rng.next() % 200)).map(|_| rng.next() as u8).collect()
    } else {
      let seed = seeds[(rng.next() as usize) % seeds.len()].clone();
      mutate(&mut rng, &seed)
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    check_text(&text);
    let _ = messages::classify(
      &bytes,
      &MessageContext {
        address: &wallet_address(),
        origin: ORIGIN,
      },
    );
    let _ = problem(&personal_input_bytes(&bytes));
    // Mutate the inner payload string of a typed request, too.
    if round % 3 == 0 {
      let payload = website_typed("appGrant")["payload"]
        .as_str()
        .unwrap()
        .to_owned();
      let mutated = String::from_utf8_lossy(&mutate(&mut rng, &payload)).into_owned();
      let _ = problem(&typed_input(&mutated));
    }
  }
  // Deep nesting and the website's odd atoms.
  let deep = format!("{}1{}", "[".repeat(5000), "]".repeat(5000));
  let payload =
    format!(r#"{{"domain":{{}},"types":{{"A":[]}},"primaryType":"A","message":{{"a":{deep}}}}}"#);
  assert!(problem(&typed_input(&payload)).is_some());
  for atom in [
    "__proto__",
    "constructor",
    "",
    "0x",
    "1e308",
    "2026-13-14T00:00:00.000Z",
  ] {
    assert!(problem(&personal_input(atom)).is_some(), "{atom:?}");
  }
}

fn personal_input_bytes(bytes: &[u8]) -> Value {
  json!({
    "method": "personal_sign",
    "params": [format!("0x{}", crypto::hex(bytes)), wallet_address_text()],
    "address": wallet_address_text(),
    "chainId": 1,
  })
}

// ---------------------------------------------------------------------------
// Contract change 04:41 UTC: a `personal_sign` request's optional `context`
// (ported from the website's "parseWalletRequest: context" tests).

fn with_context(mut input: Value, context: Value) -> Value {
  input["context"] = context;
  input
}

#[test]
fn context_is_kept_as_sent() {
  let context = r#"{"kind":"drop","v":1}"#;
  let request = parse_request(
    &with_context(flow_input("ctx"), json!(context)),
    &CHAINS,
    ORIGIN,
  )
  .unwrap();
  assert_eq!(request.input.context.as_deref(), Some(context));
  // Without context the envelope carries no `context` key at all.
  let plain = parse_request(&flow_input("ctx"), &CHAINS, ORIGIN).unwrap();
  assert_eq!(plain.input.context, None);
  let plain_json = String::from_utf8(contract::encode_envelope(&Envelope {
    v: 1,
    id: ID,
    scheme: "core6529",
    origin: ORIGIN,
    issued_at: 1,
    expires_at: 2,
    request: &plain.input,
  }))
  .unwrap();
  assert!(!plain_json.contains("\"context\""));
}

#[test]
fn context_refusals_match_the_website() {
  for value in [json!(""), json!(1), json!(null), json!({}), json!(["x"])] {
    assert_eq!(
      problem(&with_context(flow_input("ctx"), value.clone())),
      Some(Problem::InvalidParams),
      "{value}"
    );
  }
  // The cap counts UTF-8 bytes: 16 KiB exactly fits, one more does not.
  let at_limit = "é".repeat(8 * 1024);
  assert_eq!(at_limit.len(), contract::MAX_CONTEXT_BYTES);
  assert_eq!(
    problem(&with_context(flow_input("ctx"), json!(at_limit))),
    None
  );
  assert_eq!(
    problem(&with_context(
      flow_input("ctx"),
      json!(format!("{at_limit}a"))
    )),
    Some(Problem::TooLarge)
  );
  // Context on typed data, and any other extra key.
  let typed = typed_input(website_typed("profileCms")["payload"].as_str().unwrap());
  assert_eq!(problem(&typed), None);
  assert_eq!(
    problem(&with_context(typed, json!("{}"))),
    Some(Problem::InvalidParams)
  );
  let mut extra = flow_input("ctx");
  extra["label"] = json!("x");
  assert_eq!(problem(&extra), Some(Problem::InvalidParams));
  // Context never relaxes the message rules.
  assert_eq!(
    problem(&with_context(
      personal_input("Vote for entry 7"),
      json!("{}")
    )),
    Some(Problem::UnlistedMessage)
  );
}

#[test]
fn context_counts_toward_the_fragment_size() {
  let big = RequestInput {
    method: "personal_sign".into(),
    params: vec![
      format!("0x{}", "61".repeat(8 * 1024)),
      "0x1111111111111111111111111111111111111111".into(),
    ]
    .into(),
    address: "0x1111111111111111111111111111111111111111".into(),
    chain_id: 1,
    context: None,
  };
  assert!(contract::fits_fragment(&big));
  let with = RequestInput {
    context: Some("a".repeat(16 * 1024)),
    ..big
  };
  assert!(!contract::fits_fragment(&with));
  // Through the full parser: an allow-listed message plus the largest
  // context is still refused when the envelope would be too large.
  assert_eq!(
    problem(&with_context(
      flow_input("ctx"),
      json!("\"".repeat(16 * 1024))
    )),
    Some(Problem::TooLarge)
  );
}

/// The host copies `context` into the signed envelope exactly: the browser
/// page reads back the same string, whatever characters it holds.
#[test]
fn context_reaches_the_browser_page_byte_for_byte() {
  let context = "{\"kind\":\"drop\",\"terms\":\"Grüße \\\"q\\\" \u{2028} \u{0001} é 😀\"}";
  let s = setup();
  let input = with_context(flow_input("ctx round trip"), json!(context));
  let handle = start(&s, input.clone());
  let envelope = browser_reads(&wait_opened(&s, 1));
  assert_eq!(envelope["request"]["context"], json!(context));
  assert_eq!(envelope["request"], input);
  let id = envelope["id"].as_str().unwrap().to_owned();
  let signature = wallet_sign(&digest_of(&input));
  s.fwd.receive_return(&answer_ok(&id, &signature));
  assert_eq!(handle.join().unwrap(), BridgeResponse::Ok(signature));
}

#[test]
fn context_survives_random_and_mutated_input() {
  let mut rng = XorShift(0x00c0_ffee_6529_0001);
  let base = flow_input("ctx fuzz");
  for round in 0..1500 {
    let len = (rng.next() % 64) as usize;
    let bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let value = match round % 5 {
      0 => json!(text),
      1 => json!(rng.next()),
      2 => json!([text]),
      3 => serde_json::from_str::<Value>(&text).unwrap_or(json!(null)),
      _ => json!({ "x": text }),
    };
    let result = parse_request(&with_context(base.clone(), value.clone()), &CHAINS, ORIGIN);
    match (&value, result) {
      (Value::String(t), Ok(r)) => assert_eq!(r.input.context.as_deref(), Some(t.as_str())),
      (Value::String(t), Err(p)) => assert!(t.is_empty() && p == Problem::InvalidParams, "{p:?}"),
      (_, Ok(_)) => panic!("non-string context accepted: {value}"),
      (_, Err(p)) => assert_eq!(p, Problem::InvalidParams),
    }
  }
}

// ---------------------------------------------------------------------------
// Transactions (Wallet Complete step 2): contract v2, the allow-list and its
// shared vectors, the hash check and late results.

const SUBSCRIPTIONS: &str = "0xcaac2b43b1b40edbfaddb5aebde9a90a27e1a3be";
const DELEGATION: &str = "0x2202cb9c00487e7e8ef21e6d8e914b32e709f43d";

fn tx_rules_dump() -> Value {
  serde_json::from_str(include_str!("testdata/website-tx-rules.json")).unwrap()
}

/// Host request-contract vectors (gen-tx-vectors.mjs, viem calldata).
fn tx_vectors() -> Value {
  serde_json::from_str(include_str!("testdata/tx-request-vectors.json")).unwrap()
}

/// The website's shared transaction vectors (its own test asserts each).
fn website_tx_vectors() -> Value {
  serde_json::from_str(include_str!("testdata/website-transactions.json")).unwrap()
}

fn tx_params(to: &str, data: &str, value: &str) -> Value {
  json!({
    "from": wallet_address_text().to_lowercase(),
    "to": to,
    "data": data,
    "value": value,
  })
}

fn tx_input(params: &Value) -> Value {
  json!({
    "method": "eth_sendTransaction",
    "params": [params],
    "address": wallet_address_text(),
    "chainId": 1,
  })
}

/// An allowed top-up of `wei` (as a quantity) to the subscriptions contract.
fn top_up(value: &str) -> Value {
  tx_input(&tx_params(SUBSCRIPTIONS, "0x", value))
}

/// The website's dump of its rules module is the host table, field for
/// field, and the capability hash is the SHA-256 of its canonical JSON.
#[test]
fn the_transaction_table_matches_the_website_dump() {
  let dump = tx_rules_dump();
  assert_eq!(transactions::table(), dump);
  assert_eq!(transactions::table_problem(), None);
  assert_eq!(
    transactions::check_table(&dump),
    Ok(dump["rules"].as_array().unwrap().len())
  );
  let canonical = transactions::canonical_json(&dump);
  assert_eq!(
    transactions::rules_hash(),
    crypto::hex(&crypto::sha256(canonical.as_bytes()))
  );
  assert_eq!(transactions::rules_hash().len(), 64);
  // The hash the website published for this table (its
  // `walletTransactionRulesHash()` at the generating commit).
  assert_eq!(
    transactions::rules_hash(),
    "bf678532e061fc22eaa13a5e2ee87479b01010a9ed0f89311cafcb35099c0836"
  );
}

/// Every selector in the table is keccak-256 of its signature, and the
/// step 2 selectors are the design's (computed there with viem).
#[test]
fn transaction_rule_selectors_match_the_design() {
  let table = transactions::table();
  let mut seen = Vec::new();
  for rule in table["rules"].as_array().unwrap() {
    if let Some(signature) = rule["signature"].as_str() {
      let digest = crypto::keccak256(signature.as_bytes());
      assert_eq!(
        rule["selector"].as_str().unwrap(),
        format!("0x{}", crypto::hex(&digest[..4])),
        "{signature}"
      );
      seen.push((
        rule["id"].as_str().unwrap().to_owned(),
        rule["selector"].as_str().unwrap().to_owned(),
      ));
    } else {
      assert_eq!(rule["selector"], Value::Null);
    }
  }
  for (id, selector) in [
    ("delegation.register", "0x2a243ce7"),
    ("delegation.registerAsManager", "0x4b402f27"),
    ("delegation.update", "0x850e8e06"),
    ("delegation.batchRegister", "0x9bccd56c"),
    ("delegation.revoke", "0x66ff484d"),
    ("delegation.revokeAsManager", "0x7ed01e12"),
    ("delegation.batchRevoke", "0xf793b96e"),
    ("delegation.lockCollection", "0xd6a0a3d5"),
    ("delegation.lockUseCase", "0xa4fa0303"),
    ("memes.mint", "0xfa2b068f"),
    ("memes.mintBatch", "0x26c858a4"),
    ("memes.mintProxy", "0x07591acc"),
    ("nextgen.mint", "0xb047168f"),
    ("nft.transfer721", "0x42842e0e"),
    ("nft.transfer1155", "0xf242432a"),
    ("nft.batchTransfer1155", "0x2eb2c2d6"),
    ("provenance.openRelease", "0xe2fb5f87"),
    ("provenance.publish", "0x19f8e2c2"),
    ("provenance.sealRelease", "0xe672920c"),
  ] {
    assert!(
      seen.contains(&(id.to_owned(), selector.to_owned())),
      "{id} {selector}"
    );
  }
  // No approvals, `transferFrom`, burn-to-mint or admin calls; the safe
  // transfer selectors only under the transfer rules.
  for selector in [
    "0x095ea7b3",
    "0xa22cb465",
    "0x23b872dd",
    "0x03752850",
    "0x319a9395",
  ] {
    assert!(seen.iter().all(|(_, s)| s != selector), "{selector}");
  }
  for (id, selector) in &seen {
    if ["0x42842e0e", "0xf242432a", "0x2eb2c2d6"].contains(&selector.as_str()) {
      assert!(id.starts_with("nft."), "{id} {selector}");
    }
  }
}

/// The host's request-contract vectors: each request gets exactly the
/// expected answer (shape refusals included).
#[test]
fn transaction_request_vectors() {
  let v = tx_vectors();
  assert_eq!(
    v["from"].as_str().unwrap(),
    wallet_address_text().to_lowercase()
  );
  let vectors = v["vectors"].as_array().unwrap();
  assert!(vectors.len() >= 90);
  let mut rules_hit = std::collections::BTreeSet::new();
  for vector in vectors {
    let name = vector["name"].as_str().unwrap();
    let expect = &vector["expect"];
    let got = parse_request(&vector["request"], &contract::ALLOWED_CHAIN_IDS, ORIGIN);
    match got {
      Ok(request) => {
        assert_eq!(expect["ok"], true, "{name}: accepted, expected {expect}");
        let tx = request.transaction.as_ref().expect("a transaction");
        let allowed = transactions::check(tx).unwrap();
        assert_eq!(allowed.rule_id, expect["rule"].as_str().unwrap(), "{name}");
        assert_eq!(
          allowed.risk.as_str(),
          expect["risk"].as_str().unwrap(),
          "{name}"
        );
        rules_hit.insert(allowed.rule_id);
        // The envelope carries the request exactly as the page sent it.
        assert_eq!(
          serde_json::to_value(&request.input).unwrap(),
          vector["request"],
          "{name}"
        );
        assert_eq!(request.method, contract::Method::SendTransaction);
      }
      Err(problem) => {
        assert_eq!(expect["ok"], false, "{name}: refused {problem:?}");
        assert_eq!(
          problem.code().as_str(),
          expect["code"].as_str().unwrap(),
          "{name}"
        );
        assert_eq!(
          problem.reason(),
          expect["reason"].as_str().unwrap(),
          "{name}"
        );
      }
    }
  }
  // Every step 2 rule has at least one accepting vector here; the transfer
  // and provenance rules are covered by the website's vectors (below).
  let table = transactions::table();
  for rule in table["rules"].as_array().unwrap() {
    let id = rule["id"].as_str().unwrap();
    if id.starts_with("nft.") || id.starts_with("provenance.") {
      continue;
    }
    assert!(rules_hit.contains(id), "no vector accepts {}", rule["id"]);
  }
}

/// A transaction request serializes to exactly the bytes the website's
/// `JSON.stringify` writes (key order method, params, address, chainId;
/// tx keys from, to, data, value).
#[test]
fn transaction_requests_serialize_like_json_stringify() {
  let input = top_up("0xe7f3e1c8fd4a000");
  let request = parse_request(&input, &CHAINS, ORIGIN).unwrap();
  let address = wallet_address_text();
  let from = address.to_lowercase();
  assert_eq!(
    serde_json::to_string(&request.input).unwrap(),
    format!(
      r#"{{"method":"eth_sendTransaction","params":[{{"from":"{from}","to":"{SUBSCRIPTIONS}","data":"0x","value":"0xe7f3e1c8fd4a000"}}],"address":"{address}","chainId":1}}"#
    )
  );
  // The digest names the request: SHA-256 of those bytes.
  assert_eq!(
    request.digest,
    crypto::sha256(serde_json::to_string(&request.input).unwrap().as_bytes())
  );
  // A signature request still serializes exactly as before (v1 bytes).
  let personal = parse_request(&flow_input("bytes"), &CHAINS, ORIGIN).unwrap();
  assert!(serde_json::to_string(&personal.input)
    .unwrap()
    .starts_with(r#"{"method":"personal_sign","params":["0x"#));
  assert_eq!(personal.transaction, None);
}

#[test]
fn transaction_size_and_fragment_rules() {
  // 10 KiB of calldata is the cap; the envelope still fits the fragment.
  let data = format!("0x2a243ce7{}", "00".repeat(10 * 1024 - 4));
  let at_cap = tx_input(&tx_params(DELEGATION, &data, "0x0"));
  // Allowed by size, refused by the rule (the call does not decode).
  assert_eq!(
    parse_request(&at_cap, &CHAINS, ORIGIN).err(),
    Some(Problem::TransactionRule)
  );
  let input = RequestInput {
    method: "eth_sendTransaction".into(),
    params: contract::Params::Transaction([contract::TxParams {
      from: wallet_address_text().to_lowercase(),
      to: DELEGATION.into(),
      data,
      value: format!("0x{}", "f".repeat(64)),
    }]),
    address: wallet_address_text(),
    chain_id: 11_155_111,
    context: None,
  };
  assert!(contract::fits_fragment(&input));
  let over = tx_input(&tx_params(
    DELEGATION,
    &format!("0x{}", "00".repeat(10 * 1024 + 1)),
    "0x0",
  ));
  assert_eq!(
    parse_request(&over, &CHAINS, ORIGIN).err(),
    Some(Problem::TooLarge)
  );
}

#[test]
fn transaction_results_parse_by_method() {
  let hash = format!("0x{}", "ab".repeat(32));
  let head_of = |value: &Value| {
    parse_result_head(value)
      .unwrap()
      .body_for(contract::Method::SendTransaction)
  };
  assert_eq!(
    head_of(&json!({"v": 1, "id": ID, "ok": true, "value": hash})),
    Some(ResultBody::TransactionHash([0xab; 32]))
  );
  assert_eq!(
    head_of(
      &json!({"v": 1, "id": ID, "ok": true, "value": hash.to_uppercase().replacen("0X", "0x", 1)})
    ),
    Some(ResultBody::TransactionHash([0xab; 32]))
  );
  for bad in [
    format!("0x{}", "ab".repeat(31)),
    format!("0x{}", "ab".repeat(33)),
    "ab".repeat(33),
    signature_hex(),
    format!("0x{}zz", "ab".repeat(31)),
  ] {
    assert_eq!(
      head_of(&json!({"v": 1, "id": ID, "ok": true, "value": bad})),
      None,
      "{bad}"
    );
  }
  assert_eq!(
    head_of(&json!({"v": 1, "id": ID, "ok": false, "code": "rejected"})),
    Some(ResultBody::Failure(ResultFailure::Rejected))
  );
  // A hash is not a signature, and a signature is not a hash.
  assert_eq!(
    body_of(&json!({"v": 1, "id": ID, "ok": true, "value": hash})),
    None
  );
}

#[test]
fn unconfirmed_answers_carry_the_hash_and_nothing_else() {
  let r = BridgeResponse::Unconfirmed {
    code: BridgeCode::Unverified,
    reason: "transaction-not-visible",
    transaction_hash: format!("0x{}", "cd".repeat(32)),
  };
  assert_eq!(
    r.to_value(),
    json!({"ok": false, "code": "unverified", "reason": "transaction-not-visible", "transactionHash": format!("0x{}", "cd".repeat(32))})
  );
  assert_eq!(r.label(), "unverified");
  assert_eq!(Problem::UnknownTransaction.code(), BridgeCode::Refused);
  assert_eq!(Problem::TransactionRule.reason(), "transaction-rule");
}

#[test]
fn request_lifetimes_are_per_method() {
  // rc.5: signatures get five minutes too (they had two).
  assert_eq!(contract::REQUEST_TTL_MS, 300_000);
  assert_eq!(contract::TX_REQUEST_TTL_MS, 300_000);
  assert_eq!(contract::Method::SendTransaction.ttl_ms(), 300_000);
  assert_eq!(contract::Method::PersonalSign.ttl_ms(), 300_000);
  assert_eq!(contract::Method::SignTypedDataV4.ttl_ms(), 300_000);
}

/// A scripted transaction check: records what it was asked, optionally
/// waits until the test releases it, then answers `verdict`.
struct FakeVerifier {
  block: Option<u64>,
  verdict: Mutex<Verdict>,
  gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
  checks: Mutex<Vec<(TxCheck, [u8; 32])>>,
}

impl FakeVerifier {
  fn new(verdict: Verdict) -> Arc<Self> {
    Arc::new(Self {
      block: Some(1000),
      verdict: Mutex::new(verdict),
      gate: Mutex::new(None),
      checks: Mutex::new(Vec::new()),
    })
  }

  /// The next check waits until the returned sender sends (or drops).
  fn hold(&self) -> std::sync::mpsc::Sender<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    *self.gate.lock().unwrap() = Some(rx);
    tx
  }
}

impl TxVerifier for FakeVerifier {
  fn block_number(&self, _: u64, _: &dyn Fn(&str)) -> Option<u64> {
    self.block
  }
  fn verify(&self, check: &TxCheck, hash: &[u8; 32], _: &dyn Fn(&str)) -> Verdict {
    self.checks.lock().unwrap().push((check.clone(), *hash));
    if let Some(gate) = self.gate.lock().unwrap().take() {
      let _ = gate.recv_timeout(Duration::from_secs(10));
    }
    *self.verdict.lock().unwrap()
  }
}

fn tx_setup(verdict: Verdict, ttl: Duration) -> (Setup, Arc<FakeVerifier>) {
  let host = FakeHost::new();
  let verifier = FakeVerifier::new(verdict);
  let fwd = Arc::new(
    Forwarder::with_ttl(host.clone(), shell_signer(), ttl).with_verifier(verifier.clone()),
  );
  (Setup { host, fwd }, verifier)
}

fn answer_hash(id: &str, hash: &[u8; 32]) -> Value {
  json!({"v": 1, "id": id, "ok": true, "value": format!("0x{}", crypto::hex(hash))})
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
  let deadline = Instant::now() + Duration::from_secs(10);
  while !done() {
    assert!(Instant::now() < deadline, "timed out waiting for {what}");
    std::thread::sleep(Duration::from_millis(5));
  }
}

#[test]
fn transaction_round_trip_is_verified_before_success() {
  let (s, verifier) = tx_setup(
    Verdict::Verified,
    Duration::from_millis(contract::TX_REQUEST_TTL_MS),
  );
  let input = top_up("0xe7f3e1c8fd4a000");
  let handle = start(&s, input.clone());
  let envelope = browser_reads(&wait_opened(&s, 1));
  assert_eq!(envelope["request"], input);
  let lifetime = envelope["expiresAt"].as_u64().unwrap() - envelope["issuedAt"].as_u64().unwrap();
  assert_eq!(lifetime, contract::TX_REQUEST_TTL_MS);
  let id = envelope["id"].as_str().unwrap().to_owned();
  assert_eq!(s.fwd.status()["method"], "eth_sendTransaction");
  let release = verifier.hold();
  let hash = [0x42u8; 32];
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &hash)),
    ReturnOutcome::Completed
  );
  // While the hash is checked: still pending, verifying, busy for others,
  // no reopen, no cancel, and a second link changes nothing.
  wait_until("the check", || !verifier.checks.lock().unwrap().is_empty());
  let status = s.fwd.status();
  assert_eq!(status["pending"], true);
  assert_eq!(status["verifying"], true);
  assert_eq!(
    s.fwd.request(&top_up("0x1")),
    BridgeResponse::fail(BridgeCode::Busy, "request-in-flight")
  );
  s.fwd.test_age_last_open(REOPEN_INTERVAL);
  assert!(!s.fwd.reopen());
  assert_eq!(s.fwd.cancel(), 0);
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &[0x43; 32])),
    ReturnOutcome::Dropped(DropReason::Duplicate)
  );
  release.send(()).unwrap();
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::Ok(format!("0x{}", "42".repeat(32)))
  );
  assert_eq!(s.fwd.status(), json!({"pending": false}));
  // The check got the request's transaction and the start block.
  let (check, checked_hash) = verifier.checks.lock().unwrap()[0].clone();
  assert_eq!(checked_hash, hash);
  assert_eq!(check.chain_id, 1);
  assert_eq!(check.from, wallet_address());
  assert_eq!(check.to, crypto::parse_address(SUBSCRIPTIONS).unwrap());
  assert!(check.data.is_empty());
  assert_eq!(
    check.value,
    abi::U256::from_quantity("0xe7f3e1c8fd4a000", true).unwrap()
  );
  assert_eq!(check.start_block, Some(1000));
  assert!(s
    .host
    .statuses
    .lock()
    .unwrap()
    .iter()
    .any(|st| st["verifying"] == true));
  // Consumed once.
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &hash)),
    ReturnOutcome::Dropped(DropReason::Duplicate)
  );
  assert!(s.host.late.lock().unwrap().is_empty());
  // Signatures keep their own lifetime under the same forwarder.
  let handle = start(&s, flow_input("lifetime"));
  let envelope = browser_reads(&wait_opened(&s, 2));
  let lifetime = envelope["expiresAt"].as_u64().unwrap() - envelope["issuedAt"].as_u64().unwrap();
  assert_eq!(lifetime, contract::REQUEST_TTL_MS);
  s.fwd.cancel();
  handle.join().unwrap();
}

#[test]
fn unverified_and_mismatched_hashes_are_never_success() {
  for (verdict, expected) in [
    (
      Verdict::NotVisible,
      (BridgeCode::Unverified, "transaction-not-visible"),
    ),
    (
      Verdict::RpcUnavailable,
      (BridgeCode::Unverified, "rpc-unavailable"),
    ),
    (
      Verdict::Mismatch,
      (BridgeCode::Failed, "transaction-mismatch"),
    ),
  ] {
    let (s, _) = tx_setup(verdict, Duration::from_secs(60));
    let handle = start(&s, top_up("0x1"));
    let id = browser_reads(&wait_opened(&s, 1))["id"]
      .as_str()
      .unwrap()
      .to_owned();
    s.fwd.receive_return(&answer_hash(&id, &[7; 32]));
    assert_eq!(
      handle.join().unwrap(),
      BridgeResponse::Unconfirmed {
        code: expected.0,
        reason: expected.1,
        transaction_hash: format!("0x{}", "07".repeat(32)),
      },
      "{verdict:?}"
    );
    let logs = s.host.logs.lock().unwrap().join("\n");
    assert!(
      logs.contains(&format!("request ended: {}", expected.0.as_str())),
      "{logs}"
    );
  }
}

#[test]
fn a_transaction_answer_must_be_a_hash_and_a_signature_answer_a_signature() {
  let (s, verifier) = tx_setup(Verdict::Verified, Duration::from_secs(60));
  let handle = start(&s, top_up("0x1"));
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  assert_eq!(
    s.fwd.receive_return(&answer_ok(&id, &signature_hex())),
    ReturnOutcome::Dropped(DropReason::Malformed)
  );
  assert_eq!(
    s.fwd
      .receive_return(&json!({"v": 1, "id": id, "ok": false, "code": "rejected"})),
    ReturnOutcome::Completed
  );
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::fail(BridgeCode::Rejected, "answered-in-browser")
  );
  assert!(verifier.checks.lock().unwrap().is_empty());
  // A hash for a signature request is malformed.
  let input = flow_input("not a hash");
  let handle = start(&s, input.clone());
  let id = browser_reads(&wait_opened(&s, 2))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &[1; 32])),
    ReturnOutcome::Dropped(DropReason::Malformed)
  );
  let signature = wallet_sign(&digest_of(&input));
  s.fwd.receive_return(&answer_ok(&id, &signature));
  assert_eq!(handle.join().unwrap(), BridgeResponse::Ok(signature));
}

#[cfg(feature = "auto-install")]
#[test]
fn a_late_transaction_blocks_restart_until_both_saves_finish() {
  let (s, verifier) = tx_setup(Verdict::Verified, Duration::from_secs(60));
  let handle = start(&s, top_up("0x1"));
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  s.fwd.cancel();
  handle.join().unwrap();
  let release = verifier.hold();
  let (guard, can_restart) = crate::bridge::updater::test_wallet_reservation();
  assert_eq!(
    s.fwd
      .receive_return_guarded(&answer_hash(&id, &[9; 32]), Some(guard)),
    ReturnOutcome::LateTransaction
  );
  wait_until("the late verification", || {
    !verifier.checks.lock().unwrap().is_empty()
  });
  assert_eq!(s.fwd.status()["pending"], false);
  assert!(!can_restart());
  let hash = format!("0x{}", "09".repeat(32));
  assert_eq!(s.host.saved.lock().unwrap()[0].1["transactionHash"], hash);
  release.send(()).unwrap();
  wait_until("the restart reservation to clear", can_restart);
  let saved = s.host.saved.lock().unwrap();
  assert_eq!(saved.len(), 2);
  assert_eq!(saved[1].1["value"], hash);
}

#[test]
fn a_late_transaction_hash_is_checked_and_reported_as_an_event() {
  let (s, verifier) = tx_setup(Verdict::Verified, Duration::from_millis(300));
  let handle = start(&s, top_up("0x1"));
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::fail(BridgeCode::Expired, "timed-out")
  );
  assert_eq!(s.fwd.test_late_count(), 1);
  // A late failure code changes nothing.
  assert_eq!(
    s.fwd
      .receive_return(&json!({"v": 1, "id": id, "ok": false, "code": "rejected"})),
    ReturnOutcome::Dropped(DropReason::Late)
  );
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &[9; 32])),
    ReturnOutcome::LateTransaction
  );
  wait_until("the late event", || !s.host.late.lock().unwrap().is_empty());
  assert_eq!(
    s.host.late.lock().unwrap()[0],
    json!({"ok": true, "value": format!("0x{}", "09".repeat(32)), "chainId": 1})
  );
  let (check, _) = verifier.checks.lock().unwrap()[0].clone();
  assert_eq!(check.start_block, Some(1000));
  // Once.
  assert_eq!(s.fwd.test_late_count(), 0);
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &[9; 32])),
    ReturnOutcome::Dropped(DropReason::Duplicate)
  );
  // After the late window, a hash is only late.
  let handle = start(&s, top_up("0x1"));
  let id = browser_reads(&wait_opened(&s, 2))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  handle.join().unwrap();
  let later = Instant::now() + LATE_WINDOW + Duration::from_secs(1);
  assert_eq!(
    s.fwd.test_consume_at(&answer_hash(&id, &[9; 32]), later),
    ReturnOutcome::Dropped(DropReason::Late)
  );
  // A cancelled transaction request is remembered too; a signature is not.
  let handle = start(&s, top_up("0x1"));
  let id = browser_reads(&wait_opened(&s, 3))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  s.fwd.cancel();
  handle.join().unwrap();
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &[3; 32])),
    ReturnOutcome::LateTransaction
  );
  let handle = start(&s, flow_input("late signature"));
  let id = browser_reads(&wait_opened(&s, 4))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  s.fwd.cancel();
  handle.join().unwrap();
  assert_eq!(s.fwd.test_late_count(), 0);
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &[3; 32])),
    ReturnOutcome::Dropped(DropReason::Late)
  );
  wait_until("both late events", || {
    s.host.late.lock().unwrap().len() == 2
  });
}

#[test]
fn a_reloaded_page_gets_the_checked_hash_after_waiting_ends() {
  let (s, verifier) = tx_setup(Verdict::Mismatch, Duration::from_secs(60));
  let handle = start(&s, top_up("0x1"));
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  let release = verifier.hold();
  s.fwd.receive_return(&answer_hash(&id, &[5; 32]));
  wait_until("the check", || !verifier.checks.lock().unwrap().is_empty());
  s.fwd.page_changed();
  release.send(()).unwrap();
  handle.join().unwrap();
  let events = s.host.late.lock().unwrap();
  assert_eq!(events.len(), 1);
  assert_eq!(
    events[0]["transactionHash"],
    format!("0x{}", "05".repeat(32))
  );
  assert_eq!(s.host.saved.lock().unwrap()[1].1, events[0]);
  assert_eq!(
    s.host.statuses.lock().unwrap().last().unwrap()["pending"],
    false
  );
}

#[test]
fn a_new_page_after_sign_out_cannot_receive_the_old_profiles_result() {
  let (s, verifier) = tx_setup(Verdict::Mismatch, Duration::from_secs(60));
  let handle = start(&s, top_up("0x1"));
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  let release = verifier.hold();
  s.fwd.receive_return(&answer_hash(&id, &[5; 32]));
  wait_until("the check", || !verifier.checks.lock().unwrap().is_empty());
  // Sign-out and a new page do not end a request whose hash is checked.
  s.host.set_session(None);
  s.fwd.session_changed();
  assert_eq!(s.fwd.page_changed(), 0);
  assert_eq!(s.fwd.status()["verifying"], true);
  release.send(()).unwrap();
  let expected = BridgeResponse::Unconfirmed {
    code: BridgeCode::Failed,
    reason: "transaction-mismatch",
    transaction_hash: format!("0x{}", "05".repeat(32)),
  };
  assert_eq!(handle.join().unwrap(), expected);
  assert!(s.host.late.lock().unwrap().is_empty());
  let mut event = expected.to_value();
  event["chainId"] = json!(1);
  let saved = s.host.saved.lock().unwrap();
  assert_eq!(saved[0].1["transactionHash"], event["transactionHash"]);
  assert_eq!(saved[0].1["code"], "unverified");
  assert_eq!(saved[1], (wallet_address(), event));
}

#[test]
fn transaction_flows_leak_no_secret() {
  let (s, _) = tx_setup(Verdict::Verified, Duration::from_millis(300));
  let handle = start(&s, top_up("0x1"));
  let url = wait_opened(&s, 1);
  let id = browser_reads(&url)["id"].as_str().unwrap().to_owned();
  let mut responses = vec![handle.join().unwrap()];
  s.fwd.receive_return(&answer_hash(&id, &[9; 32]));
  wait_until("the late event", || !s.host.late.lock().unwrap().is_empty());
  let handle = start(&s, top_up("0x1"));
  let url2 = wait_opened(&s, 2);
  let id2 = browser_reads(&url2)["id"].as_str().unwrap().to_owned();
  s.fwd.receive_return(&answer_hash(&id2, &[8; 32]));
  responses.push(handle.join().unwrap());
  let mut texts: Vec<String> = s.host.logs.lock().unwrap().clone();
  texts.extend(s.host.statuses.lock().unwrap().iter().map(Value::to_string));
  texts.extend(s.host.late.lock().unwrap().iter().map(Value::to_string));
  texts.extend(responses.iter().map(|r| r.to_value().to_string()));
  texts.push(format!("{:?}", s.fwd));
  for text in &texts {
    for secret in [&id, &id2, &url, &url2] {
      assert!(!text.contains(secret.as_str()), "secret in {text:?}");
      if secret.len() == 43 {
        for start in 0..=31 {
          assert!(
            !text.contains(&secret[start..start + 12]),
            "id piece in {text:?}"
          );
        }
      }
    }
  }
}

/// The parser never panics on mutated transaction requests or calldata.
#[test]
fn transaction_parsing_survives_random_and_mutated_input() {
  let mut rng = XorShift(0x7a_6529_0000_0002);
  let vectors = tx_vectors();
  let seeds: Vec<Value> = vectors["vectors"]
    .as_array()
    .unwrap()
    .iter()
    .map(|v| v["request"].clone())
    .filter(|r| {
      r["params"][0]["data"]
        .as_str()
        .is_some_and(|d| d.len() < 4000)
    })
    .collect();
  for round in 0..3000 {
    let mut input = seeds[(rng.next() as usize) % seeds.len()].clone();
    let data = input["params"][0]["data"]
      .as_str()
      .unwrap_or("0x")
      .to_owned();
    let mut bytes = crypto::parse_hex_bytes(&data).unwrap_or_default();
    for _ in 0..(1 + rng.next() % 4) {
      match rng.next() % 4 {
        0 if !bytes.is_empty() => {
          let i = (rng.next() as usize) % bytes.len();
          bytes[i] = rng.next() as u8;
        }
        1 if !bytes.is_empty() => bytes.truncate((rng.next() as usize) % bytes.len()),
        2 => bytes.extend((0..32).map(|_| (rng.next() % 3) as u8)),
        _ => {
          // A small number where an offset or length could be.
          if bytes.len() >= 36 {
            let at = 4 + 32 * ((rng.next() as usize) % ((bytes.len() - 4) / 32)) + 31;
            bytes[at] = (rng.next() % 0x100) as u8;
          }
        }
      }
    }
    input["params"][0]["data"] = json!(format!("0x{}", crypto::hex(&bytes)));
    if round % 7 == 0 {
      input["params"][0]["value"] = json!(format!("0x{:x}", rng.next()));
    }
    if let Ok(request) = parse_request(&input, &contract::ALLOWED_CHAIN_IDS, ORIGIN) {
      // Anything accepted decodes and re-encodes to the same bytes.
      assert!(transactions::check(request.transaction.as_ref().unwrap()).is_ok());
    }
  }
}

/// A late hash that fails its check does not use up the request: a later,
/// real hash for the same id is still checked. While one is checked,
/// another link for the id is a duplicate.
#[test]
fn a_failed_late_hash_does_not_hide_a_real_one() {
  let (s, verifier) = tx_setup(Verdict::Mismatch, Duration::from_millis(300));
  let handle = start(&s, top_up("0x1"));
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  handle.join().unwrap();
  let release = verifier.hold();
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &[1; 32])),
    ReturnOutcome::LateTransaction
  );
  wait_until("the first check", || {
    !verifier.checks.lock().unwrap().is_empty()
  });
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &[2; 32])),
    ReturnOutcome::Dropped(DropReason::Duplicate)
  );
  release.send(()).unwrap();
  wait_until("the first event", || s.host.late.lock().unwrap().len() == 1);
  assert_eq!(
    s.host.late.lock().unwrap()[0]["reason"],
    "transaction-mismatch"
  );
  assert_eq!(s.fwd.test_late_count(), 1);
  *verifier.verdict.lock().unwrap() = Verdict::Verified;
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &[3; 32])),
    ReturnOutcome::LateTransaction
  );
  wait_until("the second event", || {
    s.host.late.lock().unwrap().len() == 2
  });
  assert_eq!(s.host.late.lock().unwrap()[1]["ok"], true);
  assert_eq!(s.fwd.test_late_count(), 0);
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &[3; 32])),
    ReturnOutcome::Dropped(DropReason::Duplicate)
  );
}

/// A transaction the browser page answered with a failure (a decline, a
/// wallet error) may still be sent by a wallet prompt it opened: a hash that
/// arrives afterwards is checked and reported as a late transaction, not
/// dropped as a duplicate.
#[test]
fn a_hash_after_a_failure_answer_is_reported_late() {
  let (s, _verifier) = tx_setup(Verdict::Verified, Duration::from_secs(30));
  let handle = start(&s, top_up("0x1"));
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  assert_eq!(
    s.fwd
      .receive_return(&json!({"v": 1, "id": id, "ok": false, "code": "failed"})),
    ReturnOutcome::Completed
  );
  let response = handle.join().unwrap().to_value();
  assert_eq!(response["code"], "failed");
  assert_eq!(s.fwd.test_late_count(), 1);
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &[4; 32])),
    ReturnOutcome::LateTransaction
  );
  wait_until("the late event", || s.host.late.lock().unwrap().len() == 1);
  assert_eq!(s.host.late.lock().unwrap()[0]["ok"], true);
  // A second failure link for the same id changes nothing.
  assert!(matches!(
    s.fwd
      .receive_return(&json!({"v": 1, "id": id, "ok": false, "code": "rejected"})),
    ReturnOutcome::Dropped(_)
  ));
}

/// The website's own vectors (116 at the generating commit): the host gives
/// every one the same verdict. Accepted: same rule id and risk. Refused: the
/// website's `problem` word is the host's `refused` reason.
#[test]
fn website_transaction_vectors_get_the_same_verdict() {
  let v = website_tx_vectors();
  let from = v["from"].as_str().unwrap();
  assert_eq!(
    from,
    crypto::checksum_address(&shell_signer().address()).to_lowercase()
  );
  let vectors = v["vectors"].as_array().unwrap();
  assert_eq!(vectors.len(), 324);
  let mut names = std::collections::BTreeSet::new();
  let mut rules_hit = std::collections::BTreeSet::new();
  for vector in vectors {
    let name = vector["name"].as_str().unwrap();
    assert!(names.insert(name), "duplicate vector name {name}");
    let tx = &vector["transaction"];
    let request = json!({
      "method": "eth_sendTransaction",
      "params": [tx],
      "address": tx["from"],
      "chainId": vector["chainId"],
    });
    let expect = &vector["expect"];
    let got = parse_request(&request, &contract::ALLOWED_CHAIN_IDS, ORIGIN);
    if expect["ok"] == true {
      let request = got.unwrap_or_else(|p| panic!("{name}: refused {p:?}, expected {expect}"));
      let allowed = request.allowed.expect("allowed");
      assert_eq!(
        allowed.rule_id,
        expect["ruleId"].as_str().unwrap(),
        "{name}"
      );
      assert_eq!(
        allowed.risk.as_str(),
        expect["risk"].as_str().unwrap(),
        "{name}"
      );
      rules_hit.insert(allowed.rule_id);
    } else {
      let problem = got
        .err()
        .unwrap_or_else(|| panic!("{name}: accepted, expected {expect}"));
      let word = expect["problem"].as_str().unwrap();
      let mapped = match word {
        "unknown-transaction" => Problem::UnknownTransaction,
        "transaction-rule" => Problem::TransactionRule,
        other => panic!("{name}: unknown website problem {other}"),
      };
      assert_eq!(problem, mapped, "{name}");
      assert_eq!(problem.code(), BridgeCode::Refused, "{name}");
      assert_eq!(problem.reason(), word, "{name}");
    }
  }
  let table = transactions::table();
  for rule in table["rules"].as_array().unwrap() {
    assert!(
      rules_hit.contains(rule["id"].as_str().unwrap()),
      "no website vector accepts {}",
      rule["id"]
    );
  }
}

/// A signature request never gets a `transactionHash`: only transaction
/// checks build `Unconfirmed`, and a hash answer for a signature request is
/// malformed (tested above). Here: every answer a signature request can end
/// with has no such key.
#[test]
fn signature_answers_never_carry_a_transaction_hash() {
  let s = setup_with_ttl(Duration::from_millis(300));
  let mut answers = Vec::new();
  let input = flow_input("no hash");
  let handle = start(&s, input.clone());
  let id = browser_reads(&wait_opened(&s, 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  assert_eq!(
    s.fwd.receive_return(&answer_hash(&id, &[1; 32])),
    ReturnOutcome::Dropped(DropReason::Malformed)
  );
  s.fwd
    .receive_return(&answer_ok(&id, &wallet_sign(&digest_of(&input))));
  answers.push(handle.join().unwrap());
  for code in [
    "rejected",
    "failed",
    "wrong-account",
    "wrong-chain",
    "refused",
  ] {
    let handle = start(&s, input.clone());
    let id = browser_reads(&wait_opened(&s, answers.len() + 1))["id"]
      .as_str()
      .unwrap()
      .to_owned();
    s.fwd
      .receive_return(&json!({"v": 1, "id": id, "ok": false, "code": code}));
    answers.push(handle.join().unwrap());
  }
  let handle = start(&s, input.clone());
  let id = browser_reads(&wait_opened(&s, answers.len() + 1))["id"]
    .as_str()
    .unwrap()
    .to_owned();
  s.fwd
    .receive_return(&answer_ok(&id, &sign_with(SHELL_KEY, &digest_of(&input))));
  answers.push(handle.join().unwrap());
  let handle = start(&s, input.clone());
  wait_opened(&s, answers.len() + 1);
  answers.push(handle.join().unwrap()); // expired
  assert!(s.host.late.lock().unwrap().is_empty());
  for answer in &answers {
    assert!(
      !matches!(answer, BridgeResponse::Unconfirmed { .. }),
      "{answer:?}"
    );
    assert!(
      answer.to_value().get("transactionHash").is_none(),
      "{answer:?}"
    );
  }
}

// ---------------------------------------------------------------------------
// Safe transactions (Wallet Complete step 3)

/// The website's SafeTx table dump: `{sha256, canonical}`.
fn safe_tx_dump() -> Value {
  serde_json::from_str(include_str!("testdata/website-safetx.json")).unwrap()
}

/// The website's shared SafeTx vectors: `{signer, vectors}`.
fn website_safe_tx_vectors() -> Value {
  serde_json::from_str(include_str!("testdata/website-safetx-vectors.json")).unwrap()
}

/// The host's SafeTx table is the website's, and `safeTx` is its hash.
#[test]
fn the_safe_tx_table_matches_the_website_dump() {
  let dump = safe_tx_dump();
  assert_eq!(safe_tx::governance_problem(), None);
  assert_eq!(
    transactions::canonical_json(&safe_tx::table()),
    transactions::canonical_json(&dump["canonical"])
  );
  assert_eq!(safe_tx::safe_tx_hash(), dump["sha256"].as_str().unwrap());
  assert_eq!(
    safe_tx::safe_tx_hash(),
    crypto::hex(&crypto::sha256(
      transactions::canonical_json(&dump["canonical"]).as_bytes()
    ))
  );
}

/// Pins: checksummed Safe (the exact domain text), lower-case addresses,
/// governance selectors from the v1.0.0-rc.1 interface.
#[test]
fn safe_tx_pins_and_selectors() {
  for pin in &safe_tx::PINS {
    let safe = crypto::parse_address(pin.safe).unwrap();
    assert_eq!(crypto::checksum_address(&safe), pin.safe);
    assert_eq!(
      pin.multi_send_call_only,
      "0x9641d764fc13c8b624c04430c7356c1c7c8102e2"
    );
    for registry in pin.registries {
      assert_eq!(*registry, registry.to_ascii_lowercase());
    }
  }
  let table = safe_tx::table();
  let mut seen = std::collections::BTreeMap::new();
  for rule in table["rules"].as_array().unwrap() {
    let signature = rule["signature"].as_str().unwrap();
    let digest = crypto::keccak256(signature.as_bytes());
    assert_eq!(
      rule["selector"].as_str().unwrap(),
      format!("0x{}", crypto::hex(&digest[..4])),
      "{signature}"
    );
    seen.insert(
      rule["id"].as_str().unwrap().to_owned(),
      rule["selector"].as_str().unwrap().to_owned(),
    );
  }
  for (id, selector) in [
    ("governance.registerCanonicalization", "0xe2fb0b20"),
    ("governance.registerRecordType", "0x4725e130"),
    ("governance.registerSchema", "0xdad47848"),
    ("governance.setPublisher", "0x618bb079"),
    ("governance.deleteVersion", "0x9c43494f"),
    ("governance.deleteVersions", "0x0e9e6c6e"),
    ("governance.deleteSubject", "0xcb1efbf1"),
    ("governance.freeze", "0x62a5af3b"),
    ("governance.declareSuccessor", "0x731fa208"),
    ("governance.transferOwnership", "0xf2fde38b"),
    ("governance.acceptOwnership", "0x79ba5097"),
  ] {
    assert_eq!(seen.get(id).map(String::as_str), Some(selector), "{id}");
  }
  assert_eq!(seen.len(), 11);
  // The SafeTx struct typehash Safe v1.4.1 uses.
  assert_eq!(
    crypto::hex(&crypto::keccak256(
      b"SafeTx(address to,uint256 value,bytes data,uint8 operation,uint256 safeTxGas,uint256 baseGas,uint256 gasPrice,address gasToken,address refundReceiver,uint256 nonce)"
    )),
    "bb8310d486368db6bd6f849402fdd73ad53d316b5a4b2644ad6efe0f941286d8"
  );
}

/// Every website SafeTx vector gets the same verdict through the host's
/// request parsing (and, when accepted, the same calls in order).
#[test]
fn website_safe_tx_vectors_get_the_same_verdict() {
  let v = website_safe_tx_vectors();
  let signer = v["signer"].as_str().unwrap();
  let vectors = v["vectors"].as_array().unwrap();
  assert!(vectors.len() >= 60);
  let mut names = std::collections::BTreeSet::new();
  for vector in vectors {
    let name = vector["name"].as_str().unwrap();
    assert!(names.insert(name), "duplicate vector name {name}");
    let payload = vector["payload"].as_str().unwrap();
    let request = json!({
      "method": "eth_signTypedData_v4",
      "params": [signer, payload],
      "address": signer,
      "chainId": vector["chainId"],
    });
    let expect = &vector["expect"];
    let got = parse_request(&request, &contract::ALLOWED_CHAIN_IDS, ORIGIN);
    if expect["ok"] == true {
      got.unwrap_or_else(|p| panic!("{name}: refused {p:?}, expected {expect}"));
      let parsed: Value = serde_json::from_str(payload).unwrap();
      let domain = parsed["domain"].as_object().unwrap();
      let pin = safe_tx::pin_for(
        domain["chainId"].as_u64().unwrap(),
        domain["verifyingContract"].as_str().unwrap(),
      )
      .unwrap();
      let calls = safe_tx::check(pin, parsed["message"].as_object().unwrap()).unwrap();
      let expected: Vec<&str> = expect["calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
      assert_eq!(calls, expected, "{name}");
    } else {
      let problem = got
        .err()
        .unwrap_or_else(|| panic!("{name}: accepted, expected {expect}"));
      let word = expect["problem"].as_str().unwrap();
      let mapped = match word {
        "unknown-typed-data" => Problem::UnknownTypedData,
        "safe-tx-rule" => Problem::SafeTxRule,
        other => panic!("{name}: unknown website problem {other}"),
      };
      assert_eq!(problem, mapped, "{name}");
      assert_eq!(problem.code(), BridgeCode::Refused, "{name}");
      assert_eq!(problem.reason(), word, "{name}");
    }
  }
}

/// MultiSend's packed transactions: header and data read exactly, nothing
/// left over, and the calldata must be the strict ABI encoding.
#[test]
fn multi_send_decoding_is_strict() {
  let multi_send = abi::Function::parse("multiSend(bytes)").unwrap();
  let packed_call = |op: u8, to: [u8; 20], data: &[u8]| {
    let mut out = vec![op];
    out.extend(to);
    out.extend([0u8; 32]);
    out.extend(abi::U256::from_u64(data.len() as u64).0);
    out.extend(data);
    out
  };
  let registry = crypto::parse_address(safe_tx::PINS[0].registries[0]).unwrap();
  let mut packed = packed_call(0, registry, &[1, 2, 3]);
  packed.extend(packed_call(1, [9; 20], &[]));
  let data = multi_send.encode(&[abi::Value::Bytes(packed.clone())]);
  let calls = safe_tx::decode_multi_send(&data).unwrap();
  assert_eq!(calls.len(), 2);
  assert_eq!(calls[0].to, registry);
  assert_eq!(calls[0].data, vec![1, 2, 3]);
  assert_eq!(calls[1].operation, 1);
  // Trailing byte in the packed data, a cut header, a length past the end.
  for bad in [
    [packed.clone(), vec![0]].concat(),
    packed[..packed.len() - 10].to_vec(),
    packed_call(0, registry, &[0; 4])[..85 + 2].to_vec(),
  ] {
    let data = multi_send.encode(&[abi::Value::Bytes(bad)]);
    assert!(safe_tx::decode_multi_send(&data).is_none());
  }
  // `data` longer than the typed-data cap allows is refused unread.
  let pin = &safe_tx::PINS[0];
  let mut message = Map::new();
  for (name, _) in safe_tx::FIELDS {
    message.insert(name.to_owned(), json!("0"));
  }
  message.insert("to".into(), json!(pin.multi_send_call_only));
  message.insert("operation".into(), json!(1));
  message.insert("gasToken".into(), json!(format!("0x{}", "0".repeat(40))));
  message.insert(
    "refundReceiver".into(),
    json!(format!("0x{}", "0".repeat(40))),
  );
  message.insert("nonce".into(), json!("1"));
  message.insert("data".into(), json!(format!("0x{}", "ab".repeat(8 * 1024))));
  assert!(safe_tx::check(pin, &message).is_err());
  // Non-canonical calldata (an extra word) is refused before parsing.
  let mut extra = data.clone();
  extra.extend([0u8; 32]);
  assert!(safe_tx::decode_multi_send(&extra).is_none());
}

/// Old and new combinations fail closed: the transaction rules no longer
/// hash to the step 2 table's hash (a step 2 website sends no transaction
/// to this host and this website sends none to a step 2 host), and only a
/// host with the same SafeTx table is asked to sign Safe transactions.
#[test]
fn rules_and_safe_tx_hashes_change_with_the_tables() {
  assert_ne!(
    transactions::rules_hash(),
    "edf631841158de7e2c793a2b3595c0916f88df58ba5cd68ce1cefade941e456a"
  );
  assert_eq!(safe_tx::safe_tx_hash().len(), 64);
  assert_ne!(safe_tx::safe_tx_hash(), transactions::rules_hash());
  let caps = Forwarder::capabilities();
  assert_eq!(caps["transactionRules"], transactions::rules_hash());
  assert_eq!(caps["safeTx"], safe_tx::safe_tx_hash());
}

// ---------------------------------------------------------------------------
// 6529 Network signatures (rc.5)

/// The website's 6529 Network table dump: `{sha256, canonical}`.
fn network_dump() -> Value {
  serde_json::from_str(include_str!("testdata/website-network.json")).unwrap()
}

/// The website's shared 6529 Network vectors: `{wallet, networkId, now, vectors}`.
fn website_network_vectors() -> Value {
  let mut shared: Value =
    serde_json::from_str(include_str!("testdata/website-network-vectors.json")).unwrap();
  // Keep the website fixture byte-identical until its separate chat enrolment ships.
  let enrolment: Vec<Value> =
    serde_json::from_str(include_str!("testdata/pq-enrolment-vectors.json")).unwrap();
  shared["vectors"].as_array_mut().unwrap().extend(enrolment);
  shared
}

/// The host's 6529 Network table is the website's (built for the production
/// network), and `networkSignatures` is its hash.
#[test]
fn the_network_table_matches_the_website_dump() {
  let dump = network_dump();
  assert_eq!(
    transactions::canonical_json(&network::table()),
    transactions::canonical_json(&dump["canonical"])
  );
  assert_eq!(network::network_hash(), dump["sha256"].as_str().unwrap());
  assert_eq!(
    network::network_hash(),
    crypto::hex(&crypto::sha256(
      transactions::canonical_json(&dump["canonical"]).as_bytes()
    ))
  );
  assert_eq!(website_network_vectors()["networkId"], network::NETWORK_ID);
  assert_eq!(
    Forwarder::capabilities()["networkSignatures"],
    network::network_hash()
  );
}

/// Every website 6529 Network vector gets the same verdict through the
/// host's request parsing (the host's own verdict where the vector names
/// one: the host checks the clock for enrolment, skips the network header's
/// clock and refuses typed data it cannot hash first),
/// and accepted typed data hashes to viem's digest.
#[test]
fn website_network_vectors_get_the_same_verdict() {
  let v = website_network_vectors();
  let now = v["now"].as_u64().unwrap() / 1000;
  let wallet = v["wallet"].as_str().unwrap();
  let vectors = v["vectors"].as_array().unwrap();
  assert!(vectors.len() >= 40);
  let mut names = std::collections::BTreeSet::new();
  let mut accepted = std::collections::BTreeSet::new();
  for vector in vectors {
    let name = vector["name"].as_str().unwrap();
    assert!(names.insert(name), "duplicate vector name {name}");
    let request = json!({
      "method": vector["method"],
      "params": vector["params"],
      "address": wallet,
      "chainId": 1,
    });
    let expect = if vector["host"].is_object() {
      &vector["host"]
    } else {
      &vector["expect"]
    };
    let got = contract::parse_request_at(&request, &contract::ALLOWED_CHAIN_IDS, ORIGIN, now);
    if expect["ok"] == true {
      let valid = got.unwrap_or_else(|p| panic!("{name}: refused {p:?}, expected {expect}"));
      if let Some(digest) = vector["digest"].as_str() {
        assert_eq!(
          format!("0x{}", crypto::hex(&valid.digest)),
          digest,
          "{name}"
        );
        let payload: Value = serde_json::from_str(vector["params"][1].as_str().unwrap()).unwrap();
        accepted.insert(payload["primaryType"].as_str().unwrap().to_owned());
      }
    } else {
      let problem = got
        .err()
        .unwrap_or_else(|| panic!("{name}: accepted, expected {expect}"));
      let word = expect["problem"].as_str().unwrap();
      assert_eq!(problem.reason(), word, "{name}");
      let code = if word == "unhashable-typed-data" {
        BridgeCode::Invalid
      } else {
        BridgeCode::Refused
      };
      assert_eq!(problem.code(), code, "{name}");
    }
  }
  for operation in network::OPERATIONS
    .iter()
    .copied()
    .chain([network::PROFILE_DOCUMENT])
  {
    assert!(
      accepted.contains(operation),
      "no accepted vector for {operation}"
    );
  }
}

/// The website's shared `pq-enrolment` request and its clock in seconds.
fn pq_enrolment_request(change: impl FnOnce(&mut Value)) -> (Value, u64) {
  let v = website_network_vectors();
  let vector = v["vectors"]
    .as_array()
    .unwrap()
    .iter()
    .find(|vector| vector["name"] == "pq-enrolment")
    .unwrap()
    .clone();
  let mut payload: Value = serde_json::from_str(vector["params"][1].as_str().unwrap()).unwrap();
  change(&mut payload);
  let request = json!({
    "method": vector["method"],
    "params": [vector["params"][0], payload.to_string()],
    "address": v["wallet"],
    "chainId": 1,
  });
  (request, v["now"].as_u64().unwrap() / 1000)
}

fn pq_enrolment_verdict(change: impl FnOnce(&mut Value)) -> Result<(), &'static str> {
  let (request, now) = pq_enrolment_request(change);
  contract::parse_request_at(&request, &contract::ALLOWED_CHAIN_IDS, ORIGIN, now)
    .map(|_| ())
    .map_err(|problem| problem.reason())
}

#[test]
fn pq_enrolment_uses_the_api_issue_window() {
  let (request, now) = pq_enrolment_request(|_| {});
  let at = |clock| contract::parse_request_at(&request, &CHAINS, ORIGIN, clock).err();
  assert_eq!(at(0), Some(Problem::UnknownTypedData));
  assert_eq!(at(now - 601), Some(Problem::UnknownTypedData));
  assert_eq!(at(now - 600), None);
  assert_eq!(at(now + 86_400), None);
  assert_eq!(at(now + 86_401), Some(Problem::UnknownTypedData));

  let issue = |v: Value| pq_enrolment_verdict(|p| p["message"]["issuedAt"] = v);
  assert_eq!(issue(json!(now)), Ok(()));
  for refused in [
    json!(0),
    json!(format!("0{now}")),
    json!(format!("0x{now:x}")),
    json!(u64::MAX.to_string()),
  ] {
    assert_eq!(issue(refused), Err("unknown-typed-data"));
  }
  assert_eq!(
    pq_enrolment_verdict(|p| {
      p["message"].as_object_mut().unwrap().remove("issuedAt");
    }),
    Err("unhashable-typed-data")
  );
}

/// Send the website's payload through the real forwarder. The host and the
/// wallet use the other tests' local fixtures. No browser or network runs.
#[test]
fn pq_enrolment_forwarding_binds_the_set_and_session() {
  let now = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .unwrap()
    .as_secs();
  let request = |change: fn(&mut Value)| {
    pq_enrolment_request(|payload| {
      let message = &mut payload["message"];
      message["issuedAt"] = json!(now.to_string());
      change(message);
    })
    .0
  };
  let original = request(|_| {});
  let changed = request(|m| m["deviceSet"] = json!(format!("0x{}", "44".repeat(32))));
  let s = setup();
  let handle = start(&s, original.clone());
  let envelope = browser_reads(&wait_opened(&s, 1));
  assert_eq!(envelope["request"], original);
  let id = envelope["id"].as_str().unwrap();
  assert_eq!(
    s.fwd.request(&changed),
    BridgeResponse::fail(BridgeCode::Busy, "request-in-flight")
  );
  let answer = answer_ok(id, &wallet_sign(&digest_of(&original)));
  assert_eq!(s.fwd.receive_return(&answer), ReturnOutcome::Completed);
  assert!(matches!(handle.join().unwrap(), BridgeResponse::Ok(_)));
  assert_eq!(
    s.fwd.receive_return(&answer),
    ReturnOutcome::Dropped(DropReason::Duplicate)
  );

  // The first signature cannot approve a different set, even for this wallet.
  let handle = start(&s, changed.clone());
  let second = browser_reads(&wait_opened(&s, 2));
  let id = second["id"].as_str().unwrap();
  s.fwd
    .receive_return(&answer_ok(id, &wallet_sign(&digest_of(&original))));
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::fail(BridgeCode::Failed, "unverified-signature")
  );

  let handle = start(&s, changed.clone());
  let third = browser_reads(&wait_opened(&s, 3));
  let id = third["id"].as_str().unwrap();
  s.host.set_session(None);
  s.fwd.session_changed();
  assert_eq!(
    handle.join().unwrap(),
    BridgeResponse::fail(BridgeCode::NotSignedIn, "signed-out")
  );
  assert_eq!(
    s.fwd
      .receive_return(&answer_ok(id, &wallet_sign(&digest_of(&changed)))),
    ReturnOutcome::Dropped(DropReason::Late)
  );
}

#[test]
fn pq_enrolment_outside_the_window_never_opens_a_wallet() {
  let s = setup_with_ttl(Duration::from_millis(250));
  for issued in ["1", "18446744073709551615"] {
    let (request, _) = pq_enrolment_request(|p| p["message"]["issuedAt"] = json!(issued));
    assert_eq!(
      s.fwd.request(&request),
      BridgeResponse::fail(BridgeCode::Refused, "unknown-typed-data")
    );
  }
  assert!(s.host.opened().is_empty());
}

fn current_pq_enrolment() -> Value {
  let now = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .unwrap()
    .as_secs();
  pq_enrolment_request(|p| p["message"]["issuedAt"] = json!(now.to_string())).0
}

#[test]
fn session_check_blocks_enrolment_after_sign_out_before_the_async_hook() {
  let s = setup();
  let request = current_pq_enrolment();
  let handle = start(&s, request.clone());
  let envelope = browser_reads(&wait_opened(&s, 1));
  let id = envelope["id"].as_str().unwrap();
  let answer = answer_ok(id, &wallet_sign(&digest_of(&request)));
  s.host.set_session(None);
  s.fwd.note_session_change();
  // The deep link arrives before the background credential read.
  s.fwd.receive_return(&answer);
  let response = handle.join().unwrap();
  assert!(matches!(
    response,
    BridgeResponse::Fail {
      code: BridgeCode::NotSignedIn,
      ..
    }
  ));
  assert_eq!(s.fwd.status()["pending"], false);
  assert_eq!(
    s.fwd.receive_return(&answer),
    ReturnOutcome::Dropped(DropReason::Duplicate)
  );
}

#[test]
fn session_check_blocks_reopen_until_the_same_wallet_is_confirmed() {
  let s = setup();
  let handle = start(&s, current_pq_enrolment());
  wait_opened(&s, 1);
  s.fwd.test_age_last_open(REOPEN_INTERVAL);
  s.fwd.note_session_change();
  let reopened = s.fwd.reopen();
  s.fwd.session_changed();
  let resumed = s.fwd.reopen();
  s.fwd.cancel();
  handle.join().unwrap();
  assert!(!reopened);
  assert!(resumed);
  assert_eq!(s.host.opened().len(), 2);
}

#[test]
fn session_check_rejects_a_switch_during_a_legacy_grant_return() {
  let inner = FakeHost::new();
  let host = Arc::new(RaceHost {
    inner: inner.clone(),
    fwd: Mutex::new(None),
    fired: AtomicBool::new(true),
  });
  let fwd = Arc::new(Forwarder::with_ttl(
    host.clone(),
    shell_signer(),
    Duration::from_secs(60),
  ));
  *host.fwd.lock().unwrap() = Some(Arc::downgrade(&fwd));
  let s = Setup { host: inner, fwd };
  let fixture = website_typed("e2eeGrant");
  let handle = start(&s, typed_input(fixture["payload"].as_str().unwrap()));
  let envelope = browser_reads(&wait_opened(&s, 1));
  let id = envelope["id"].as_str().unwrap();
  host.fired.store(false, Ordering::SeqCst);
  s.fwd
    .receive_return(&answer_ok(id, fixture["signature"].as_str().unwrap()));
  let response = handle.join().unwrap();
  assert!(matches!(
    response,
    BridgeResponse::Fail {
      code: BridgeCode::Cancelled,
      ..
    }
  ));
}

#[test]
fn session_check_binds_the_signature_to_the_requesting_page() {
  let s = setup();
  let request = current_pq_enrolment();
  let handle = start(&s, request.clone());
  let envelope = browser_reads(&wait_opened(&s, 1));
  let id = envelope["id"].as_str().unwrap();
  let fwd = s.fwd.clone();
  *s.host.after_session_read.lock().unwrap() = Some(Box::new(move || {
    fwd.page_changed();
  }));
  s.fwd
    .receive_return(&answer_ok(id, &wallet_sign(&digest_of(&request))));
  let response = handle.join().unwrap();
  assert!(matches!(
    response,
    BridgeResponse::Fail {
      code: BridgeCode::Cancelled,
      reason: Some("page-changed")
    }
  ));
}

#[test]
fn session_check_cannot_cancel_a_replacement_with_a_stale_read() {
  let s = setup();
  let first = start(&s, current_pq_enrolment());
  wait_opened(&s, 1);
  s.host.set_session(None);
  let replacement = Setup {
    host: s.host.clone(),
    fwd: s.fwd.clone(),
  };
  let (send, receive) = std::sync::mpsc::channel();
  // A slow store read sees no session. A second request starts under a
  // restored session before that read returns.
  *s.host.after_session_read.lock().unwrap() = Some(Box::new(move || {
    replacement.fwd.cancel();
    replacement.host.set_session(Some(wallet_address()));
    let second = start(&replacement, current_pq_enrolment());
    wait_opened(&replacement, 2);
    send.send(second).unwrap();
  }));
  s.fwd.session_changed();
  let second = receive.recv_timeout(Duration::from_secs(2)).unwrap();
  let pending = s.fwd.status()["pending"] == true;
  s.fwd.cancel();
  first.join().unwrap();
  second.join().unwrap();
  assert!(pending, "an older check cancelled the restored session");
}

/// Branches of `check_pq_enrolment` the shared vectors do not reach (D258(b)):
/// the host refuses exactly what the website's `describePqEnrolment` refuses.
#[test]
fn pq_enrolment_host_rules() {
  const ZERO: &str = "0x0000000000000000000000000000000000000000000000000000000000000000";
  const UPPER: &str = "0xABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789";
  assert_eq!(pq_enrolment_verdict(|_| {}), Ok(()));
  let set = |field: &'static str, value: Value| {
    move |payload: &mut Value| payload["message"][field] = value
  };
  // keyType: the number 8 or exactly the text "8", as `String(keyType) === "8"`.
  assert_eq!(pq_enrolment_verdict(set("keyType", json!("8"))), Ok(()));
  assert_eq!(pq_enrolment_verdict(set("keyType", json!(8))), Ok(()));
  for refused in [
    set("keyType", json!("08")),
    set("rootKeyHash", json!(ZERO)),
    set("controlKeyHash", json!(ZERO)),
    set("rootKeyHash", json!(UPPER)),
    set("controlKeyHash", json!(UPPER)),
    set("profile", json!("")),
    set("deviceSet", json!(UPPER)),
    set("nonce", json!(ZERO)),
    set("nonce", json!(UPPER)),
  ] {
    assert_eq!(pq_enrolment_verdict(refused), Err("unknown-typed-data"));
  }
  // A KeyGrant (signed by post-quantum keys, never a wallet) under the same domain.
  assert_eq!(
    pq_enrolment_verdict(|payload| {
      payload["primaryType"] = json!("KeyGrant");
      let fields = payload["types"]["PqEnrolment"].clone();
      payload["types"]
        .as_object_mut()
        .unwrap()
        .remove("PqEnrolment");
      payload["types"]["KeyGrant"] = fields;
    }),
    Err("unknown-typed-data")
  );
  // Another version of the domain under the pre-genesis salt.
  assert_eq!(
    pq_enrolment_verdict(|payload| payload["domain"]["version"] = json!("2")),
    Err("unknown-typed-data")
  );
}

/// The shared vectors' `settleLanes`: decision ids and their settle lanes,
/// `[1, 4, 5, 6, 7][keccak256(decision id bytes) mod 5]`. Each row also
/// names what hashing the `0x…` text instead gives; the rows tell the two
/// apart.
#[test]
fn website_settle_lane_vectors_match() {
  let v = website_network_vectors();
  let rows = v["settleLanes"].as_array().unwrap();
  assert_eq!(rows.len(), 8);
  let mut lanes = std::collections::BTreeSet::new();
  let mut catches_text = false;
  for row in rows {
    let id = row["decisionId"].as_str().unwrap();
    let decision: [u8; 32] = crypto::parse_hex_bytes(id).unwrap().try_into().unwrap();
    let lane = row["lane"].as_u64().unwrap();
    assert_eq!(network::settle_lane(&decision), lane, "{id}");
    let text = crypto::keccak256(id.as_bytes())
      .iter()
      .fold(0u64, |rest, byte| (rest * 256 + u64::from(*byte)) % 5);
    assert_eq!(
      network::SETTLE_LANES[text as usize],
      row["hexTextLane"].as_u64().unwrap(),
      "{id}"
    );
    catches_text |= row["hexTextLane"] != row["lane"];
    lanes.insert(lane);
  }
  assert!(catches_text);
  assert_eq!(
    lanes.into_iter().collect::<Vec<_>>(),
    network::SETTLE_LANES.to_vec()
  );
}

/// The shared settle vector on each of the 16 nonce lanes: only its
/// decision's own lane (4) is forwarded; every other one, lanes 2, 3 and 9
/// to 14 among them, is refused as `network-rule`.
#[test]
fn a_settle_is_forwarded_only_on_its_decisions_lane() {
  let v = website_network_vectors();
  let settle = v["vectors"]
    .as_array()
    .unwrap()
    .iter()
    .find(|vector| vector["name"] == "settlement-request")
    .unwrap();
  let mut payload: Value = serde_json::from_str(settle["params"][1].as_str().unwrap()).unwrap();
  let decision: [u8; 32] =
    crypto::parse_hex_bytes(payload["message"]["body"]["decisionId"].as_str().unwrap())
      .unwrap()
      .try_into()
      .unwrap();
  assert_eq!(network::settle_lane(&decision), 4);
  for lane in 0..=15u64 {
    payload["message"]["header"]["nonceLane"] = json!(lane);
    let request = json!({
      "method": "eth_signTypedData_v4",
      "params": [v["wallet"], payload.to_string()],
      "address": v["wallet"],
      "chainId": 1,
    });
    let got = parse_request(&request, &contract::ALLOWED_CHAIN_IDS, ORIGIN);
    if lane == 4 {
      assert!(got.is_ok(), "lane {lane}: {:?}", got.err());
    } else {
      let problem = got.err().unwrap_or_else(|| panic!("lane {lane} accepted"));
      assert_eq!(problem.reason(), "network-rule", "lane {lane}");
    }
  }
}

/// The fee drip is this exact text for the request's wallet only.
#[test]
fn the_fee_drip_message_is_allowed_for_its_wallet() {
  let own = format!(
    "{}0x{}",
    network::DRIP_PREFIX,
    crypto::hex(&wallet_address())
  );
  assert_eq!(
    verdict(&own, &wallet_address()),
    MessageVerdict::Allowed("network-drip")
  );
  let other = crypto::parse_address("0x1111111111111111111111111111111111111111").unwrap();
  assert_eq!(verdict(&own, &other), MessageVerdict::Unlisted);
  assert_eq!(
    verdict(&format!("{own}\n"), &wallet_address()),
    MessageVerdict::Unreadable
  );
  // It commits to no content, so a request with a context is refused.
  let address = wallet_address_text();
  let with_context = json!({
    "method": "personal_sign",
    "params": [hex_text(&own), address],
    "address": address,
    "chainId": 1,
    "context": r#"{"v":1}"#,
  });
  assert_eq!(problem(&with_context), Some(Problem::InvalidParams));
  let mut without = with_context.clone();
  without.as_object_mut().unwrap().remove("context");
  assert_eq!(problem(&without), None);
}

/// The host's verdict on the shared vector `name`: `Ok(())` or the refusal's
/// reason word. Panics when the vector is missing, so a removed vector fails.
fn network_vector_verdict(name: &str) -> Result<(), &'static str> {
  let v = website_network_vectors();
  let vector = v["vectors"]
    .as_array()
    .unwrap()
    .iter()
    .find(|vector| vector["name"] == name)
    .unwrap_or_else(|| panic!("no shared vector {name}"));
  let request = json!({
    "method": vector["method"],
    "params": vector["params"],
    "address": v["wallet"],
    "chainId": 1,
  });
  parse_request(&request, &contract::ALLOWED_CHAIN_IDS, ORIGIN)
    .map(|_| ())
    .map_err(|problem| problem.reason())
}

/// A transfer (rc.6) is forwarded only as the website writes it: $fake6529
/// from the wallet's own account to an identity, on lane 0, no memo, up to
/// 10,000 $fake6529. Each rule has a refusal vector.
#[test]
fn a_transfer_is_forwarded_only_as_the_website_writes_it() {
  for name in [
    "balance-transfer",
    "balance-transfer-one-unit",
    "balance-transfer-at-cap",
  ] {
    assert_eq!(network_vector_verdict(name), Ok(()), "{name}");
  }
  for name in [
    "balance-transfer-above-cap",
    "balance-transfer-zero-amount",
    "balance-transfer-other-asset",
    "balance-transfer-zero-asset",
    "balance-transfer-to-address",
    "balance-transfer-unknown-recipient-kind",
    "balance-transfer-zero-recipient",
    "balance-transfer-memo",
    "balance-transfer-from-identity",
    "balance-transfer-join-lane-1",
    "balance-transfer-settle-lane-4",
    "balance-transfer-safety-lane-8",
    "balance-transfer-fee-above-cap",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
  assert_eq!(
    network_vector_verdict("balance-transfer-session-key"),
    Err("wrong-wallet")
  );
  assert_eq!(
    network_vector_verdict("balance-transfer-extra-field"),
    Err("unhashable-typed-data")
  );
  assert_eq!(network::operation_lane("BalanceTransfer"), Some(0));
  assert_eq!(network::operation_lane("VoteSet"), None);
  assert_eq!(network::table()["opLanes"]["BalanceTransfer"], json!(0));
  assert_eq!(
    network::table()["limits"]["transferCap"],
    "10000000000000000000000"
  );
}

/// A wallet leaving its identity (rc.6) is forwarded only for the signing
/// wallet itself, for an identity, on lane 0.
#[test]
fn a_wallet_leaving_is_forwarded_only_for_itself() {
  for name in ["identity-remove", "identity-remove-checksummed"] {
    assert_eq!(network_vector_verdict(name), Ok(()), "{name}");
  }
  for name in [
    "identity-remove-other-wallet",
    "identity-remove-zero-wallet",
    "identity-remove-no-identity",
    "identity-remove-join-lane-1",
    "identity-remove-safety-lane-8",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
  assert_eq!(
    network_vector_verdict("identity-remove-session-key"),
    Err("wrong-wallet")
  );
  assert_eq!(
    network_vector_verdict("identity-remove-extra-field"),
    Err("unhashable-typed-data")
  );
  assert_eq!(network::operation_lane("IdentityRemove"), Some(0));
}

/// Adding a wallet (rc.6): only the identity wallet's first signature, for
/// another non-zero wallet, on lane 1. The joining wallet's own signature is
/// not forwarded.
#[test]
fn only_the_first_signature_of_a_join_is_forwarded() {
  assert_eq!(network_vector_verdict("identity-join"), Ok(()));
  for name in [
    "identity-join-self",
    "identity-join-zero-wallet",
    "identity-join-no-identity",
    "identity-join-money-lane-0",
    "identity-join-safety-lane-8",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
  for name in [
    "identity-join-joiner-signature",
    "identity-join-session-key",
  ] {
    assert_eq!(network_vector_verdict(name), Err("wrong-wallet"), "{name}");
  }
  assert_eq!(
    network_vector_verdict("identity-join-extra-field"),
    Err("unhashable-typed-data")
  );
  assert_eq!(network::operation_lane("IdentityJoin"), Some(1));
}

/// Delegations on the 6529 Network (rc.6): the Delegation Center's
/// collections and use cases, another wallet as delegate, an expiry up to the
/// year 3000, a revoke only of a record the signer holds, lane 0.
#[test]
fn delegations_are_forwarded_only_as_the_delegation_center_writes_them() {
  for name in [
    "delegation-set-identity",
    "delegation-set-wallet-one-token",
    "delegation-set-expiry-at-cap",
    "delegation-revoke-identity",
    "delegation-revoke-own-wallet",
    "delegation-revoke-identity-wallet-record",
    "delegation-revoke-imported-record",
    // The host has no clock; the browser page refuses this one.
    "delegation-set-expired",
  ] {
    assert_eq!(network_vector_verdict(name), Ok(()), "{name}");
  }
  for name in [
    "delegation-set-other-collection",
    "delegation-set-zero-delegate",
    "delegation-set-to-self",
    "delegation-set-use-case-0",
    "delegation-set-use-case-18",
    "delegation-set-consolidation-999",
    "delegation-set-all-tokens-2",
    "delegation-set-all-tokens-with-id",
    "delegation-set-expiry-above-cap",
    "delegation-set-join-lane-1",
    "delegation-revoke-wallet-scope-1",
    "delegation-revoke-wallet-other-holder",
    "delegation-revoke-other-identity",
    "delegation-revoke-holder-not-a-wallet",
    "delegation-revoke-scope-3",
    "delegation-revoke-zero-collection",
    "delegation-revoke-zero-delegate",
    "delegation-revoke-use-case-999",
    "delegation-revoke-use-case-0",
    "delegation-revoke-all-tokens-with-id",
    "delegation-revoke-zero-holder",
    "delegation-revoke-join-lane-1",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
  assert_eq!(
    network_vector_verdict("delegation-set-session-key"),
    Err("wrong-wallet")
  );
  assert_eq!(
    network_vector_verdict("delegation-set-extra-field"),
    Err("unhashable-typed-data")
  );
  assert_eq!(network::operation_lane("DelegationSet"), Some(0));
  assert_eq!(network::operation_lane("DelegationRevoke"), Some(0));
}

/// A moved wave's settings change (`WavePolicyReplace`, the website's
/// `wavePolicyReplace`): the wave's own scope with a raw document CID, on
/// lane 0, for an identity; a decision's scope, a new controller, a decision
/// config, another codec, lane 1 or a session key is refused.
#[test]
fn wave_settings_changes_keep_the_wave_scope() {
  assert_eq!(network_vector_verdict("wave-policy-replace"), Ok(()));
  assert_eq!(
    network_vector_verdict("wave-policy-replace-groups-pinned"),
    Ok(())
  );
  for name in [
    "wave-policy-replace-zero-wave",
    "wave-policy-replace-version-zero",
    "wave-policy-replace-decision-id",
    "wave-policy-replace-decision-scope",
    "wave-policy-replace-config-version",
    "wave-policy-replace-new-controller",
    "wave-policy-replace-submit-group",
    "wave-policy-replace-vote-group",
    "wave-policy-replace-empty-document",
    "wave-policy-replace-dag-pb-document",
    "wave-policy-replace-decision-kind",
    "wave-policy-replace-decision-rolling",
    "wave-policy-replace-decision-gaps",
    "wave-policy-replace-decision-min-vote",
    "wave-policy-replace-decision-template",
    "wave-policy-replace-wallet-account",
    "wave-policy-replace-join-lane-1",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
  assert_eq!(
    network_vector_verdict("wave-policy-replace-session-key"),
    Err("wrong-wallet")
  );
  assert_eq!(network::operation_lane("WavePolicyReplace"), Some(0));
}

/// The cancel of a waiting control change (`PolicyCancel`, POLICY_CANCEL
/// kind 4: a wallet join, the removal of another wallet, or the identity's
/// first signing rules): a non-zero proposal id, for an identity, on lane 0,
/// signed by the wallet itself. Kinds 1 to 3 (signing-rule changes,
/// recoveries and shared-account proposals), a zero id, no identity, another
/// lane, another wallet's key, a session key or an extra body field is
/// refused. The 6529 Network decides the rest.
#[test]
fn a_waiting_control_change_is_cancelled_only_as_kind_4() {
  assert_eq!(network_vector_verdict("policy-cancel"), Ok(()));
  for name in [
    "policy-cancel-kind-1",
    "policy-cancel-kind-2",
    "policy-cancel-kind-3",
    "policy-cancel-zero-proposal",
    "policy-cancel-no-identity",
    "policy-cancel-join-lane-1",
    "policy-cancel-safety-lane-8",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
  for name in [
    "policy-cancel-other-wallet-key",
    "policy-cancel-session-key",
  ] {
    assert_eq!(network_vector_verdict(name), Err("wrong-wallet"), "{name}");
  }
  assert_eq!(
    network_vector_verdict("policy-cancel-extra-field"),
    Err("unhashable-typed-data")
  );
  assert_eq!(network::operation_lane("PolicyCancel"), Some(0));
  assert_eq!(network::table()["opLanes"]["PolicyCancel"], json!(0));
}

/// An entry's edit (`SubmissionEdit`, SUBMISSION_EDIT 0x060C, from rule
/// version 17): a non-zero entry, an expected version of 1 or more (up to
/// the largest uint32), a non-zero manifest and a CID. Each refused vector is
/// the accepted one with one body field changed. A CID whose two-byte codec
/// varint isn't minimal is refused, for SubmissionCreate too. The 6529
/// Network checks the author, the entry's status and the 15 minutes.
#[test]
fn an_entry_edit_is_forwarded_only_with_a_sound_body() {
  for name in ["submission-edit", "submission-edit-largest-version"] {
    assert_eq!(network_vector_verdict(name), Ok(()), "{name}");
  }
  for name in [
    "submission-edit-zero-entry",
    "submission-edit-version-0",
    "submission-edit-zero-manifest",
    "submission-edit-bad-cid",
    "submission-edit-cid-varint-not-minimal",
    "submission-edit-empty-cid",
    "submission-edit-cid-35-bytes",
    "submission-create-cid-varint-not-minimal",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
}

/// A proxy TDH grant (`PtdhGrant`, PTDH_GRANT 0x0801, from rule version 10)
/// for the identity, on lane 0, signed by the wallet itself: a scope the
/// chain takes, 1 to 20 holders (18 once any is a wallet), none the grantor
/// or the signing wallet, none twice, one amount or one each of at least 1,
/// and an end day of 1 or more. The end of grants (`PtdhRevoke`, 0x0802): 1
/// to 16 grant ids, ascending, none zero, for the identity or (principal
/// zero) a wallet holding grants on its own. The browser page also checks a
/// grant's end day against its clock; the host takes those vectors.
#[test]
fn proxy_tdh_is_forwarded_only_as_the_website_drafts_it() {
  for name in [
    "ptdh-grant",
    "ptdh-grant-wallet",
    "ptdh-grant-many",
    "ptdh-grant-most-holders",
    "ptdh-grant-most-holders-with-a-wallet",
    "ptdh-grant-most-scope-items",
    "ptdh-grant-every-family",
    "ptdh-grant-largest-amount",
    "ptdh-grant-ends-in-366-days",
    "ptdh-grant-ends-tomorrow",
    // The page's clock only.
    "ptdh-grant-ends-today",
    "ptdh-grant-ends-in-367-days",
    "ptdh-revoke",
    "ptdh-revoke-one",
    "ptdh-revoke-held-by-wallet",
    "ptdh-revoke-most",
    "ptdh-expiry",
    "ptdh-expiry-wallet",
    "ptdh-expiry-past",
    "ptdh-expiry-too-late",
    "ptdh-rate-rep",
    "ptdh-rate-nic",
    "ptdh-rate-wave",
    "ptdh-rate-wave-bare",
    "ptdh-rate-largest",
  ] {
    assert_eq!(network_vector_verdict(name), Ok(()), "{name}");
  }
  for name in [
    "ptdh-grant-no-identity",
    "ptdh-grant-join-lane-1",
    "ptdh-grant-settle-lane-4",
    "ptdh-grant-safety-lane-8",
    "ptdh-grant-scope-reserved-flag",
    "ptdh-grant-scope-empty",
    "ptdh-grant-scope-everything-and-a-wave",
    "ptdh-grant-scope-everything-and-nic",
    "ptdh-grant-scope-all-decisions-and-a-wave",
    "ptdh-grant-scope-all-decisions-and-a-decision",
    "ptdh-grant-scope-rep-and-a-category",
    "ptdh-grant-scope-wave-rep-and-a-wave",
    "ptdh-grant-scope-zero-wave",
    "ptdh-grant-scope-waves-out-of-order",
    "ptdh-grant-scope-wave-twice",
    "ptdh-grant-scope-every-category",
    "ptdh-grant-scope-nine-items",
    "ptdh-grant-no-holder",
    "ptdh-grant-holder-kind-3",
    "ptdh-grant-zero-holder",
    "ptdh-grant-holder-is-the-grantor",
    "ptdh-grant-holder-is-the-signing-wallet",
    "ptdh-grant-wallet-holder-not-an-address",
    "ptdh-grant-holder-named-twice",
    "ptdh-grant-21-holders",
    "ptdh-grant-19-holders-with-a-wallet",
    "ptdh-grant-amount-0",
    "ptdh-grant-no-amount",
    "ptdh-grant-two-amounts-for-one-holder",
    "ptdh-grant-end-day-0",
    "ptdh-expiry-zero-day",
    "ptdh-expiry-zero-grant",
    "ptdh-expiry-other-lane",
    "ptdh-rate-large",
    "ptdh-rate-zero-grant",
    "ptdh-rate-self",
    "ptdh-rate-zero-target",
    "ptdh-rate-nic-wave",
    "ptdh-rate-wrong-category",
    "ptdh-rate-no-category",
    "ptdh-rate-other-lane",
    "ptdh-revoke-none",
    "ptdh-revoke-zero-grant",
    "ptdh-revoke-out-of-order",
    "ptdh-revoke-grant-twice",
    "ptdh-revoke-17-grants",
    "ptdh-revoke-join-lane-1",
    "ptdh-revoke-safety-lane-8",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
  for name in [
    "ptdh-grant-session-key",
    "ptdh-grant-other-wallet-key",
    "ptdh-revoke-session-key",
    "ptdh-expiry-session",
    "ptdh-rate-session",
  ] {
    assert_eq!(network_vector_verdict(name), Err("wrong-wallet"), "{name}");
  }
  for name in ["ptdh-grant-extra-field", "ptdh-revoke-extra-field"] {
    assert_eq!(
      network_vector_verdict(name),
      Err("unhashable-typed-data"),
      "{name}"
    );
  }
  for operation in ["PtdhGrant", "PtdhRevoke", "PtdhEndSet", "PtdhRate"] {
    assert_eq!(network::operation_lane(operation), Some(0), "{operation}");
    assert_eq!(
      network::table()["opLanes"][operation],
      json!(0),
      "{operation}"
    );
  }
}

/// A decision's pause, resume and archive (rc.7) as the website's decision
/// page writes them, for an identity, on lane 0, signed by the wallet
/// itself: a new pause with no end and reason OTHER that starts when its
/// header expires; the removal of one pause by a non-zero id and version;
/// an archive with disposition ARCHIVE. A zero decision or version, a change
/// of a pause, an end, another reason, another start, no identity, another
/// lane, a session key or an extra body field is refused. The browser page
/// checks the decision and its pauses on the 6529 Network; the host does
/// not.
#[test]
fn a_decision_is_paused_resumed_or_archived_only_as_the_website_writes_it() {
  for name in [
    "wave-pause-set",
    "wave-pause-remove",
    "wave-pause-remove-later-version",
    "decision-archive",
  ] {
    assert_eq!(network_vector_verdict(name), Ok(()), "{name}");
  }
  for name in [
    "wave-pause-set-zero-decision",
    "wave-pause-set-config-version-zero",
    "wave-pause-set-change",
    "wave-pause-set-pause-id",
    "wave-pause-set-pause-version",
    "wave-pause-set-with-end",
    "wave-pause-set-reason-holiday",
    "wave-pause-set-valid-after-start",
    "wave-pause-set-valid-before-start",
    "wave-pause-set-no-identity",
    "wave-pause-set-join-lane-1",
    "wave-pause-set-safety-lane-8",
    "wave-pause-remove-zero-decision",
    "wave-pause-remove-pause-zero",
    "wave-pause-remove-version-zero",
    "wave-pause-remove-no-identity",
    "wave-pause-remove-join-lane-1",
    "wave-pause-remove-safety-lane-8",
    "decision-archive-zero-decision",
    "decision-archive-config-version-zero",
    "decision-archive-disposition-0",
    "decision-archive-disposition-2",
    "decision-archive-no-identity",
    "decision-archive-join-lane-1",
    "decision-archive-safety-lane-8",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
  for name in [
    "wave-pause-set-session-key",
    "wave-pause-remove-session-key",
    "decision-archive-session-key",
  ] {
    assert_eq!(network_vector_verdict(name), Err("wrong-wallet"), "{name}");
  }
  assert_eq!(
    network_vector_verdict("decision-archive-extra-field"),
    Err("unhashable-typed-data")
  );
  for operation in ["WavePauseSet", "WavePauseRemove", "DecisionArchive"] {
    assert_eq!(network::operation_lane(operation), Some(0), "{operation}");
    assert_eq!(
      network::table()["opLanes"][operation],
      json!(0),
      "{operation}"
    );
  }
}

/// A new group (`GroupCreate`, GROUP_CREATE 0x0401) as a moved wave's group
/// editor writes it: public, no controller named, a description commitment,
/// either the wallets listed alone or one to three limits (TDH, REP, NIC, in
/// that order, within the form's open ends), and at most 16 wallets listed
/// and 16 left out, as ascending address words, none in both lists. For an
/// identity, by the wallet's own key, on lane 0. Each refused vector breaks
/// one of these.
#[test]
fn a_new_group_is_forwarded_only_as_the_group_editor_writes_it() {
  for name in [
    "group-create",
    "group-create-list-only",
    "group-create-full-lists",
  ] {
    assert_eq!(network_vector_verdict(name), Ok(()), "{name}");
  }
  for name in [
    "group-create-controller",
    "group-create-visibility-2",
    "group-create-no-description",
    "group-create-mode-3",
    "group-create-list-only-with-limits",
    "group-create-list-only-nobody",
    "group-create-no-limits",
    "group-create-level-limit",
    "group-create-metric-0",
    "group-create-tdh-category",
    "group-create-nic-rater",
    "group-create-rep-rater-without-category",
    "group-create-min-above-max",
    "group-create-max-past-open-end",
    "group-create-min-past-open-end",
    "group-create-limits-out-of-order",
    "group-create-limit-twice",
    "group-create-identity-listed",
    "group-create-listed-not-a-wallet",
    "group-create-zero-wallet-listed",
    "group-create-listed-out-of-order",
    "group-create-listed-twice",
    "group-create-listed-and-left-out",
    "group-create-17-listed",
    "group-create-17-left-out",
    "group-create-no-identity",
    "group-create-join-lane-1",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
  assert_eq!(
    network_vector_verdict("group-create-session-key"),
    Err("wrong-wallet")
  );
  assert_eq!(network::operation_lane("GroupCreate"), Some(0));
  assert_eq!(network::table()["opLanes"]["GroupCreate"], json!(0));
}

/// A group's change in place (`GroupReplace`, GROUP_REPLACE 0x0402): a named
/// group at version 1 or more, the controller kept, and the same definition
/// rules as a new group. The 6529 Network checks that the identity controls
/// the group.
#[test]
fn a_group_change_is_forwarded_only_as_the_group_editor_writes_it() {
  for name in ["group-replace", "group-replace-list-only"] {
    assert_eq!(network_vector_verdict(name), Ok(()), "{name}");
  }
  for name in [
    "group-replace-zero-group",
    "group-replace-version-0",
    "group-replace-new-controller",
    "group-replace-no-description",
    "group-replace-no-limits",
    "group-replace-identity-listed",
    "group-replace-no-identity",
    "group-replace-safety-lane-8",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
  assert_eq!(
    network_vector_verdict("group-replace-session-key"),
    Err("wrong-wallet")
  );
  assert_eq!(network::operation_lane("GroupReplace"), Some(0));
  assert_eq!(network::table()["opLanes"]["GroupReplace"], json!(0));
}

/// A disqualification (`ModerationDecide`, MODERATION_DECIDE 0x0504) as an
/// entry's Disqualify writes it: action 1 on exactly one entry, named with
/// its version, in a named wave at its policy version, with a reason
/// commitment and no end. For an identity, on lane 0. The 6529 Network checks
/// that the identity manages or moderates the wave.
#[test]
fn a_disqualification_is_forwarded_only_for_one_entry_with_a_reason() {
  assert_eq!(network_vector_verdict("moderation-decide"), Ok(()));
  for name in [
    "moderation-decide-zero-wave",
    "moderation-decide-policy-version-0",
    "moderation-decide-action-2",
    "moderation-decide-no-entry",
    "moderation-decide-two-entries",
    "moderation-decide-zero-entry",
    "moderation-decide-entry-version-0",
    "moderation-decide-zero-reason",
    "moderation-decide-until",
    "moderation-decide-no-identity",
    "moderation-decide-safety-lane-8",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
  assert_eq!(
    network_vector_verdict("moderation-decide-session-key"),
    Err("wrong-wallet")
  );
  assert_eq!(network::operation_lane("ModerationDecide"), Some(0));
  assert_eq!(network::table()["opLanes"]["ModerationDecide"], json!(0));
}

/// A new wave or subwave (`WaveCreate`, WAVE_CREATE 0x0501) as Create Wave
/// and New subwave write it: a chat wave, no controller named, its view,
/// chat and admin groups each following its latest version (version 0) or
/// none, and a raw sha2-256 document CID. For an identity, by the wallet's
/// own key, on lane 0.
#[test]
fn a_new_wave_is_forwarded_only_as_create_wave_writes_it() {
  for name in ["wave-create", "wave-create-groups"] {
    assert_eq!(network_vector_verdict(name), Ok(()), "{name}");
  }
  for name in [
    "wave-create-type-2",
    "wave-create-controller",
    "wave-create-pinned-group",
    "wave-create-version-of-no-group",
    "wave-create-empty-document",
    "wave-create-dag-pb-document",
    "wave-create-no-identity",
    "wave-create-join-lane-1",
  ] {
    assert_eq!(network_vector_verdict(name), Err("network-rule"), "{name}");
  }
  assert_eq!(
    network_vector_verdict("wave-create-session-key"),
    Err("wrong-wallet")
  );
  assert_eq!(network::operation_lane("WaveCreate"), Some(0));
  assert_eq!(network::table()["opLanes"]["WaveCreate"], json!(0));
}

/// 6529 Network typed data in another network's domain, or for an operation
/// that is not on the list, is unknown; the list never includes role and
/// decision settings (transfers, leaving, a join's first signature,
/// delegations, a moved wave's settings, the cancel of a waiting control
/// change, groups, disqualifying and a new wave only as above).
#[test]
fn the_network_list_is_closed() {
  for op in ["RoleGrant", "DecisionCreate", "DecisionOpen"] {
    assert!(network::types(op).is_none(), "{op}");
  }
  assert_eq!(network::NETWORK_ID, network::domain()["salt"]);
  assert_eq!(Problem::NetworkRule.reason(), "network-rule");
  assert_eq!(Problem::NetworkRule.code(), BridgeCode::Refused);
}
