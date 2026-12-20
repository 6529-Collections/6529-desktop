// OWNER: wallet-forwarding
//
// The transaction allow-list for `eth_sendTransaction` (Wallet Complete
// step 2: 6529 contracts). The website's table
// (`lib/desktop/wallet-transactions/rules.ts`) is the source of truth;
// `table()` mirrors it here as data, and tests.rs checks it against the
// website's own dump (`testdata/website-tx-rules.json`, made by
// `testdata/gen-website-vectors.ts`) and against shared vectors. The
// `transactionRules` capability is the SHA-256 of the table's canonical
// JSON (the website's `hash.ts`), so a website and a host with different
// tables refuse transactions instead of disagreeing silently.
//
// A transaction is allowed only when one rule matches its chain, `to` and
// selector (or, for a rule without a selector, empty `data`), its calldata
// decodes strictly by the rule's signature (abi.rs: decode, re-encode,
// byte-equal), every argument rule holds and the value is within the rule's
// bounds. The host cannot read prices: value bounds are sanity caps, and
// the browser page checks the exact price before it enables Send.
//
// Rule format and vocabulary (the website's `types.ts`; closed: an unknown
// key makes the table invalid, and an invalid table refuses every
// transaction):
// - a rule: `{id, chainId, to, selector, signature, args, value, risk}`;
//   `args` lists every parameter in order as `{name, type, rule}`;
// - literals: uints as decimal strings, addresses as lower-case hex, bools,
//   or "$from" (the request's `from`);
// - argument rules, every key present must hold: `any`, `equals`,
//   `notEqual`, `notZero` (not the zero address, not 0), `oneOf`, `uintMin`,
//   `uintMax`, `lenMin`, `lenMax` (array elements, `bytes` length, UTF-8
//   bytes of a string), `readableAscii` (1-128 printable ASCII),
//   `readableText` (empty, or text the message rules call readable),
//   `emptyBytes`, `sameLength` (as many elements as each named array),
//   `each` (a rule for every element; inside it, an argument named by
//   `zeroIf` that is an array is read at the same index), `zeroIf` ({arg,
//   equals}: this value is 0 when that argument equals the literal);
// - value (wei, decimal strings, inclusive): `{min, max}` or `{min,
//   maxPerUnit, unitsArg}`;
// - risk: "normal", "high" or `{highIf: [conditions]}`, a condition being
//   `{arg, is: <argument rule>}` (for an array argument: any element) or
//   `{valueAbove: wei}`. The host computes risk for the shared vectors only;
//   the browser page shows it.

use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use super::abi::{self, Function, Type, U256};
use super::crypto::{self, Address};
use super::messages;

/// The canonical table's format version (its `v`).
pub const TABLE_VERSION: u64 = 1;
/// Largest `data` an `eth_sendTransaction` request may carry, in bytes.
pub const MAX_DATA_BYTES: usize = 10 * 1024;

// ---------------------------------------------------------------------------
// The table (mirrors the website's rules module)

const ANY_COLLECTION: &str = "0x8888888888888888888888888888888888888888";
const MEMES: &str = "0x33fd426905f149f8376e227d0c9d3340aad17af1";
const MEME_LAB: &str = "0x4db52a61dc491e15a2f78f5ac001c14ffe3568cb";
const GRADIENT: &str = "0x0c58ef43ff3032005e472cb5709f8908acb00205";
const DELEGATION: &str = "0x2202cb9c00487e7e8ef21e6d8e914b32e709f43d";
const MANIFOLD_LAZY_CLAIM: &str = "0x26bbea7803dcac346d5f5f135b57cf2c752a02be";
/// The drop forge test creator contract on Sepolia.
const SEPOLIA_MEMES_CREATOR: &str = "0xb84170c1073c7292ed108c3f0d1d2a1f304caa2c";
const NEXTGEN_MINTER_MAINNET: &str = "0x6113fd2c91514e84e6149c6ede47f2e09545253a";
const NEXTGEN_MINTER_SEPOLIA: &str = "0xada9027eaf134038d3731f677241c4351b799eb4";
const SUBSCRIPTIONS: &str = "0xcaac2b43b1b40edbfaddb5aebde9a90a27e1a3be";
/// The "never expires" expiry the website writes.
const NEVER_EXPIRES: &str = "64060588800";
/// At most this much per minted card (a sanity cap, not a price).
const MEMES_MAX_PER_CARD: &str = "200000000000000000";
const ONE_ETH: &str = "1000000000000000000";
const TEN_ETH: &str = "10000000000000000000";
const MAINNET: u64 = 1;
const SEPOLIA: u64 = 11_155_111;
const FROM: &str = "$from";

/// Use cases 1-17, primary address (997), management (998), consolidation (999).
fn use_cases() -> Value {
  let mut cases: Vec<String> = (1..=17).map(|n: u32| n.to_string()).collect();
  cases.extend(["997", "998", "999"].map(str::to_owned));
  json!(cases)
}

/// All, minting, airdrops, mint to address, primary, management, consolidation.
fn high_use_cases() -> Value {
  json!(["1", "2", "3", "17", "997", "998", "999"])
}

fn collection() -> Value {
  json!({ "oneOf": [ANY_COLLECTION, MEMES, MEME_LAB, GRADIENT] })
}

fn use_case() -> Value {
  json!({ "oneOf": use_cases() })
}

fn delegate() -> Value {
  json!({ "notZero": true, "notEqual": FROM })
}

fn expiry() -> Value {
  json!({ "uintMax": NEVER_EXPIRES })
}

fn token_id_for_all_tokens() -> Value {
  json!({ "zeroIf": { "arg": "_allTokens", "equals": true } })
}

pub(super) fn any() -> Value {
  json!({ "any": true })
}

fn high_use_case(arg: &str) -> Value {
  json!({ "highIf": [{ "arg": arg, "is": { "oneOf": high_use_cases() } }] })
}

pub(super) fn zero_value() -> Value {
  json!({ "min": "0", "max": "0" })
}

/// A rule. `args` are `(name, rule)` in parameter order; each argument's
/// `type` and the selector come from `signature`, so they cannot disagree
/// with it.
pub(super) fn rule(
  id: &str,
  chain_id: u64,
  to: &str,
  signature: Option<&str>,
  args: Vec<(&str, Value)>,
  value: Value,
  risk: Value,
) -> Value {
  let function = signature.and_then(Function::parse);
  let types: Vec<String> = function
    .as_ref()
    .map(|f| f.inputs.iter().map(Type::canonical).collect())
    .unwrap_or_default();
  let args: Vec<Value> = args
    .into_iter()
    .enumerate()
    .map(|(i, (name, rule))| {
      json!({ "name": name, "type": types.get(i).cloned().unwrap_or_default(), "rule": rule })
    })
    .collect();
  json!({
    "id": id,
    "chainId": chain_id,
    "to": to,
    "selector": function.as_ref().map(Function::selector_hex),
    "signature": signature,
    "args": args,
    "value": value,
    "risk": risk,
  })
}

fn delegation_rules() -> Vec<Value> {
  let d = DELEGATION;
  vec![
    rule(
      "delegation.register",
      MAINNET,
      d,
      Some("registerDelegationAddress(address,address,uint256,uint256,bool,uint256)"),
      vec![
        ("_collectionAddress", collection()),
        ("_delegationAddress", delegate()),
        ("_expiryDate", expiry()),
        ("_useCase", use_case()),
        ("_allTokens", any()),
        ("_tokenId", token_id_for_all_tokens()),
      ],
      zero_value(),
      high_use_case("_useCase"),
    ),
    rule(
      "delegation.registerAsManager",
      MAINNET,
      d,
      Some("registerDelegationAddressUsingSubDelegation(address,address,address,uint256,uint256,bool,uint256)"),
      vec![
        ("_delegatorAddress", delegate()),
        ("_collectionAddress", collection()),
        ("_delegationAddress", delegate()),
        ("_expiryDate", expiry()),
        ("_useCase", use_case()),
        ("_allTokens", any()),
        ("_tokenId", token_id_for_all_tokens()),
      ],
      zero_value(),
      json!("high"),
    ),
    rule(
      "delegation.update",
      MAINNET,
      d,
      Some("updateDelegationAddress(address,address,address,uint256,uint256,bool,uint256)"),
      vec![
        ("_collectionAddress", collection()),
        ("_olddelegationAddress", json!({ "notZero": true })),
        ("_newdelegationAddress", delegate()),
        ("_expiryDate", expiry()),
        ("_useCase", use_case()),
        ("_allTokens", any()),
        ("_tokenId", token_id_for_all_tokens()),
      ],
      zero_value(),
      high_use_case("_useCase"),
    ),
    rule(
      "delegation.batchRegister",
      MAINNET,
      d,
      Some("batchDelegations(address[],address[],uint256[],uint256[],bool[],uint256[])"),
      vec![
        (
          "_collectionAddresses",
          json!({
            "lenMin": 1,
            "lenMax": 5,
            "sameLength": ["_delegationAddresses", "_expiryDates", "_useCases", "_allTokens", "_tokenIds"],
            "each": collection(),
          }),
        ),
        ("_delegationAddresses", json!({ "each": delegate() })),
        ("_expiryDates", json!({ "each": expiry() })),
        ("_useCases", json!({ "each": use_case() })),
        ("_allTokens", any()),
        ("_tokenIds", json!({ "each": token_id_for_all_tokens() })),
      ],
      zero_value(),
      high_use_case("_useCases"),
    ),
    rule(
      "delegation.revoke",
      MAINNET,
      d,
      Some("revokeDelegationAddress(address,address,uint256)"),
      vec![
        ("_collectionAddress", collection()),
        ("_delegationAddress", any()),
        ("_useCase", use_case()),
      ],
      zero_value(),
      json!("normal"),
    ),
    rule(
      "delegation.revokeAsManager",
      MAINNET,
      d,
      Some("revokeDelegationAddressUsingSubdelegation(address,address,address,uint256)"),
      vec![
        ("_delegatorAddress", delegate()),
        ("_collectionAddress", collection()),
        ("_delegationAddress", any()),
        ("_useCase", use_case()),
      ],
      zero_value(),
      json!("normal"),
    ),
    rule(
      "delegation.batchRevoke",
      MAINNET,
      d,
      Some("batchRevocations(address[],address[],uint256[])"),
      vec![
        (
          "_collectionAddresses",
          json!({
            "lenMin": 1,
            "lenMax": 5,
            "sameLength": ["_delegationAddresses", "_useCases"],
            "each": collection(),
          }),
        ),
        ("_delegationAddresses", any()),
        ("_useCases", json!({ "each": use_case() })),
      ],
      zero_value(),
      json!("normal"),
    ),
    rule(
      "delegation.lockCollection",
      MAINNET,
      d,
      Some("setCollectionLock(address,bool)"),
      vec![("_collectionAddress", collection()), ("_status", any())],
      zero_value(),
      json!("normal"),
    ),
    rule(
      "delegation.lockUseCase",
      MAINNET,
      d,
      Some("setCollectionUsecaseLock(address,uint256,bool)"),
      vec![
        ("_collectionAddress", collection()),
        ("_useCase", use_case()),
        ("_status", any()),
      ],
      zero_value(),
      json!("normal"),
    ),
  ]
}

fn memes_mint_rules(chain_id: u64, creator: &str) -> Vec<Value> {
  let proof = json!({ "lenMax": 32 });
  let batch_args = |mint_for: Value| {
    vec![
      ("creatorContractAddress", json!({ "equals": creator })),
      ("instanceId", any()),
      ("mintCount", json!({ "uintMin": "1", "uintMax": "100" })),
      (
        "mintIndices",
        json!({ "lenMax": 100, "sameLength": ["merkleProofs"] }),
      ),
      ("merkleProofs", json!({ "lenMax": 100, "each": proof })),
      ("mintFor", mint_for),
    ]
  };
  let batch_value =
    json!({ "min": "1", "maxPerUnit": MEMES_MAX_PER_CARD, "unitsArg": "mintCount" });
  let recipient_is_not_sender =
    json!({ "highIf": [{ "arg": "mintFor", "is": { "notEqual": FROM } }] });
  vec![
    rule(
      "memes.mint",
      chain_id,
      MANIFOLD_LAZY_CLAIM,
      Some("mint(address,uint256,uint32,bytes32[],address)"),
      vec![
        ("creatorContractAddress", json!({ "equals": creator })),
        ("instanceId", any()),
        ("mintIndex", any()),
        ("merkleProof", proof.clone()),
        ("mintFor", json!({ "notZero": true })),
      ],
      json!({ "min": "1", "max": MEMES_MAX_PER_CARD }),
      recipient_is_not_sender.clone(),
    ),
    rule(
      "memes.mintBatch",
      chain_id,
      MANIFOLD_LAZY_CLAIM,
      Some("mintBatch(address,uint256,uint16,uint32[],bytes32[][],address)"),
      batch_args(json!({ "notZero": true })),
      batch_value.clone(),
      recipient_is_not_sender,
    ),
    rule(
      "memes.mintProxy",
      chain_id,
      MANIFOLD_LAZY_CLAIM,
      Some("mintProxy(address,uint256,uint16,uint32[],bytes32[][],address)"),
      batch_args(json!({ "notZero": true, "notEqual": FROM })),
      batch_value,
      json!("high"),
    ),
  ]
}

fn nextgen_mint_rule(chain_id: u64, minter: &str) -> Value {
  rule(
    "nextgen.mint",
    chain_id,
    minter,
    Some("mint(uint256,uint256,uint256,string,address,bytes32[],address,uint256)"),
    vec![
      ("_collectionID", any()),
      (
        "_numberOfTokens",
        json!({ "uintMin": "1", "uintMax": "100" }),
      ),
      ("_maxAllowance", any()),
      (
        "_tokenData",
        json!({ "readableText": true, "lenMax": 1024 }),
      ),
      ("_mintTo", json!({ "notZero": true })),
      ("merkleProof", json!({ "lenMax": 32 })),
      ("_delegator", any()),
      ("_saltfun_o", any()),
    ],
    json!({ "min": "0", "maxPerUnit": ONE_ETH, "unitsArg": "_numberOfTokens" }),
    json!({ "highIf": [
      { "arg": "_mintTo", "is": { "notEqual": FROM } },
      { "arg": "_delegator", "is": { "notZero": true } }
    ] }),
  )
}

/// ERC-721 contracts whose NFTs a sender may transfer: 6529 Gradient,
/// NextGen (mainnet) and NextGen (Sepolia).
const ERC721_CONTRACTS: [(u64, &str); 3] = [
  (MAINNET, GRADIENT),
  (MAINNET, "0x45882f9bc325e14fbb298a1df930c43a874b83ae"),
  (SEPOLIA, "0x60671e59a349589ad74be6cd643003a0abb38cc3"),
];
/// ERC-1155 contracts: The Memes, Meme Lab, the drop forge test contract.
const ERC1155_CONTRACTS: [(u64, &str); 3] = [
  (MAINNET, MEMES),
  (MAINNET, MEME_LAB),
  (SEPOLIA, SEPOLIA_MEMES_CREATOR),
];
const BURN_ADDRESS: &str = "0x000000000000000000000000000000000000dead";

/// NFT transfers (step 4): the sender's own NFTs, with the standard's safe
/// transfer, to any address but zero, burn, the sender or the contract.
fn transfer_rules() -> Vec<Value> {
  let sender = || json!({ "equals": FROM });
  let recipient = |to: &str| json!({ "notZero": true, "noneOf": [FROM, BURN_ADDRESS, to] });
  let amount = || json!({ "uintMin": "1", "uintMax": "10000" });
  let empty = || json!({ "emptyBytes": true });
  let mut rules = Vec::new();
  for (chain_id, to) in ERC721_CONTRACTS {
    rules.push(rule(
      "nft.transfer721",
      chain_id,
      to,
      Some("safeTransferFrom(address,address,uint256)"),
      vec![
        ("from", sender()),
        ("to", recipient(to)),
        ("tokenId", any()),
      ],
      zero_value(),
      json!("transfer"),
    ));
  }
  for (chain_id, to) in ERC1155_CONTRACTS {
    rules.push(rule(
      "nft.transfer1155",
      chain_id,
      to,
      Some("safeTransferFrom(address,address,uint256,uint256,bytes)"),
      vec![
        ("from", sender()),
        ("to", recipient(to)),
        ("id", any()),
        ("amount", amount()),
        ("data", empty()),
      ],
      zero_value(),
      json!("transfer"),
    ));
    rules.push(rule(
      "nft.batchTransfer1155",
      chain_id,
      to,
      Some("safeBatchTransferFrom(address,address,uint256[],uint256[],bytes)"),
      vec![
        ("from", sender()),
        ("to", recipient(to)),
        (
          "ids",
          json!({ "lenMin": 1, "lenMax": 50, "sameLength": ["amounts"] }),
        ),
        ("amounts", json!({ "each": amount() })),
        ("data", empty()),
      ],
      zero_value(),
      json!("transfer"),
    ));
  }
  rules
}

/// The pinned 6529 Provenance registries (Sepolia, tag v1.0.0-rc.1, owned
/// by the 2-of-3 test Safe): the test registry and the Museum catalog.
pub const PROVENANCE_REGISTRIES: [(u64, &str); 2] = [
  (SEPOLIA, "0x0e289576c7565d29018134517309668946ffc912"),
  (SEPOLIA, "0xee91c45a1893fbb45ce8eea170ef05d8d85bb850"),
];

/// A tuple field `{name, type, rule}` (and `components` for a tuple).
pub(super) fn field(name: &str, ty: &str, rule: Value) -> Value {
  json!({ "name": name, "type": ty, "rule": rule })
}

/// `HashRef(uint16 algorithm, bytes32 digest, bytes32 canonicalizationId)`.
pub fn hash_ref(name: &str) -> Value {
  json!({
    "name": name,
    "type": "(uint16,bytes32,bytes32)",
    "rule": any(),
    "components": [
      field("algorithm", "uint16", json!({ "oneOf": ["1", "2"] })),
      field("digest", "bytes32", json!({ "notZero": true })),
      field("canonicalizationId", "bytes32", any()),
    ],
  })
}

/// Adds `components` to argument `index` of a rule built by `rule()`.
pub fn with_components(mut rule: Value, index: usize, components: Value) -> Value {
  if let Some(arg) = rule["args"].get_mut(index).and_then(Value::as_object_mut) {
    arg.insert("components".to_owned(), components);
  }
  rule
}

/// Provenance publisher calls (step 3a): open a release, publish records,
/// seal it, on a pinned registry, with no value. 15 records of the largest
/// valid size (64-byte CID, 128-byte label) fit `MAX_DATA_BYTES`.
fn provenance_rules() -> Vec<Value> {
  let cid = || json!({ "lenMax": 64 });
  let label = || json!({ "readableText": true, "lenMax": 128 });
  let not_zero = || json!({ "notZero": true });
  let mut rules = Vec::new();
  for (chain_id, to) in PROVENANCE_REGISTRIES {
    rules.push(with_components(
      rule(
        "provenance.openRelease",
        chain_id,
        to,
        Some("openRelease((bytes,(uint16,bytes32,bytes32),bytes,bytes32,bytes20,string))"),
        vec![("header", any())],
        zero_value(),
        json!("normal"),
      ),
      0,
      json!([
        field("manifestCid", "bytes", cid()),
        hash_ref("manifestHash"),
        field("rootCid", "bytes", cid()),
        field("arweaveId", "bytes32", any()),
        field("sourceCommit", "bytes20", any()),
        field("label", "string", label()),
      ]),
    ));
    rules.push(with_components(
      rule(
        "provenance.publish",
        chain_id,
        to,
        Some("publish(uint32,(bytes32,bytes32,bytes32,(uint16,bytes32,bytes32),uint64,bytes,bytes32,string,uint32)[])"),
        vec![
          ("releaseId", not_zero()),
          ("records", json!({ "lenMin": 1, "lenMax": 20 })),
        ],
        zero_value(),
        json!("normal"),
      ),
      1,
      json!([
        field("subjectId", "bytes32", not_zero()),
        field("recordType", "bytes32", not_zero()),
        field("schemaId", "bytes32", not_zero()),
        hash_ref("contentHash"),
        field("effectiveAt", "uint64", not_zero()),
        field("cid", "bytes", cid()),
        field("arweaveId", "bytes32", any()),
        field("label", "string", label()),
        field("expectedVersion", "uint32", any()),
      ]),
    ));
    rules.push(rule(
      "provenance.sealRelease",
      chain_id,
      to,
      Some("sealRelease(uint32,uint32)"),
      vec![("releaseId", not_zero()), ("expectedRecordCount", any())],
      zero_value(),
      json!("normal"),
    ));
  }
  rules
}

/// Sorts rules as the website's canonical JSON does: `id`, `chainId`, `to`.
pub fn sort_rules(rules: &mut [Value]) {
  let key = |r: &Value| {
    (
      r["id"].as_str().unwrap_or_default().to_owned(),
      r["chainId"].as_u64().unwrap_or_default(),
      r["to"].as_str().unwrap_or_default().to_owned(),
    )
  };
  rules.sort_by_key(key);
}

/// The rules in the website's canonical form: `{v, rules}`, rules ordered
/// by `id`, `chainId`, then `to`.
pub fn table() -> Value {
  let mut rules = delegation_rules();
  rules.extend(memes_mint_rules(MAINNET, MEMES));
  rules.extend(memes_mint_rules(SEPOLIA, SEPOLIA_MEMES_CREATOR));
  rules.push(nextgen_mint_rule(MAINNET, NEXTGEN_MINTER_MAINNET));
  rules.push(nextgen_mint_rule(SEPOLIA, NEXTGEN_MINTER_SEPOLIA));
  rules.push(rule(
    "subscriptions.topUp",
    MAINNET,
    SUBSCRIPTIONS,
    None,
    vec![],
    json!({ "min": "1", "max": TEN_ETH }),
    json!({ "highIf": [{ "valueAbove": ONE_ETH }] }),
  ));
  rules.extend(transfer_rules());
  rules.extend(provenance_rules());
  sort_rules(&mut rules);
  json!({ "v": TABLE_VERSION, "rules": rules })
}

/// Canonical JSON (the website's `canonicalTransactionRulesJson`): object
/// keys sorted by UTF-16 code unit at every level (as JavaScript's default
/// sort), arrays in order, no whitespace. Sorted here explicitly, whatever
/// map order serde_json is built with.
pub fn canonical_json(value: &Value) -> String {
  fn write(value: &Value, out: &mut String) {
    match value {
      Value::Array(items) => {
        out.push('[');
        for (i, item) in items.iter().enumerate() {
          if i > 0 {
            out.push(',');
          }
          write(item, out);
        }
        out.push(']');
      }
      Value::Object(map) => {
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        out.push('{');
        for (i, key) in keys.into_iter().enumerate() {
          if i > 0 {
            out.push(',');
          }
          out.push_str(&serde_json::to_string(key).unwrap_or_default());
          out.push(':');
          write(&map[key], out);
        }
        out.push('}');
      }
      other => out.push_str(&serde_json::to_string(other).unwrap_or_default()),
    }
  }
  let mut out = String::new();
  write(value, &mut out);
  out
}

/// `transactionRules` for `capabilities()`: lower-case hex SHA-256 of the
/// canonical table.
pub fn rules_hash() -> &'static str {
  static HASH: OnceLock<String> = OnceLock::new();
  HASH.get_or_init(|| crypto::hex(&crypto::sha256(canonical_json(&table()).as_bytes())))
}

// ---------------------------------------------------------------------------
// The parsed table

#[derive(Debug, Clone, PartialEq, Eq)]
enum Literal {
  Address(Address),
  Uint(U256),
  Bool(bool),
  /// "$from".
  From,
}

#[derive(Debug, Clone, Default)]
struct ArgRule {
  equals: Option<Literal>,
  not_equal: Option<Literal>,
  not_zero: bool,
  one_of: Option<Vec<Literal>>,
  none_of: Option<Vec<Literal>>,
  uint_min: Option<U256>,
  uint_max: Option<U256>,
  len_min: Option<usize>,
  len_max: Option<usize>,
  readable_ascii: bool,
  readable_text: bool,
  empty_bytes: bool,
  same_length: Vec<String>,
  each: Option<Box<ArgRule>>,
  zero_if: Option<(String, Literal)>,
}

#[derive(Debug, Clone)]
enum MaxValue {
  Fixed(U256),
  PerUnit(U256, String),
}

#[derive(Debug, Clone)]
enum Condition {
  Arg(String, Box<ArgRule>),
  ValueAbove(U256),
}

#[derive(Debug, Clone)]
enum RiskRule {
  Normal,
  High,
  Transfer,
  HighIf(Vec<Condition>),
}

/// How much the browser page warns about an allowed transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
  Normal,
  High,
  /// Moves the sender's NFTs to another address (recipient confirmation).
  Transfer,
}

impl Risk {
  pub fn as_str(self) -> &'static str {
    match self {
      Risk::Normal => "normal",
      Risk::High => "high",
      Risk::Transfer => "transfer",
    }
  }
}

/// A parameter (or tuple field): name, type, rule and, for a tuple or a
/// tuple array, its fields' rules.
#[derive(Debug, Clone)]
struct Arg {
  name: String,
  ty: Type,
  rule: ArgRule,
  components: Vec<Arg>,
}

#[derive(Debug, Clone)]
struct Rule {
  id: String,
  chain_id: u64,
  to: Address,
  function: Option<Function>,
  /// Parameters, in order.
  args: Vec<Arg>,
  value_min: U256,
  value_max: MaxValue,
  risk: RiskRule,
}

fn obj(v: &Value) -> Result<&Map<String, Value>, String> {
  v.as_object().ok_or_else(|| format!("not an object: {v}"))
}

fn text<'a>(o: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
  o.get(key)
    .and_then(Value::as_str)
    .ok_or_else(|| format!("missing string {key}"))
}

fn wei(v: Option<&Value>) -> Result<U256, String> {
  v.and_then(Value::as_str)
    .and_then(U256::from_dec)
    .ok_or_else(|| format!("bad wei amount {v:?}"))
}

fn exact_keys(o: &Map<String, Value>, keys: &[&str]) -> Result<(), String> {
  match o.keys().find(|k| !keys.contains(&k.as_str())) {
    Some(k) => Err(format!("unknown key {k}")),
    None if o.len() == keys.len() => Ok(()),
    None => Err(format!("missing keys, want {keys:?}")),
  }
}

/// A literal for a value of type `ty`.
fn literal(v: &Value, ty: &Type) -> Result<Literal, String> {
  if v.as_str() == Some("$from") {
    return match ty {
      Type::Address => Ok(Literal::From),
      _ => Err("$from on a non-address".into()),
    };
  }
  let bad = || format!("bad literal {v} for {}", ty.canonical());
  match ty {
    Type::Address => {
      // Lower case only, so the table has one spelling per address.
      let s = v.as_str().ok_or_else(bad)?;
      if s != s.to_ascii_lowercase() {
        return Err(bad());
      }
      crypto::parse_address(s)
        .map(Literal::Address)
        .ok_or_else(bad)
    }
    // Decimal strings only (no JSON numbers: they lose precision in JS).
    Type::Uint(_) => v
      .as_str()
      .and_then(U256::from_dec)
      .map(Literal::Uint)
      .ok_or_else(bad),
    Type::Bool => v.as_bool().map(Literal::Bool).ok_or_else(bad),
    _ => Err(bad()),
  }
}

/// Parses an argument rule for a value of type `ty`; `names` are the
/// function's parameters (with types) for `sameLength` / `zeroIf`.
fn arg_rule(v: &Value, ty: &Type, names: &[(String, Type)]) -> Result<ArgRule, String> {
  let o = obj(v)?;
  let mut r = ArgRule::default();
  let flag = |key: &str| -> Result<bool, String> {
    match o.get(key) {
      None => Ok(false),
      Some(Value::Bool(true)) => Ok(true),
      Some(other) => Err(format!("{key} must be true, got {other}")),
    }
  };
  let count = |key: &str| -> Result<Option<usize>, String> {
    o.get(key)
      .map(|v| {
        v.as_u64()
          .and_then(|n| usize::try_from(n).ok())
          .ok_or_else(|| format!("bad {key}"))
      })
      .transpose()
  };
  let type_of = |name: &str| -> Result<&Type, String> {
    names
      .iter()
      .find(|(n, _)| n == name)
      .map(|(_, t)| t)
      .ok_or_else(|| format!("unknown argument {name}"))
  };
  for key in o.keys() {
    match key.as_str() {
      "any" => {
        flag("any")?;
      }
      "equals" => r.equals = Some(literal(&o[key], ty)?),
      "notEqual" => r.not_equal = Some(literal(&o[key], ty)?),
      "notZero" => r.not_zero = flag(key)?,
      "oneOf" | "noneOf" => {
        let items = o[key].as_array().ok_or("oneOf/noneOf must be an array")?;
        let set = Some(
          items
            .iter()
            .map(|i| literal(i, ty))
            .collect::<Result<_, _>>()?,
        );
        if key == "oneOf" {
          r.one_of = set;
        } else {
          r.none_of = set;
        }
      }
      "uintMin" => r.uint_min = Some(wei(o.get(key))?),
      "uintMax" => r.uint_max = Some(wei(o.get(key))?),
      "lenMin" => r.len_min = count(key)?,
      "lenMax" => r.len_max = count(key)?,
      "readableAscii" => r.readable_ascii = flag(key)?,
      "readableText" => r.readable_text = flag(key)?,
      "emptyBytes" => r.empty_bytes = flag(key)?,
      "sameLength" => {
        let others = o[key].as_array().ok_or("sameLength must list arguments")?;
        if others.is_empty() || !matches!(ty, Type::Array(_)) {
          return Err("sameLength needs arrays".into());
        }
        for other in others {
          let other = other.as_str().ok_or("sameLength must list arguments")?;
          if !matches!(type_of(other)?, Type::Array(_)) {
            return Err("sameLength needs arrays".into());
          }
          r.same_length.push(other.to_owned());
        }
      }
      "each" => {
        let Type::Array(inner) = ty else {
          return Err("each on a non-array".into());
        };
        r.each = Some(Box::new(arg_rule(&o[key], inner, names)?));
      }
      "zeroIf" => {
        let z = obj(&o[key])?;
        exact_keys(z, &["arg", "equals"])?;
        let other = text(z, "arg")?;
        let other_ty = match type_of(other)? {
          Type::Array(inner) => inner.as_ref(),
          t => t,
        };
        r.zero_if = Some((other.to_owned(), literal(&z["equals"], other_ty)?));
      }
      other => return Err(format!("unknown argument rule {other}")),
    }
  }
  Ok(r)
}

/// The tuple a type is, or whose array it is.
fn tuple_items(ty: &Type) -> Option<&[Type]> {
  match ty {
    Type::Tuple(items) => Some(items),
    Type::Array(inner) => match inner.as_ref() {
      Type::Tuple(items) => Some(items),
      _ => None,
    },
    _ => None,
  }
}

/// Checks an argument's keys and type text; its name. `components` is
/// present exactly for a tuple or a tuple array.
fn arg_shape(a: &Map<String, Value>, ty: &Type) -> Result<String, String> {
  if tuple_items(ty).is_some() {
    exact_keys(a, &["name", "type", "rule", "components"])?;
  } else {
    exact_keys(a, &["name", "type", "rule"])?;
  }
  let name = text(a, "name")?.to_owned();
  if name.is_empty() {
    return Err("empty argument name".into());
  }
  if text(a, "type")? != ty.canonical() {
    return Err(format!("type of {name} is not {}", ty.canonical()));
  }
  Ok(name)
}

/// A tuple argument's fields, in order, with their rules. Field rules see
/// no other arguments (`sameLength` and `zeroIf` cannot parse).
fn components(a: &Map<String, Value>, ty: &Type) -> Result<Vec<Arg>, String> {
  let Some(items) = tuple_items(ty) else {
    return Ok(Vec::new());
  };
  let raw = a["components"].as_array().ok_or("components")?;
  if raw.len() != items.len() {
    return Err("one components entry per tuple field".into());
  }
  let mut out: Vec<Arg> = Vec::new();
  for (c, item) in raw.iter().zip(items) {
    let c = obj(c)?;
    let name = arg_shape(c, item)?;
    if out.iter().any(|f| f.name == name) {
      return Err(format!("field name {name}"));
    }
    out.push(Arg {
      name,
      ty: item.clone(),
      rule: arg_rule(&c["rule"], item, &[])?,
      components: components(c, item)?,
    });
  }
  Ok(out)
}

fn parse_rule(v: &Value) -> Result<Rule, String> {
  let o = obj(v)?;
  exact_keys(
    o,
    &[
      "id",
      "chainId",
      "to",
      "selector",
      "signature",
      "args",
      "value",
      "risk",
    ],
  )?;
  let id = text(o, "id")?.to_owned();
  let ctx = |e: String| format!("{id}: {e}");
  let chain_id = o["chainId"].as_u64().ok_or_else(|| ctx("chainId".into()))?;
  let to_text = text(o, "to")?;
  if to_text != to_text.to_ascii_lowercase() {
    return Err(ctx("to must be lower case".into()));
  }
  let to = crypto::parse_address(to_text).ok_or_else(|| ctx("to".into()))?;
  let function = match (&o["signature"], &o["selector"]) {
    (Value::Null, Value::Null) => None,
    (Value::String(sig), Value::String(selector)) => {
      let f = Function::parse(sig).ok_or_else(|| ctx(format!("bad signature {sig}")))?;
      if &f.selector_hex() != selector {
        return Err(ctx(format!("selector {selector} is not {sig}")));
      }
      Some(f)
    }
    _ => return Err(ctx("signature and selector".into())),
  };
  let raw_args = o["args"].as_array().ok_or_else(|| ctx("args".into()))?;
  let inputs = function
    .as_ref()
    .map(|f| f.inputs.clone())
    .unwrap_or_default();
  if raw_args.len() != inputs.len() {
    return Err(ctx("one args entry per parameter".into()));
  }
  let mut names = Vec::new();
  for (a, ty) in raw_args.iter().zip(&inputs) {
    let a = obj(a)?;
    let name = arg_shape(a, ty).map_err(ctx)?;
    if names.iter().any(|(n, _): &(String, Type)| *n == name) {
      return Err(ctx(format!("argument name {name}")));
    }
    names.push((name, ty.clone()));
  }
  let mut args = Vec::new();
  for (a, (name, ty)) in raw_args.iter().zip(&names) {
    args.push(Arg {
      name: name.clone(),
      ty: ty.clone(),
      rule: arg_rule(&a["rule"], ty, &names).map_err(ctx)?,
      components: components(obj(a)?, ty).map_err(ctx)?,
    });
  }
  let value = obj(&o["value"])?;
  let (value_min, value_max) = if value.contains_key("maxPerUnit") {
    exact_keys(value, &["min", "maxPerUnit", "unitsArg"]).map_err(ctx)?;
    let units = text(value, "unitsArg")?;
    if !names
      .iter()
      .any(|(n, t)| n == units && matches!(t, Type::Uint(_)))
    {
      return Err(ctx(format!("unitsArg {units}")));
    }
    (
      wei(value.get("min")).map_err(ctx)?,
      MaxValue::PerUnit(wei(value.get("maxPerUnit")).map_err(ctx)?, units.to_owned()),
    )
  } else {
    exact_keys(value, &["min", "max"]).map_err(ctx)?;
    (
      wei(value.get("min")).map_err(ctx)?,
      MaxValue::Fixed(wei(value.get("max")).map_err(ctx)?),
    )
  };
  let risk = match &o["risk"] {
    Value::String(s) if s == "normal" => RiskRule::Normal,
    Value::String(s) if s == "high" => RiskRule::High,
    Value::String(s) if s == "transfer" => RiskRule::Transfer,
    Value::Object(r) => {
      exact_keys(r, &["highIf"]).map_err(ctx)?;
      let conditions = r["highIf"].as_array().ok_or_else(|| ctx("highIf".into()))?;
      let mut out = Vec::new();
      for c in conditions {
        let c = obj(c)?;
        if let Some(v) = c.get("valueAbove") {
          exact_keys(c, &["valueAbove"]).map_err(ctx)?;
          out.push(Condition::ValueAbove(wei(Some(v)).map_err(ctx)?));
          continue;
        }
        exact_keys(c, &["arg", "is"]).map_err(ctx)?;
        let name = text(c, "arg")?.to_owned();
        let ty = names
          .iter()
          .find(|(n, _)| *n == name)
          .map(|(_, t)| t.clone())
          .ok_or_else(|| ctx(format!("condition arg {name}")))?;
        // A condition on an array argument applies to its elements.
        let element = match &ty {
          Type::Array(inner) => inner.as_ref().clone(),
          t => t.clone(),
        };
        let rule = arg_rule(&c["is"], &element, &names).map_err(ctx)?;
        out.push(Condition::Arg(name, Box::new(rule)));
      }
      RiskRule::HighIf(out)
    }
    other => return Err(ctx(format!("risk {other}"))),
  };
  Ok(Rule {
    id,
    chain_id,
    to,
    function,
    args,
    value_min,
    value_max,
    risk,
  })
}

fn parse_table(table: &Value) -> Result<Vec<Rule>, String> {
  let o = obj(table)?;
  exact_keys(o, &["v", "rules"])?;
  if o["v"].as_u64() != Some(TABLE_VERSION) {
    return Err("version".into());
  }
  let rules = o["rules"]
    .as_array()
    .ok_or("rules")?
    .iter()
    .map(parse_rule)
    .collect::<Result<Vec<_>, _>>()?;
  // One rule per (chain, to, selector).
  for (i, a) in rules.iter().enumerate() {
    for b in &rules[i + 1..] {
      let key = |r: &Rule| (r.chain_id, r.to, r.function.as_ref().map(|f| f.selector));
      if key(a) == key(b) {
        return Err(format!("{} and {} overlap", a.id, b.id));
      }
    }
  }
  Ok(rules)
}

/// A parsed rule table (this module's own, or another table in the same
/// format, such as the SafeTx governance calls).
#[derive(Debug)]
pub struct RuleSet(Vec<Rule>);

impl RuleSet {
  /// Parses a `{v, rules}` table; an invalid table is an error.
  pub fn parse(table: &Value) -> Result<RuleSet, String> {
    parse_table(table).map(RuleSet)
  }

  /// Checks a transaction against this table.
  pub fn check(&'static self, tx: &Transaction) -> Result<Allowed, TxProblem> {
    check_in(&self.0, tx)
  }
}

fn rules() -> Result<&'static [Rule], &'static str> {
  static RULES: OnceLock<Result<Vec<Rule>, String>> = OnceLock::new();
  RULES
    .get_or_init(|| parse_table(&table()))
    .as_deref()
    .map_err(String::as_str)
}

/// Tests: the table parses (an invalid table refuses every transaction).
#[cfg(test)]
pub fn table_problem() -> Option<String> {
  rules().err().map(str::to_owned)
}

/// Tests: parse another table (the website's dump) the same way.
#[cfg(test)]
pub fn check_table(table: &Value) -> Result<usize, String> {
  parse_table(table).map(|r| r.len())
}

// ---------------------------------------------------------------------------
// Checking a transaction

/// An `eth_sendTransaction` request, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
  pub chain_id: u64,
  pub from: Address,
  pub to: Address,
  pub data: Vec<u8>,
  pub value: U256,
}

/// Why a transaction was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxProblem {
  /// No rule for this chain, contract and function.
  Unknown,
  /// A rule matched, but the calldata, an argument or the value broke it.
  RuleFailed,
}

/// An allowed transaction: the rule that allowed it and its risk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allowed {
  pub rule_id: &'static str,
  pub risk: Risk,
}

struct Ctx<'a> {
  from: &'a Address,
  args: &'a [Arg],
  values: &'a [abi::Value],
}

impl Ctx<'_> {
  /// Argument `name`; inside `each` (index `Some(i)`), an array argument's
  /// element `i`.
  fn get(&self, name: &str, index: Option<usize>) -> Option<&abi::Value> {
    let at = self.args.iter().position(|a| a.name == name)?;
    let value = self.values.get(at)?;
    match (value, index) {
      (abi::Value::Array(items), Some(i)) => items.get(i),
      (v, _) => Some(v),
    }
  }
}

fn literal_matches(lit: &Literal, value: &abi::Value, from: &Address) -> bool {
  match (lit, value) {
    (Literal::Address(a), abi::Value::Address(v)) => a == v,
    (Literal::From, abi::Value::Address(v)) => from == v,
    (Literal::Uint(a), abi::Value::Uint(v)) => a == v,
    (Literal::Bool(a), abi::Value::Bool(v)) => a == v,
    _ => false,
  }
}

fn length(value: &abi::Value) -> Option<usize> {
  match value {
    abi::Value::Array(items) => Some(items.len()),
    abi::Value::Bytes(b) | abi::Value::FixedBytes(b) => Some(b.len()),
    abi::Value::String(s) => Some(s.len()),
    _ => None,
  }
}

fn is_zero(value: &abi::Value) -> bool {
  match value {
    abi::Value::Address(a) => a == &[0u8; 20],
    abi::Value::Uint(v) => v.is_zero(),
    abi::Value::Bool(b) => !b,
    abi::Value::FixedBytes(b) => b.iter().all(|x| *x == 0),
    _ => false,
  }
}

fn holds(rule: &ArgRule, value: &abi::Value, ctx: &Ctx<'_>, index: Option<usize>) -> bool {
  let from = ctx.from;
  if let Some(lit) = &rule.equals {
    if !literal_matches(lit, value, from) {
      return false;
    }
  }
  if let Some(lit) = &rule.not_equal {
    if literal_matches(lit, value, from) {
      return false;
    }
  }
  if rule.not_zero && is_zero(value) {
    return false;
  }
  if let Some(set) = &rule.one_of {
    if !set.iter().any(|lit| literal_matches(lit, value, from)) {
      return false;
    }
  }
  if let Some(set) = &rule.none_of {
    if set.iter().any(|lit| literal_matches(lit, value, from)) {
      return false;
    }
  }
  let uint = match value {
    abi::Value::Uint(v) => Some(*v),
    _ => None,
  };
  if let Some(min) = rule.uint_min {
    if uint.is_none_or(|v| v < min) {
      return false;
    }
  }
  if let Some(max) = rule.uint_max {
    if uint.is_none_or(|v| v > max) {
      return false;
    }
  }
  if let Some(min) = rule.len_min {
    if length(value).is_none_or(|l| l < min) {
      return false;
    }
  }
  if let Some(max) = rule.len_max {
    if length(value).is_none_or(|l| l > max) {
      return false;
    }
  }
  if rule.readable_ascii {
    let ok = matches!(value, abi::Value::String(s)
      if (1..=128).contains(&s.len()) && s.bytes().all(|b| (0x20..=0x7e).contains(&b)));
    if !ok {
      return false;
    }
  }
  if rule.readable_text {
    let ok = matches!(value, abi::Value::String(s) if s.is_empty() || messages::is_readable(s));
    if !ok {
      return false;
    }
  }
  if rule.empty_bytes && !matches!(value, abi::Value::Bytes(b) if b.is_empty()) {
    return false;
  }
  for other in &rule.same_length {
    let other_len = ctx.get(other, None).and_then(length);
    if other_len.is_none() || other_len != length(value) {
      return false;
    }
  }
  if let Some(each) = &rule.each {
    let abi::Value::Array(items) = value else {
      return false;
    };
    if !items
      .iter()
      .enumerate()
      .all(|(i, item)| holds(each, item, ctx, Some(i)))
    {
      return false;
    }
  }
  if let Some((other, lit)) = &rule.zero_if {
    let Some(other_value) = ctx.get(other, index) else {
      return false;
    };
    if literal_matches(lit, other_value, from) && !is_zero(value) {
      return false;
    }
  }
  true
}

fn value_allowed(rule: &Rule, value: U256, ctx: &Ctx<'_>) -> bool {
  let max = match &rule.value_max {
    MaxValue::Fixed(max) => *max,
    MaxValue::PerUnit(per, units) => match ctx.get(units, None) {
      Some(abi::Value::Uint(n)) => per.checked_mul(*n).unwrap_or(U256::MAX),
      _ => return false,
    },
  };
  rule.value_min <= value && value <= max
}

/// An argument (or tuple field): its rule, then its fields' rules (of
/// every element, for a tuple array). Field rules name no other argument.
fn arg_holds(arg: &Arg, value: &abi::Value, ctx: &Ctx<'_>) -> bool {
  if !holds(&arg.rule, value, ctx, None) {
    return false;
  }
  if arg.components.is_empty() {
    return true;
  }
  let tuple_holds = |v: &abi::Value| match v {
    abi::Value::Tuple(fields) => {
      fields.len() == arg.components.len()
        && arg
          .components
          .iter()
          .zip(fields)
          .all(|(c, f)| arg_holds(c, f, ctx))
    }
    _ => false,
  };
  match (&arg.ty, value) {
    (Type::Array(_), abi::Value::Array(items)) => items.iter().all(tuple_holds),
    (Type::Tuple(_), v) => tuple_holds(v),
    _ => false,
  }
}

fn risk_of(rule: &Rule, value: U256, ctx: &Ctx<'_>) -> Risk {
  let conditions = match &rule.risk {
    RiskRule::Normal => return Risk::Normal,
    RiskRule::High => return Risk::High,
    RiskRule::Transfer => return Risk::Transfer,
    RiskRule::HighIf(c) => c,
  };
  let high = conditions.iter().any(|c| match c {
    Condition::ValueAbove(limit) => value > *limit,
    Condition::Arg(name, r) => match ctx.get(name, None) {
      Some(abi::Value::Array(items)) => items
        .iter()
        .enumerate()
        .any(|(i, item)| holds(r, item, ctx, Some(i))),
      Some(v) => holds(r, v, ctx, None),
      None => false,
    },
  });
  if high {
    Risk::High
  } else {
    Risk::Normal
  }
}

/// Checks a transaction against the table.
pub fn check(tx: &Transaction) -> Result<Allowed, TxProblem> {
  let Ok(rules) = rules() else {
    return Err(TxProblem::Unknown);
  };
  check_in(rules, tx)
}

fn check_in(rules: &'static [Rule], tx: &Transaction) -> Result<Allowed, TxProblem> {
  let rule = rules.iter().find(|r| {
    r.chain_id == tx.chain_id
      && r.to == tx.to
      && match &r.function {
        None => tx.data.is_empty(),
        Some(f) => tx.data.len() >= 4 && tx.data[..4] == f.selector,
      }
  });
  let Some(rule) = rule else {
    return Err(TxProblem::Unknown);
  };
  let values = match &rule.function {
    None => Vec::new(),
    Some(f) => f.decode(&tx.data).map_err(|_| TxProblem::RuleFailed)?,
  };
  let ctx = Ctx {
    from: &tx.from,
    args: &rule.args,
    values: &values,
  };
  let args_ok = rule
    .args
    .iter()
    .zip(&values)
    .all(|(a, v)| arg_holds(a, v, &ctx));
  if !args_ok || !value_allowed(rule, tx.value, &ctx) {
    return Err(TxProblem::RuleFailed);
  }
  Ok(Allowed {
    // The table is static, so its ids are too.
    rule_id: rule.id.as_str(),
    risk: risk_of(rule, tx.value, &ctx),
  })
}
