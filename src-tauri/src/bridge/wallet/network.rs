// OWNER: wallet-forwarding
//
// 6529 Network signatures (rc.5; SettlementRequest, BalanceTransfer,
// IdentityRemove, IdentityJoin, DelegationSet, DelegationRevoke,
// WavePolicyReplace and PolicyCancel from rc.6; SubmissionEdit,
// WavePauseSet, WavePauseRemove, DecisionArchive,
// GroupCreate, GroupReplace, ModerationDecide, WaveCreate,
// PtdhGrant, PtdhRevoke, PtdhEndSet and PtdhRate): the
// `eth_signTypedData_v4` requests in the 6529 Network domain that the host
// forwards, mirroring the website's `lib/desktop/wallet-network/` (table.ts,
// rules.ts, check.ts and the check*.ts files it calls) exactly.
//
// A request matches only with the domain `{name: "6529 Network", version:
// "1", salt: NETWORK_ID}` (the production network the bundled website is
// built for; never taken from the request), the exact types of an
// operation below, and these message rules:
// - the header is the connected wallet's own (keyType 1, keyId = its
//   address word, no authRef), principal zero only for IdentityCreate,
//   SettlementRequest and BalanceTransfer (either for delegations, proxy
//   revocations, expiry changes and ratings),
//   nonceLane <= 15 (and exactly the pinned lane for an operation in
//   OPERATION_LANES), a window of at most 24 hours, no ethRef, self-paid
//   (feeMode 0 or 3, no sponsor), maxFee <= 10 $fake6529, maxWork <=
//   6,000,000 RU and no tip;
// - each operation's body rules (handles, categories, CIDs, the session-key
//   grant's grantee, operations, budgets and lifetime; a settle's non-zero
//   decision, at least one entry, and its decision's settle lane; a
//   transfer's $fake6529 asset, identity recipient, no memo and amount cap;
//   a leave names the signing wallet; a join names another non-zero wallet;
//   a delegation's collection, use case, delegate, tokens, expiry and, for a
//   revoke, holder; a wave settings change at the wave's own scope: no
//   decision, no new controller, no submit or vote group, a zero decision
//   config and a raw sha2-256 document CID; the cancel of a waiting control
//   change is kind 4 with a non-zero proposal id; a decision's pause is a
//   new one with no end and reason OTHER that starts when the header
//   expires, a resume names one pause and its version, and an archive has
//   disposition ARCHIVE.
//   A group is public, with a
//   description, the wallets listed alone or one to three limits (TDH, REP,
//   NIC, in order) and at most 16 wallets listed and 16 left out; a group's
//   change names the group and keeps its controller; a disqualification
//   names one entry of a wave, a reason and no end; a new wave is a chat
//   wave with no controller named, groups that follow their latest version,
//   and a raw sha2-256 document CID. A proxy TDH request names
//   the holders, amounts, scope and expiry or identifies existing grants).
// Everything else in that domain (other transfers, a joining wallet's own
// signature, other cancels, a decision's scope, role and decision
// settings, a change of a pause) is refused, so the website shows "Continue
// in your browser". The browser page also checks the header window and a
// delegation's expiry against its clock, that a transfer's recipient is the
// identity the wallet belongs to, that a wave settings change matches the
// wave (open, version, groups) and what its new document changes, that a
// decision's pause, resume or archive would pass the 6529 Network (the
// signer manages the wave; the decision, its pauses and its next result),
// and asks the user to confirm a join; the host has no clock and no 6529
// Network data, and does none of these.
//
// `testdata/website-network.json` holds the website's canonical table and its
// SHA-256 (reported as `networkSignatures` in `capabilities()`);
// `testdata/website-network-vectors.json` the shared vectors. tests.rs checks
// both.

use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use super::crypto::{self, Address};
use super::transactions;

/// The 6529 Network's id (EIP-712 domain salt): the production network the
/// bundled website is built for. `packaging/windows/release-build.ps1`
/// refuses a web bundle whose `NEXT_PUBLIC_CHAIN_NETWORK_ID` differs.
pub const NETWORK_ID: &str = "0xf2da16732d8b1807cf341522824d9942be9c3d21def66ac1ee79610191c7dedf";
pub const DOMAIN_NAME: &str = "6529 Network";
pub const DOMAIN_VERSION: &str = "1";
const TABLE_VERSION: u64 = 1;

/// The operations forwarded (EIP-712 primary types with a header).
pub const OPERATIONS: [&str; 30] = [
  "IdentityCreate",
  "HandleClaim",
  "ProfileReplace",
  "RatingSet",
  "CapabilityGrant",
  "CapabilityRevoke",
  "VoteSet",
  "PollBallotSet",
  "SubmissionCreate",
  "SubmissionWithdraw",
  "SettlementRequest",
  "BalanceTransfer",
  "IdentityRemove",
  "IdentityJoin",
  "DelegationSet",
  "DelegationRevoke",
  "WavePolicyReplace",
  "PolicyCancel",
  "SubmissionEdit",
  "WavePauseSet",
  "WavePauseRemove",
  "DecisionArchive",
  "GroupCreate",
  "GroupReplace",
  "ModerationDecide",
  "WaveCreate",
  "PtdhGrant",
  "PtdhRevoke",
  "PtdhEndSet",
  "PtdhRate",
];
/// The operations signed with principal zero: creating an identity, a
/// settle, which the wallet sends for itself and pays from its own balance,
/// and a transfer, which moves the wallet's own $fake6529.
const PRINCIPAL_ZERO_OPERATIONS: [&str; 3] =
  ["IdentityCreate", "SettlementRequest", "BalanceTransfer"];
/// The operations signed with either: a delegation is the wallet's own
/// record (principal zero) or its identity's (principal p).
///
/// PROXY TDH PRINCIPALS (one rule per operation, to match against the
/// website's drafts): revocation, expiry and rating can name grants the identity
/// made or holds (principal p) or grants a wallet holds on its
/// own (principal zero). Only the holder can rate through a grant.
/// PtdhGrant is in neither list, so its principal is the granting identity,
/// never zero, as `ptdhGrantRequest` requires.
const PRINCIPAL_EITHER_OPERATIONS: [&str; 5] = [
  "DelegationSet",
  "DelegationRevoke",
  "PtdhRevoke",
  "PtdhEndSet",
  "PtdhRate",
];

/// The nonce lane each of these operations signs on: the lane the website
/// drafts it on, and no other (the website's `NETWORK_OPERATION_LANES`). A
/// transfer and a wallet leaving take lane 0, so neither takes the nonce of a
/// held join (lane 1), a settle (lanes 1 and 4 to 7) or a recovery, stop or
/// lock (lanes 8 to 15). A join takes lane 1, where the website holds it
/// while the other wallet signs. The cancel of a waiting control change
/// takes lane 0. Decisions, groups, disqualifications wave creation and proxy TDH
/// also use lane 0.
pub const OPERATION_LANES: [(&str, u64); 18] = [
  ("BalanceTransfer", 0),
  ("IdentityRemove", 0),
  ("IdentityJoin", 1),
  ("DelegationSet", 0),
  ("DelegationRevoke", 0),
  ("WavePolicyReplace", 0),
  ("PolicyCancel", 0),
  ("WavePauseSet", 0),
  ("WavePauseRemove", 0),
  ("DecisionArchive", 0),
  ("GroupCreate", 0),
  ("GroupReplace", 0),
  ("ModerationDecide", 0),
  ("WaveCreate", 0),
  ("PtdhGrant", 0),
  ("PtdhRevoke", 0),
  ("PtdhEndSet", 0),
  ("PtdhRate", 0),
];

/// The Delegation Center's collections on the 6529 Network (any collection,
/// The Memes, Meme Lab, 6529 Gradient), lower case; a new delegation names
/// one of them (the website's `NETWORK_DELEGATION`).
pub const DELEGATION_COLLECTIONS: [&str; 4] = [
  "0x8888888888888888888888888888888888888888",
  "0x33fd426905f149f8376e227d0c9d3340aad17af1",
  "0x4db52a61dc491e15a2f78f5ac001c14ffe3568cb",
  "0x0c58ef43ff3032005e472cb5709f8908acb00205",
];
/// Its use cases: 1 to 17, primary address 997, delegation management 998.
pub const DELEGATION_USE_CASES: [u64; 19] = [
  1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 997, 998,
];
/// The use cases the browser page warns about (all, minting, airdrops,
/// voting and governance, manage access, mint to address, primary address,
/// delegation management). The host only carries them in the table.
const DELEGATION_HIGH_IMPACT: [u64; 8] = [1, 2, 3, 4, 16, 17, 997, 998];
/// The latest expiry a new delegation may name, in seconds (the year 3000,
/// NFTDelegation's "never"); 0 never expires.
const DELEGATION_MAX_EXPIRY: u128 = 64_060_588_800;
/// A revoke may name use cases 1 to 998 (imported records).
const DELEGATION_MAX_REVOKE_USE_CASE: u128 = 998;

/// The nonce lanes a settle (SETTLEMENT_REQUEST) may sign on, indexed by
/// keccak256 of the decision id's 32 bytes mod 5. None is lane 0, which
/// carries money, or one of lanes 8 to 15, which from rule version 9 a wallet
/// with a policy keeps for its recoveries, stops and locks. Part of the
/// canonical table, so `networkSignatures` covers it.
pub const SETTLE_LANES: [u64; 5] = [1, 4, 5, 6, 7];
/// A later profile document's signature (no header).
pub const PROFILE_DOCUMENT: &str = "ProfileDocument";
const PROFILE_DOCUMENT_FIELDS: [(&str, &str); 3] = [
  ("principal", "bytes32"),
  ("version", "uint32"),
  ("docHash", "bytes32"),
];

/// Operation codes a session-key grant may list: PROFILE_REPLACE, VOTE_SET,
/// POLL_BALLOT_SET, RATING_SET.
pub const GRANT_OPS: [u64; 4] = [0x0102, 0x0606, 0x0608, 0x0701];

/// $fake6529, the token 6529 Network fees are paid in: `DerivedId(0, 1,
/// ASSET)` (chain spec P61 1.6, `ASSET_FAKE6529`). A session key's fee
/// budget must name it, so the amount the page shows as $fake6529 really is
/// in $fake6529.
pub const FEE_ASSET: &str = "0x805b35235135136ad5839eac3681ad25542413fad4eb1b6d19e9f491d047872e";

const UNIT: u128 = 1_000_000_000_000_000_000;
/// The most fee one signature allows: 10 $fake6529.
const MAX_FEE: u128 = 10 * UNIT;
/// The most work a transaction carries, in RU.
const MAX_WORK: u128 = 6_000_000;
/// The longest header window the chain takes.
const MAX_VALIDITY_MS: u128 = 86_400_000;
const MAX_NONCE_LANE: u128 = 15;
/// A session key's grant ends at most this long after its transaction.
const GRANT_LIFETIME_MS: u128 = 31 * 86_400_000;
/// A session key's fee budget: at most 100 $fake6529 (the website asks for
/// 400 times the grant's own fee, about 5 $fake6529 at the floor fees).
const GRANT_FEE_BUDGET: u128 = 100 * UNIT;
/// RATING_SET's own bound on REP and NIC budgets (2^59).
const GRANT_RATING_BUDGET: u128 = 1 << 59;
/// The most $fake6529 one transfer moves: 10,000. A cap on what one
/// signature can move; the browser page also checks that the identity it
/// goes to is the one the wallet belongs to.
const TRANSFER_CAP: u128 = 10_000 * UNIT;
/// BALANCE_TRANSFER's recipient kind 1, PRINCIPAL (an identity).
const RECIPIENT_PRINCIPAL: u128 = 1;

/// The fee drip message (messages.rs), followed by the wallet's lower-case
/// address.
pub const DRIP_PREFIX: &str =
  "Send $fake6529 for fees to this wallet on the 6529 chain.\n\nWallet: ";

const HEADER: [(&str, &str); 16] = [
  ("ruleVersion", "uint32"),
  ("principal", "bytes32"),
  ("keyType", "uint8"),
  ("keyId", "bytes32"),
  ("authRef", "bytes32"),
  ("nonceLane", "uint32"),
  ("nonce", "uint64"),
  ("notBefore", "uint64"),
  ("expiresAt", "uint64"),
  ("ethRefNumber", "uint64"),
  ("ethRefHash", "bytes32"),
  ("feeMode", "uint8"),
  ("sponsorRef", "bytes32"),
  ("maxFee", "uint128"),
  ("maxWork", "uint64"),
  ("tipPerRU", "uint128"),
];

/// Each operation's body, as the website pins it (`typedDataTypes.ts`).
fn body_fields(operation: &str) -> Option<&'static [(&'static str, &'static str)]> {
  Some(match operation {
    "IdentityCreate" => &[
      ("legacyId", "bytes16"),
      ("handle", "string"),
      ("profileDocCid", "bytes"),
    ],
    "ProfileReplace" => &[("expectedVersion", "uint32"), ("docCid", "bytes")],
    "HandleClaim" => &[("handle", "string"), ("expectedCurrent", "string")],
    "RatingSet" => &[
      ("matter", "uint8"),
      ("targetKind", "uint8"),
      ("target", "bytes32"),
      ("category", "bytes32"),
      ("categoryName", "string"),
      ("value", "int64"),
      ("priorVersion", "uint64"),
    ],
    "CapabilityGrant" => &[
      ("granteeKind", "uint8"),
      ("grantee", "bytes32"),
      ("granteeKeyType", "uint8"),
      ("granteePublicKey", "bytes"),
      ("ops", "uint16[]"),
      ("flags", "uint16"),
      ("scopes", "Scope[]"),
      ("budgets", "BudgetLimit[]"),
      ("notBefore", "uint64"),
      ("expiresAt", "uint64"),
      ("acceptMode", "uint8"),
    ],
    "CapabilityRevoke" => &[
      ("grantId", "bytes32"),
      ("expectedVersion", "uint32"),
      ("p2pSeqCutoff", "uint64"),
    ],
    "VoteSet" => &[
      ("decisionId", "bytes32"),
      ("expectedConfigVersion", "uint32"),
      ("entryId", "bytes32"),
      ("amount", "int64"),
      ("priorVoteVersion", "uint64"),
      ("budgetScope", "uint8"),
    ],
    "PollBallotSet" => &[
      ("pollId", "bytes32"),
      ("selection", "uint32"),
      ("priorVersion", "uint32"),
      ("wallet", "address"),
    ],
    "SubmissionCreate" => &[
      ("decisionId", "bytes32"),
      ("expectedConfigVersion", "uint32"),
      ("manifestHash", "bytes32"),
      ("contentCid", "bytes"),
    ],
    "SubmissionWithdraw" => &[("entryId", "bytes32"), ("expectedVersion", "uint32")],
    "SubmissionEdit" => &[
      ("entryId", "bytes32"),
      ("expectedVersion", "uint32"),
      ("manifestHash", "bytes32"),
      ("contentCid", "bytes"),
    ],
    "SettlementRequest" => &[
      ("decisionId", "bytes32"),
      ("occurrence", "uint32"),
      ("maxEntries", "uint16"),
    ],
    "IdentityRemove" => &[("wallet", "address")],
    "IdentityJoin" => &[("wallet", "address")],
    "DelegationSet" => &[
      ("collection", "address"),
      ("delegate", "address"),
      ("useCase", "uint16"),
      ("allTokens", "uint8"),
      ("tokenId", "bytes32"),
      ("expiry", "uint64"),
    ],
    "DelegationRevoke" => &[
      ("scope", "uint8"),
      ("holder", "bytes32"),
      ("collection", "address"),
      ("delegate", "address"),
      ("useCase", "uint16"),
      ("allTokens", "uint8"),
      ("tokenId", "bytes32"),
    ],
    "BalanceTransfer" => &[
      ("assetId", "bytes32"),
      ("amount", "uint128"),
      ("recipientKind", "uint8"),
      ("recipient", "bytes32"),
      ("memo", "bytes32"),
    ],
    "WavePolicyReplace" => &[
      ("waveId", "bytes32"),
      ("expectedVersion", "uint32"),
      ("decisionId", "bytes32"),
      ("expectedConfigVersion", "uint32"),
      ("newController", "bytes32"),
      ("readGroup", "GroupRef"),
      ("postGroup", "GroupRef"),
      ("adminGroup", "GroupRef"),
      ("submitGroup", "GroupRef"),
      ("voteGroup", "GroupRef"),
      ("metadataCid", "bytes"),
      ("decision", "DecisionConfig"),
    ],
    "PolicyCancel" => &[("kind", "uint8"), ("proposalId", "bytes32")],
    "WavePauseSet" => &[
      ("decisionId", "bytes32"),
      ("expectedConfigVersion", "uint32"),
      ("pauseId", "uint32"),
      ("expectedPauseVersion", "uint32"),
      ("start", "uint64"),
      ("end", "uint64"),
      ("reason", "uint16"),
    ],
    "WavePauseRemove" => &[
      ("decisionId", "bytes32"),
      ("pauseId", "uint32"),
      ("expectedPauseVersion", "uint32"),
    ],
    "DecisionArchive" => &[
      ("decisionId", "bytes32"),
      ("expectedConfigVersion", "uint32"),
      ("disposition", "uint8"),
    ],
    "GroupCreate" => &[
      ("controller", "bytes32"),
      ("visibility", "uint8"),
      ("defHash", "bytes32"),
      ("predicateMode", "uint8"),
      ("clauses", "Clause[]"),
      ("includes", "Member[]"),
      ("excludes", "Member[]"),
    ],
    "GroupReplace" => &[
      ("groupId", "bytes32"),
      ("expectedVersion", "uint32"),
      ("newController", "bytes32"),
      ("defHash", "bytes32"),
      ("predicateMode", "uint8"),
      ("clauses", "Clause[]"),
      ("includes", "Member[]"),
      ("excludes", "Member[]"),
    ],
    "ModerationDecide" => &[
      ("waveId", "bytes32"),
      ("policyVersion", "uint32"),
      ("action", "uint8"),
      ("subjects", "SubjectRef[]"),
      ("reasonHash", "bytes32"),
      ("until", "uint64"),
    ],
    "WaveCreate" => &[
      ("waveType", "uint8"),
      ("controller", "bytes32"),
      ("readGroup", "GroupRef"),
      ("postGroup", "GroupRef"),
      ("adminGroup", "GroupRef"),
      ("metadataCid", "bytes"),
    ],
    "PtdhGrant" => &[
      ("scope", "GrantScope"),
      ("endDay", "uint32"),
      ("grantees", "PtdhGrantee[]"),
      ("amounts", "uint64[]"),
    ],
    "PtdhRevoke" => &[("grantIds", "bytes32[]")],
    "PtdhEndSet" => &[("grantId", "bytes32"), ("endDay", "uint32")],
    "PtdhRate" => &[
      ("matter", "uint8"),
      ("targetKind", "uint8"),
      ("target", "bytes32"),
      ("category", "bytes32"),
      ("categoryName", "string"),
      ("value", "int64"),
      ("priorVersion", "uint64"),
      ("grantId", "bytes32"),
    ],
    _ => return None,
  })
}

/// DecisionConfig's fields (rule version 7's 25), as the website pins them.
const DECISION_CONFIG: [(&str, &str); 25] = [
  ("kind", "uint8"),
  ("creditSource", "uint8"),
  ("creditParam", "bytes32"),
  ("creditor", "bytes32"),
  ("creditScope", "uint8"),
  ("creditMode", "uint8"),
  ("minVote", "int64"),
  ("maxVote", "int64"),
  ("perEntryCap", "uint64"),
  ("participationStart", "uint64"),
  ("participationEnd", "uint64"),
  ("votingStart", "uint64"),
  ("votingEnd", "uint64"),
  ("firstResult", "uint64"),
  ("gaps", "uint64[]"),
  ("rolling", "bool"),
  ("scheduleEnd", "uint64"),
  ("timeLock", "uint64"),
  ("winnersPerResult", "uint8"),
  ("maxEntriesPerAuthor", "uint8"),
  ("outcomeTemplateHash", "bytes32"),
  ("ballots", "uint8"),
  ("threshold", "int64"),
  ("holdMs", "uint64"),
  ("maxWinners", "uint32"),
];

/// GrantScope's fields: flags and four id lists (what a proxy TDH grant
/// covers).
const GRANT_SCOPE: [(&str, &str); 5] = [
  ("flags", "uint8"),
  ("categories", "bytes32[]"),
  ("repWaves", "bytes32[]"),
  ("waves", "bytes32[]"),
  ("decisions", "bytes32[]"),
];

/// Structs a body refers to.
fn nested_fields(name: &str) -> Option<&'static [(&'static str, &'static str)]> {
  Some(match name {
    "Scope" => &[("objectKind", "uint16"), ("objectId", "bytes32")],
    "BudgetLimit" => &[
      ("kind", "uint8"),
      ("assetId", "bytes32"),
      ("limit", "uint128"),
    ],
    "GroupRef" => &[("groupId", "bytes32"), ("version", "uint32")],
    "DecisionConfig" => &DECISION_CONFIG,
    "Clause" => &[
      ("metric", "uint8"),
      ("category", "bytes32"),
      ("rater", "bytes32"),
      ("min", "int64"),
      ("max", "int64"),
    ],
    "Member" => &[("kind", "uint8"), ("value", "bytes32")],
    "SubjectRef" => &[("subjectId", "bytes32"), ("version", "uint32")],
    "GrantScope" => &GRANT_SCOPE,
    "PtdhGrantee" => &[("kind", "uint8"), ("id", "bytes32")],
    _ => return None,
  })
}

fn fields(list: &[(&str, &str)]) -> Value {
  Value::Array(
    list
      .iter()
      .map(|(name, ty)| json!({ "name": name, "type": ty }))
      .collect(),
  )
}

/// The exact types (without `EIP712Domain`) a forwarded operation is signed
/// with, or `None` for one not on the list (the website's
/// `networkOperationTypes`).
pub fn types(primary_type: &str) -> Option<Value> {
  if primary_type == PROFILE_DOCUMENT {
    return Some(json!({ PROFILE_DOCUMENT: fields(&PROFILE_DOCUMENT_FIELDS) }));
  }
  if !OPERATIONS.contains(&primary_type) {
    return None;
  }
  let body = body_fields(primary_type)?;
  let body_name = format!("{primary_type}Body");
  let mut types = Map::new();
  types.insert(
    primary_type.to_owned(),
    json!([
      { "name": "header", "type": "TxHeader" },
      { "name": "body", "type": body_name },
    ]),
  );
  types.insert("TxHeader".to_owned(), fields(&HEADER));
  types.insert(body_name, fields(body));
  for (_, ty) in body {
    let base = ty.trim_end_matches("[]");
    if let Some(nested) = nested_fields(base) {
      types.insert(base.to_owned(), fields(nested));
    }
  }
  Some(Value::Object(types))
}

/// The domain a 6529 Network request must have, exactly.
pub fn domain() -> Value {
  json!({ "name": DOMAIN_NAME, "version": DOMAIN_VERSION, "salt": NETWORK_ID })
}

/// The table in the website's form (`networkTable()`).
pub fn table() -> Value {
  let mut operations = Map::new();
  for name in OPERATIONS.iter().copied().chain([PROFILE_DOCUMENT]) {
    if let Some(types) = types(name) {
      operations.insert(name.to_owned(), types);
    }
  }
  json!({
    "v": TABLE_VERSION,
    "domain": domain(),
    "operations": operations,
    "grantOps": GRANT_OPS,
    "limits": {
      "maxFee": MAX_FEE.to_string(),
      "maxWork": MAX_WORK.to_string(),
      "maxValidityMs": MAX_VALIDITY_MS.to_string(),
      "maxNonceLane": MAX_NONCE_LANE.to_string(),
      "grantLifetimeMs": GRANT_LIFETIME_MS.to_string(),
      "grantFeeBudget": GRANT_FEE_BUDGET.to_string(),
      "grantRatingBudget": GRANT_RATING_BUDGET.to_string(),
      "transferCap": TRANSFER_CAP.to_string(),
    },
    "drip": DRIP_PREFIX,
    "feeAsset": FEE_ASSET,
    "settleLanes": SETTLE_LANES,
    "delegation": {
      "collections": DELEGATION_COLLECTIONS,
      "useCases": DELEGATION_USE_CASES,
      "highImpactUseCases": DELEGATION_HIGH_IMPACT,
      "maxExpiry": DELEGATION_MAX_EXPIRY.to_string(),
      "maxRevokeUseCase": DELEGATION_MAX_REVOKE_USE_CASE as u64,
    },
    "opLanes": OPERATION_LANES
      .iter()
      .map(|(name, lane)| ((*name).to_owned(), json!(lane)))
      .collect::<Map<String, Value>>(),
  })
}

/// The lane `operation` must sign on, when it has a pinned one.
pub fn operation_lane(operation: &str) -> Option<u64> {
  OPERATION_LANES
    .iter()
    .find(|(name, _)| *name == operation)
    .map(|(_, lane)| *lane)
}

/// `networkSignatures` for `capabilities()`: lower-case hex SHA-256 of the
/// canonical table.
pub fn network_hash() -> &'static str {
  static HASH: OnceLock<String> = OnceLock::new();
  HASH.get_or_init(|| {
    crypto::hex(&crypto::sha256(
      transactions::canonical_json(&table()).as_bytes(),
    ))
  })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkProblem {
  /// The header's key is not the request's wallet.
  WrongWallet,
  /// A header or body rule fails.
  Rule,
}

type Checked<T> = Result<T, NetworkProblem>;
const RULE: NetworkProblem = NetworkProblem::Rule;

fn ensure(ok: bool) -> Checked<()> {
  if ok {
    Ok(())
  } else {
    Err(RULE)
  }
}

const MAX_SAFE_INTEGER: i128 = 9_007_199_254_740_991;

/// A JSON number that is a safe integer (`Number.isSafeInteger`).
fn safe_number(value: &Value) -> Option<i128> {
  let n = value.as_number()?;
  let v = if let Some(i) = n.as_i64() {
    i128::from(i)
  } else if let Some(u) = n.as_u64() {
    i128::from(u)
  } else {
    let f = n.as_f64()?;
    if !f.is_finite() || f.fract() != 0.0 || f.abs() > MAX_SAFE_INTEGER as f64 {
      return None;
    }
    f as i128
  };
  (v.abs() <= MAX_SAFE_INTEGER).then_some(v)
}

/// `^(0|[1-9]\d*)$` (and with `signed`, an optional `-` before a non-zero).
fn decimal(text: &str, signed: bool) -> Option<i128> {
  let digits = match text.strip_prefix('-') {
    Some(rest) if signed && rest != "0" && !rest.starts_with('0') => rest,
    Some(_) => return None,
    None => text,
  };
  let b = digits.as_bytes();
  if b.is_empty()
    || (b[0] == b'0' && b.len() > 1)
    || !b.iter().all(u8::is_ascii_digit)
    || b.len() > 39
  {
    return None;
  }
  let magnitude: u128 = digits.parse().ok()?;
  let magnitude = i128::try_from(magnitude).ok()?;
  Some(if text.starts_with('-') {
    -magnitude
  } else {
    magnitude
  })
}

/// An unsigned integer below 2^bits: a safe JSON number or a canonical
/// decimal string.
fn uint(value: Option<&Value>, bits: u32) -> Checked<u128> {
  let parsed = match value.ok_or(RULE)? {
    Value::String(s) => decimal(s, false),
    other => safe_number(other),
  }
  .ok_or(RULE)?;
  let parsed = u128::try_from(parsed).map_err(|_| RULE)?;
  if bits < 128 && parsed >= 1u128 << bits {
    return Err(RULE);
  }
  Ok(parsed)
}

const INT64_MAX: i128 = (1 << 63) - 1;

/// An int64 within +-(2^63 - 1).
fn int64(value: Option<&Value>) -> Checked<i128> {
  let parsed = match value.ok_or(RULE)? {
    Value::String(s) => decimal(s, true),
    other => safe_number(other),
  }
  .ok_or(RULE)?;
  ensure((-INT64_MAX..=INT64_MAX).contains(&parsed))?;
  Ok(parsed)
}

/// `0x` and whole bytes (any case).
fn bytes(value: Option<&Value>) -> Checked<Vec<u8>> {
  value
    .and_then(Value::as_str)
    .and_then(crypto::parse_hex_bytes)
    .ok_or(RULE)
}

fn fixed<const N: usize>(value: Option<&Value>) -> Checked<[u8; N]> {
  bytes(value)?.try_into().map_err(|_| RULE)
}

fn word(value: Option<&Value>) -> Checked<[u8; 32]> {
  fixed::<32>(value)
}

fn text(value: Option<&Value>) -> Checked<&str> {
  value.and_then(Value::as_str).ok_or(RULE)
}

fn is_zero(bytes: &[u8]) -> bool {
  bytes.iter().all(|b| *b == 0)
}

/// The struct's own keys are exactly `names`.
fn exact<'a>(value: Option<&'a Value>, names: &[&str]) -> Checked<&'a Map<String, Value>> {
  exact_map(value.and_then(Value::as_object).ok_or(RULE)?, names)
}

fn exact_map<'a>(map: &'a Map<String, Value>, names: &[&str]) -> Checked<&'a Map<String, Value>> {
  ensure(map.len() == names.len() && names.iter().all(|n| map.contains_key(*n)))?;
  Ok(map)
}

fn list(value: Option<&Value>) -> Checked<&Vec<Value>> {
  value.and_then(Value::as_array).ok_or(RULE)
}

/// `isPhase1Cid`: a binary CIDv1 with a one- or two-byte codec varint and a
/// sha2-256 multihash (36 or 37 bytes). A two-byte varint is minimal: its
/// second byte isn't zero, as the chain's `ids::is_cid` requires (0x0111
/// BAD_CID).
fn is_cid(raw: &[u8]) -> bool {
  let n = raw.len();
  if (n != 36 && n != 37) || raw[0] != 0x01 || raw[n - 34] != 0x12 || raw[n - 33] != 0x20 {
    return false;
  }
  if n == 36 {
    raw[1] & 0x80 == 0
  } else {
    raw[1] & 0x80 != 0 && raw[2] & 0x80 == 0 && raw[2] != 0
  }
}

/// `isHandle`: `^[a-z0-9_]{3,15}$`.
fn is_handle(value: &str) -> bool {
  (3..=15).contains(&value.len())
    && value
      .bytes()
      .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// `isRepCategoryName`: 1-100 ASCII letters, digits, space and `& ' . - _`,
/// starting with a letter or digit, no trailing or doubled space.
fn is_category_name(value: &str) -> bool {
  let b = value.as_bytes();
  !b.is_empty()
    && b.len() <= 100
    && b[0].is_ascii_alphanumeric()
    && !value.ends_with(' ')
    && !value.contains("  ")
    && b
      .iter()
      .all(|c| c.is_ascii_alphanumeric() || b" &'.-_".contains(c))
}

/// `H(name, fields)` over 32-byte words: keccak256(keccak256(name) || fields).
fn tagged_hash(name: &str, words: &[[u8; 32]]) -> [u8; 32] {
  let mut data = crypto::keccak256(name.as_bytes()).to_vec();
  for word in words {
    data.extend_from_slice(word);
  }
  crypto::keccak256(&data)
}

/// `repCategoryId(name)`.
fn category_id(name: &str) -> [u8; 32] {
  tagged_hash(
    "6529.RepCategory.v1",
    &[crypto::keccak256(name.to_ascii_lowercase().as_bytes())],
  )
}

/// `publicKeyId(keyType, publicKey)`.
fn public_key_id(key_type: u8, public_key: &[u8]) -> [u8; 32] {
  let mut kind = [0u8; 32];
  kind[31] = key_type;
  tagged_hash("6529.KeyId.v1", &[kind, crypto::keccak256(public_key)])
}

/// The nonce lane a settle of `decision` signs on (the website's
/// `networkSettleLane`): `SETTLE_LANES[keccak256(decision) mod 5]`, the hash
/// read as a big-endian unsigned integer.
pub fn settle_lane(decision: &[u8; 32]) -> u64 {
  let modulus = SETTLE_LANES.len() as u32;
  let rest = crypto::keccak256(decision)
    .iter()
    .fold(0u32, |rest, byte| (rest * 256 + u32::from(*byte)) % modulus);
  SETTLE_LANES[rest as usize]
}

fn address_word(address: &Address) -> [u8; 32] {
  let mut word = [0u8; 32];
  word[12..].copy_from_slice(address);
  word
}

struct Header {
  rule_version: u128,
  principal: [u8; 32],
  nonce_lane: u128,
  not_before: u128,
  expires_at: u128,
}

/// The header a wallet signs for itself (`readHeader`, without a clock).
/// `principal_zero`: Some(true) the principal must be zero, Some(false) it
/// must not, None either (a delegation).
fn read_header(
  header: &Map<String, Value>,
  wallet: &Address,
  principal_zero: Option<bool>,
) -> Checked<Header> {
  let get = |k: &str| header.get(k);
  let rule_version = uint(get("ruleVersion"), 32)?;
  let principal = word(get("principal"))?;
  let not_before = uint(get("notBefore"), 64)?;
  let expires_at = uint(get("expiresAt"), 64)?;
  let nonce_lane = uint(get("nonceLane"), 32)?;
  uint(get("nonce"), 64)?;
  let fee_mode = uint(get("feeMode"), 8)?;
  ensure(
    principal_zero.is_none_or(|zero| is_zero(&principal) == zero)
      && uint(get("keyType"), 8)? == 1
      && word(get("keyId"))? == address_word(wallet)
      && is_zero(&word(get("authRef"))?)
      && nonce_lane <= MAX_NONCE_LANE
      && not_before < expires_at
      && expires_at - not_before <= MAX_VALIDITY_MS
      && uint(get("ethRefNumber"), 64)? == 0
      && is_zero(&word(get("ethRefHash"))?)
      && (fee_mode == 0 || fee_mode == 3)
      && is_zero(&word(get("sponsorRef"))?)
      && uint(get("maxFee"), 128)? <= MAX_FEE
      && uint(get("maxWork"), 64)? <= MAX_WORK
      && uint(get("tipPerRU"), 128)? == 0,
  )?;
  Ok(Header {
    rule_version,
    principal,
    nonce_lane,
    not_before,
    expires_at,
  })
}

fn identity_create(body: &Map<String, Value>) -> Checked<()> {
  let handle = text(body.get("handle"))?;
  let doc = bytes(body.get("profileDocCid"))?;
  ensure(
    is_zero(&fixed::<16>(body.get("legacyId"))?)
      && (handle.is_empty() || is_handle(handle))
      && (doc.is_empty() || is_cid(&doc)),
  )
}

fn claim_name(value: &str, rule_version: u128) -> bool {
  is_handle(value)
    || (rule_version >= 21
      && value
        .strip_prefix("t-")
        .is_some_and(|suffix| (8..=13).contains(&suffix.len()) && is_handle(suffix)))
}

fn handle_claim(body: &Map<String, Value>, rule_version: u128) -> Checked<()> {
  let handle = text(body.get("handle"))?;
  let current = text(body.get("expectedCurrent"))?;
  ensure(
    claim_name(handle, rule_version) && (current.is_empty() || claim_name(current, rule_version)),
  )
}

fn profile_replace(body: &Map<String, Value>) -> Checked<()> {
  uint(body.get("expectedVersion"), 32)?;
  ensure(is_cid(&bytes(body.get("docCid"))?))
}

fn rating_set(body: &Map<String, Value>, principal: &[u8; 32]) -> Checked<()> {
  let matter = uint(body.get("matter"), 8)?;
  let target_kind = uint(body.get("targetKind"), 8)?;
  let target = word(body.get("target"))?;
  let category = word(body.get("category"))?;
  let name = text(body.get("categoryName"))?;
  int64(body.get("value"))?;
  uint(body.get("priorVersion"), 64)?;
  ensure(!is_zero(&target) && (target_kind == 2 || (target_kind == 1 && &target != principal)))?;
  match matter {
    // NIC: identities only, no category.
    2 => ensure(target_kind == 1 && is_zero(&category) && name.is_empty()),
    // REP: a named category with its id, or 6529.io's uncategorised wave REP.
    1 => ensure(
      (target_kind == 2 && name.is_empty() && is_zero(&category))
        || (is_category_name(name) && category_id(name) == category),
    ),
    _ => Err(RULE),
  }
}

fn capability_grant(body: &Map<String, Value>, header: &Header) -> Checked<()> {
  let grantee = word(body.get("grantee"))?;
  let public_key = bytes(body.get("granteePublicKey"))?;
  let ops = list(body.get("ops"))?
    .iter()
    .map(|op| uint(Some(op), 16))
    .collect::<Checked<Vec<u128>>>()?;
  let scopes = list(body.get("scopes"))?;
  let budgets = list(body.get("budgets"))?
    .iter()
    .map(|entry| {
      let budget = exact(Some(entry), &["kind", "assetId", "limit"])?;
      Ok((
        uint(budget.get("kind"), 8)?,
        word(budget.get("assetId"))?,
        uint(budget.get("limit"), 128)?,
      ))
    })
    .collect::<Checked<Vec<_>>>()?;
  let expires_at = uint(body.get("expiresAt"), 64)?;
  // Exactly REP and NIC (no asset, up to RATING_SET's bound) and FEE (an
  // asset, up to the cap), in that order.
  const KINDS: [u128; 3] = [1, 2, 4];
  let budgets_ok = budgets.len() == KINDS.len()
    && budgets
      .iter()
      .zip(KINDS)
      .all(|((kind, asset, limit), want)| {
        *kind == want
          && *limit > 0
          && if want == 4 {
            format!("0x{}", crypto::hex(asset)) == FEE_ASSET && *limit <= GRANT_FEE_BUDGET
          } else {
            is_zero(asset) && *limit <= GRANT_RATING_BUDGET
          }
      });
  ensure(
    uint(body.get("granteeKind"), 8)? == 1
      && uint(body.get("granteeKeyType"), 8)? == 2
      && public_key.len() == 32
      && public_key_id(2, &public_key) == grantee
      && !ops.is_empty()
      && ops.windows(2).all(|w| w[0] < w[1])
      && ops
        .iter()
        .all(|op| GRANT_OPS.iter().any(|g| u128::from(*g) == *op))
      && uint(body.get("flags"), 16)? == 0
      && scopes.is_empty()
      && budgets_ok
      && uint(body.get("notBefore"), 64)? == 0
      && uint(body.get("acceptMode"), 8)? == 1
      && expires_at > header.not_before
      && expires_at <= header.expires_at + GRANT_LIFETIME_MS,
  )
}

fn capability_revoke(body: &Map<String, Value>) -> Checked<()> {
  word(body.get("grantId"))?;
  uint(body.get("expectedVersion"), 32)?;
  ensure(uint(body.get("p2pSeqCutoff"), 64)? == 0)
}

fn vote_set(body: &Map<String, Value>) -> Checked<()> {
  word(body.get("decisionId"))?;
  word(body.get("entryId"))?;
  int64(body.get("amount"))?;
  uint(body.get("priorVoteVersion"), 64)?;
  let scope = uint(body.get("budgetScope"), 8)?;
  ensure(uint(body.get("expectedConfigVersion"), 32)? >= 1 && (scope == 1 || scope == 2))
}

fn poll_ballot_set(body: &Map<String, Value>) -> Checked<()> {
  word(body.get("pollId"))?;
  let selection = uint(body.get("selection"), 32)?;
  uint(body.get("priorVersion"), 32)?;
  let wallet = text(body.get("wallet"))?;
  ensure(
    selection != 0
      && wallet.len() == 42
      && wallet.starts_with("0x")
      && wallet[2..].bytes().all(|b| b.is_ascii_hexdigit()),
  )
}

fn submission_create(body: &Map<String, Value>) -> Checked<()> {
  word(body.get("decisionId"))?;
  let manifest = word(body.get("manifestHash"))?;
  let cid = bytes(body.get("contentCid"))?;
  ensure(uint(body.get("expectedConfigVersion"), 32)? >= 1 && !is_zero(&manifest) && is_cid(&cid))
}

fn submission_withdraw(body: &Map<String, Value>) -> Checked<()> {
  word(body.get("entryId"))?;
  ensure(uint(body.get("expectedVersion"), 32)? >= 1)
}

/// SUBMISSION_EDIT (0x060C, rule version 17): the entry's author replaces
/// its content (the website's `submissionEdit`). Fields 1 and 2 are
/// SUBMISSION_WITHDRAW's, 3 and 4 SUBMISSION_CREATE's: a non-zero entry, a
/// version of 1 or more, a non-zero manifest and a CID. The chain checks the
/// author, the entry's status and the 15 minutes.
fn submission_edit(body: &Map<String, Value>) -> Checked<()> {
  let entry = word(body.get("entryId"))?;
  let version = uint(body.get("expectedVersion"), 32)?;
  let manifest = word(body.get("manifestHash"))?;
  let cid = bytes(body.get("contentCid"))?;
  ensure(!is_zero(&entry) && version >= 1 && !is_zero(&manifest) && is_cid(&cid))
}

/// SETTLEMENT_REQUEST (0x0609): a non-zero decision, at least one entry
/// (the chain's step 6), signed on the decision's settle lane.
fn settlement_request(body: &Map<String, Value>, header: &Header) -> Checked<()> {
  let decision = word(body.get("decisionId"))?;
  uint(body.get("occurrence"), 32)?;
  let entries = uint(body.get("maxEntries"), 16)?;
  ensure(
    !is_zero(&decision) && entries >= 1 && header.nonce_lane == u128::from(settle_lane(&decision)),
  )
}

/// BALANCE_TRANSFER (0x0901) as the website writes it (`fundIdentity`):
/// $fake6529 from the wallet's own account to an identity (recipient kind
/// PRINCIPAL, non-zero), no memo, at least one base unit and at most
/// TRANSFER_CAP. Never another asset or an address recipient.
fn balance_transfer(body: &Map<String, Value>) -> Checked<()> {
  let asset = word(body.get("assetId"))?;
  let amount = uint(body.get("amount"), 128)?;
  let recipient_kind = uint(body.get("recipientKind"), 8)?;
  let recipient = word(body.get("recipient"))?;
  let memo = word(body.get("memo"))?;
  ensure(
    format!("0x{}", crypto::hex(&asset)) == FEE_ASSET
      && recipient_kind == RECIPIENT_PRINCIPAL
      && !is_zero(&recipient)
      && is_zero(&memo)
      && (1..=TRANSFER_CAP).contains(&amount),
  )
}

/// An `address` field as the website reads it: `0x` and 40 hex digits, any
/// case.
fn address_field(value: Option<&Value>) -> Checked<Address> {
  crypto::parse_address(text(value)?).ok_or(RULE)
}

/// IDENTITY_REMOVE (0x0110) as the website writes it ("Leave this
/// identity"): the signing wallet takes itself out of its identity. Never
/// another wallet: the website removes only the signing wallet, so a
/// forwarded signature never takes another wallet out (the 6529 Network
/// itself may let a wallet propose removing another one).
fn identity_remove(body: &Map<String, Value>, wallet: &Address) -> Checked<()> {
  ensure(&address_field(body.get("wallet"))? == wallet)
}

/// IDENTITY_JOIN (0x010F), the first of its two signatures, as the website
/// writes it (`draftJoin`): the identity's own wallet (the header's key, as
/// for every operation) asks for another, non-zero wallet to join. The
/// joining wallet's own signature names the identity's wallet in the header,
/// so it is `wrong-wallet` here and signs on 6529.io instead.
fn identity_join(body: &Map<String, Value>, wallet: &Address) -> Checked<()> {
  let joining = address_field(body.get("wallet"))?;
  ensure(joining != [0u8; 20] && &joining != wallet)
}

/// POLICY_CANCEL's kind for a waiting control change (the validator's
/// CANCEL_CONTROL): a control change that the identity control rule holds
/// (7 days today) because it was proposed, while the identity had no
/// signing rules, without more than half of its long-standing wallets: a
/// wallet join, the removal of another wallet, or the identity's first
/// signing rules. Kinds 1 to 3 cancel signing-rule changes, recoveries and
/// shared-account proposals, which the website does not forward.
const POLICY_CANCEL_CONTROL: u128 = 4;

/// POLICY_CANCEL (0x010B) kind 4 as the website drafts it for a waiting
/// control change. With no signing rules in force any one long-standing
/// wallet may cancel it; once signing rules are in force, they decide who
/// must sign. Never kinds 1 to 3, so a page cannot get a signing-rule
/// change, a recovery or a shared-account proposal cancelled through the
/// host. The host checks only the request's shape (kind 4, a non-zero id, a
/// non-zero principal, the wallet's own key, lane 0); the 6529 Network
/// decides the rest. The id is a derived hash, so the host cannot tell
/// which change it names.
fn policy_cancel(body: &Map<String, Value>) -> Checked<()> {
  let kind = uint(body.get("kind"), 8)?;
  let proposal = word(body.get("proposalId"))?;
  ensure(kind == POLICY_CANCEL_CONTROL && !is_zero(&proposal))
}

/// The delegation key both operations carry: non-zero collection and
/// delegate, a use case `use_case_ok` takes, all tokens (0 or 1) and a zero
/// token id for all tokens. Returns (collection, delegate).
fn delegation_key(
  body: &Map<String, Value>,
  use_case_ok: impl Fn(u128) -> bool,
) -> Checked<(Address, Address)> {
  let collection = address_field(body.get("collection"))?;
  let delegate = address_field(body.get("delegate"))?;
  let use_case = uint(body.get("useCase"), 16)?;
  let all_tokens = uint(body.get("allTokens"), 8)?;
  let token_id = word(body.get("tokenId"))?;
  ensure(
    collection != [0u8; 20]
      && delegate != [0u8; 20]
      && use_case_ok(use_case)
      && (all_tokens == 0 || (all_tokens == 1 && is_zero(&token_id))),
  )?;
  Ok((collection, delegate))
}

/// DELEGATION_SET (0x0120) as the Delegation Center on the 6529 Network
/// writes it: one of its collections and use cases, a non-zero delegate
/// other than the signing wallet, and an expiry of 0 (never) or at most
/// DELEGATION_MAX_EXPIRY. The browser page also refuses an expiry that has
/// passed by its clock; the host has none.
fn delegation_set(body: &Map<String, Value>, wallet: &Address) -> Checked<()> {
  let (collection, delegate) = delegation_key(body, |use_case| {
    DELEGATION_USE_CASES
      .iter()
      .any(|known| u128::from(*known) == use_case)
  })?;
  let expiry = uint(body.get("expiry"), 64)?;
  let collection = format!("0x{}", crypto::hex(&collection));
  ensure(
    DELEGATION_COLLECTIONS.contains(&collection.as_str())
      && &delegate != wallet
      && expiry <= DELEGATION_MAX_EXPIRY,
  )
}

/// DELEGATION_REVOKE (0x0121) as the chain takes it: the wallet's own
/// record (principal zero, scope 2, holder = its address word), or for the
/// identity its record (scope 1, holder = p) or a wallet's record (scope 2,
/// holder a non-zero address word). Any non-zero collection and use cases 1
/// to 998, so imported records can be revoked.
fn delegation_revoke(body: &Map<String, Value>, header: &Header, wallet: &Address) -> Checked<()> {
  let scope = uint(body.get("scope"), 8)?;
  let holder = word(body.get("holder"))?;
  delegation_key(body, |use_case| {
    (1..=DELEGATION_MAX_REVOKE_USE_CASE).contains(&use_case)
  })?;
  let address_holder = is_zero(&holder[..12]) && !is_zero(&holder);
  ensure(if is_zero(&header.principal) {
    scope == 2 && holder == address_word(wallet)
  } else {
    (scope == 1 && holder == header.principal) || (scope == 2 && address_holder)
  })
}

/// A GroupRef: a group (zero for none) and a version (0 follows the group).
fn group_ref(value: Option<&Value>) -> Checked<([u8; 32], u128)> {
  let group = exact(value, &["groupId", "version"])?;
  Ok((word(group.get("groupId"))?, uint(group.get("version"), 32)?))
}

/// A DecisionConfig that is absent: every field zero, no gaps, not rolling.
fn absent_decision(value: Option<&Value>) -> Checked<bool> {
  let names: Vec<&str> = DECISION_CONFIG.iter().map(|(name, _)| *name).collect();
  let config = exact(value, &names)?;
  for (name, ty) in DECISION_CONFIG {
    let field = config.get(name);
    let zero = match ty {
      "uint64[]" => list(field)?.is_empty(),
      "bool" => field == Some(&Value::Bool(false)),
      "bytes32" => is_zero(&word(field)?),
      "int64" => int64(field)? == 0,
      _ => uint(field, 64)? == 0,
    };
    if !zero {
      return Ok(false);
    }
  }
  Ok(true)
}

/// WAVE_POLICY_REPLACE (0x0502) as the website writes it for a moved wave's
/// settings (`settingsOps.ts`): the wave's own scope (no decision id, config
/// version 0, no submit or vote group, an absent decision config), the
/// controller kept, a non-zero wave and version, and a new wave document
/// under a raw sha2-256 CIDv1 (0x01 0x55 0x12 0x20 and 32 bytes). The wave's
/// three groups are signed as they are; the browser page checks them and
/// the version against the wave, and the new document against the current
/// one. The host reads no 6529 Network data and checks the rest.
fn wave_policy_replace(body: &Map<String, Value>) -> Checked<()> {
  let wave = word(body.get("waveId"))?;
  let version = uint(body.get("expectedVersion"), 32)?;
  let decision_id = word(body.get("decisionId"))?;
  let config_version = uint(body.get("expectedConfigVersion"), 32)?;
  let new_controller = word(body.get("newController"))?;
  for field in ["readGroup", "postGroup", "adminGroup"] {
    group_ref(body.get(field))?;
  }
  let (submit_group, submit_version) = group_ref(body.get("submitGroup"))?;
  let (vote_group, vote_version) = group_ref(body.get("voteGroup"))?;
  let cid = bytes(body.get("metadataCid"))?;
  let raw_document = cid.len() == 36 && cid[..4] == [0x01, 0x55, 0x12, 0x20];
  ensure(
    !is_zero(&wave)
      && version >= 1
      && is_zero(&decision_id)
      && config_version == 0
      && is_zero(&new_controller)
      && is_zero(&submit_group)
      && submit_version == 0
      && is_zero(&vote_group)
      && vote_version == 0
      && raw_document
      && absent_decision(body.get("decision"))?,
  )
}

/// A pause's reason as the decision page writes it: 6, OTHER (the website's
/// PAUSE_REASON_OTHER in `decisionOps.ts`; the 6529 Network's reasons are 1
/// SCHEDULED_BREAK to 6 OTHER, and it takes any of them).
const PAUSE_REASON_OTHER: u128 = 6;
/// DECISION_ARCHIVE's disposition ARCHIVE, the only one the network takes.
const DISPOSITION_ARCHIVE: u128 = 1;

/// WAVE_PAUSE_SET as the website's decision page writes it
/// (`decisionOps.ts`): a new pause (pause id and version 0) of a non-zero
/// decision at a settings version of at least 1, with no end (it lasts until
/// a wave manager resumes) and reason OTHER, starting exactly when the
/// header expires, so no block can include it after it starts. Never a
/// change of an existing pause. The browser page checks the rest against
/// the decision (published and counted, not counting, not paused, fewer than
/// 16 live pauses, its next result) and that the pause starts no later than
/// the decision page starts one; the host reads no 6529 Network data.
fn wave_pause_set(body: &Map<String, Value>, header: &Header) -> Checked<()> {
  let decision = word(body.get("decisionId"))?;
  let config_version = uint(body.get("expectedConfigVersion"), 32)?;
  let pause = uint(body.get("pauseId"), 32)?;
  let pause_version = uint(body.get("expectedPauseVersion"), 32)?;
  let start = uint(body.get("start"), 64)?;
  let end = uint(body.get("end"), 64)?;
  let reason = uint(body.get("reason"), 16)?;
  ensure(
    !is_zero(&decision)
      && config_version >= 1
      && pause == 0
      && pause_version == 0
      && end == 0
      && reason == PAUSE_REASON_OTHER
      && start == header.expires_at,
  )
}

/// WAVE_PAUSE_REMOVE as the decision page writes it: one pause, with an id
/// of at least 1, of a non-zero decision, at a version of at least 1. It
/// resumes results held by that pause, or cancels it before it starts; the
/// browser page checks that it is the pause the decision page's Resume
/// removes now, at that version, with time left before the decision's next
/// result.
fn wave_pause_remove(body: &Map<String, Value>) -> Checked<()> {
  let decision = word(body.get("decisionId"))?;
  let pause = uint(body.get("pauseId"), 32)?;
  let pause_version = uint(body.get("expectedPauseVersion"), 32)?;
  ensure(!is_zero(&decision) && pause >= 1 && pause_version >= 1)
}

/// DECISION_ARCHIVE as the decision page writes it: a non-zero decision at a
/// settings version of at least 1, disposition ARCHIVE. The browser page
/// checks that the decision isn't archived or designated and that, past a
/// draft, the signer is the wave's controller.
fn decision_archive(body: &Map<String, Value>) -> Checked<()> {
  let decision = word(body.get("decisionId"))?;
  let config_version = uint(body.get("expectedConfigVersion"), 32)?;
  let disposition = uint(body.get("disposition"), 8)?;
  ensure(!is_zero(&decision) && config_version >= 1 && disposition == DISPOSITION_ARCHIVE)
}

/// GroupPredicateMode LIST_ONLY (the wallets listed alone) and ALL_CLAUSES
/// (every limit holds).
const GROUP_LIST_ONLY: u128 = 1;
const GROUP_ALL_CLAUSES: u128 = 2;
/// GroupMetric REP (received) and NIC; TDH is 1, and 4 to 6 are reserved.
const METRIC_REP: u128 = 2;
const METRIC_NIC: u128 = 3;
/// GroupMemberKind ADDRESS: a wallet, as its address word.
const MEMBER_ADDRESS: u128 = 2;
/// Group visibility 1, public: the only one the website writes.
const GROUP_PUBLIC: u128 = 1;
/// The most wallets a group's list holds (the website's `MAX_GROUP_LIST`).
const GROUP_MAX_LIST: usize = 16;

/// A group's limits as the website's group form writes them (`limitCount`),
/// returning how many: at most one a metric, in metric order (TDH, REP, NIC),
/// which is the set's encoded order. TDH and NIC name no category or rater;
/// a REP limit that names a rater names a category too. Each has min <= max,
/// both within the form's open ends (+-(2^53 - 1), `NO_BOUND`).
fn group_limits(value: Option<&Value>) -> Checked<usize> {
  let items = list(value)?;
  let mut last = 0u128;
  for item in items {
    let clause = exact(Some(item), &["metric", "category", "rater", "min", "max"])?;
    let metric = uint(clause.get("metric"), 8)?;
    let category = word(clause.get("category"))?;
    let rater = word(clause.get("rater"))?;
    let min = int64(clause.get("min"))?;
    let max = int64(clause.get("max"))?;
    let scoped = if metric == METRIC_REP {
      is_zero(&rater) || !is_zero(&category)
    } else {
      is_zero(&category) && is_zero(&rater)
    };
    ensure(
      metric > last
        && metric <= METRIC_NIC
        && scoped
        && min <= max
        && min >= -MAX_SAFE_INTEGER
        && max <= MAX_SAFE_INTEGER,
    )?;
    last = metric;
  }
  Ok(items.len())
}

/// A group's list as the form writes it (`walletList`): at most 16 wallets,
/// each a non-zero address word (kind ADDRESS), strictly ascending (the set's
/// encoded order), so none twice.
fn group_wallets(value: Option<&Value>) -> Checked<Vec<[u8; 32]>> {
  let items = list(value)?;
  ensure(items.len() <= GROUP_MAX_LIST)?;
  let mut wallets: Vec<[u8; 32]> = Vec::with_capacity(items.len());
  for item in items {
    let member = exact(Some(item), &["kind", "value"])?;
    let kind = uint(member.get("kind"), 8)?;
    let wallet = word(member.get("value"))?;
    ensure(
      kind == MEMBER_ADDRESS
        && is_zero(&wallet[..12])
        && !is_zero(&wallet)
        && wallets.last().is_none_or(|previous| previous < &wallet),
    )?;
    wallets.push(wallet);
  }
  Ok(wallets)
}

/// The definition GROUP_CREATE and GROUP_REPLACE carry (the website's
/// `checkDefinition`): a non-zero commitment to the group's description
/// document; the wallets listed alone (LIST_ONLY, at least one, no limit) or
/// limits that all hold (ALL_CLAUSES, at least one, so the group never
/// admits everyone); no wallet both listed and left out.
fn group_definition(body: &Map<String, Value>) -> Checked<()> {
  let def_hash = word(body.get("defHash"))?;
  let mode = uint(body.get("predicateMode"), 8)?;
  let limits = group_limits(body.get("clauses"))?;
  let includes = group_wallets(body.get("includes"))?;
  let excludes = group_wallets(body.get("excludes"))?;
  let shaped = (mode == GROUP_LIST_ONLY && limits == 0 && !includes.is_empty())
    || (mode == GROUP_ALL_CLAUSES && limits > 0);
  ensure(!is_zero(&def_hash) && shaped && excludes.iter().all(|wallet| !includes.contains(wallet)))
}

/// GROUP_CREATE (0x0401) as a moved wave's group editor writes it (the
/// website's `groupCreate`): a public group (visibility 1) with no controller
/// named, which the chain reads as the signer's identity, and the definition
/// above.
fn group_create(body: &Map<String, Value>) -> Checked<()> {
  let controller = word(body.get("controller"))?;
  let visibility = uint(body.get("visibility"), 8)?;
  group_definition(body)?;
  ensure(is_zero(&controller) && visibility == GROUP_PUBLIC)
}

/// GROUP_REPLACE (0x0402) as the group editor writes it (`groupReplace`): a
/// non-zero group at the version read before the draft (1 or more), with the
/// controller kept (a zero newController), and the definition above. The 6529
/// Network checks that the signer's identity controls the group.
fn group_replace(body: &Map<String, Value>) -> Checked<()> {
  let group = word(body.get("groupId"))?;
  let version = uint(body.get("expectedVersion"), 32)?;
  let new_controller = word(body.get("newController"))?;
  group_definition(body)?;
  ensure(!is_zero(&group) && version >= 1 && is_zero(&new_controller))
}

/// MODERATION_DECIDE's action 1, DISQUALIFY; 2 to 4 are reserved.
const MODERATION_DISQUALIFY: u128 = 1;

/// MODERATION_DECIDE (0x0504) as an entry's Disqualify writes it (the
/// website's `moderationDisqualify`): action 1 on exactly one entry, named
/// with its version, in a named wave at the wave's policy version (each
/// version 1 or more), with a non-zero commitment to the reason document and
/// no end (`until` 0). The 6529 Network checks that the signer's identity
/// manages or moderates the wave, that the entry is in the running and that
/// its decision isn't counting a result.
fn moderation_decide(body: &Map<String, Value>) -> Checked<()> {
  let wave = word(body.get("waveId"))?;
  let policy_version = uint(body.get("policyVersion"), 32)?;
  let action = uint(body.get("action"), 8)?;
  let subjects = list(body.get("subjects"))?;
  let reason = word(body.get("reasonHash"))?;
  let until = uint(body.get("until"), 64)?;
  let [subject] = subjects.as_slice() else {
    return Err(RULE);
  };
  let subject = exact(Some(subject), &["subjectId", "version"])?;
  let entry = word(subject.get("subjectId"))?;
  let entry_version = uint(subject.get("version"), 32)?;
  ensure(
    !is_zero(&wave)
      && policy_version >= 1
      && action == MODERATION_DISQUALIFY
      && !is_zero(&entry)
      && entry_version >= 1
      && !is_zero(&reason)
      && until == 0,
  )
}

/// WAVE_CREATE's waveType 1, CHAT: the only type the chain takes.
const WAVE_TYPE_CHAT: u128 = 1;

/// WAVE_CREATE (0x0501) as Create Wave and New subwave write it (the
/// website's `waveCreate`): a chat wave with no controller named, which the
/// chain reads as the signer's identity; its view, chat and admin groups,
/// each a group following its latest version or none (version 0 either
/// way); and the new wave's document under a raw sha2-256 CIDv1 (0x01551220
/// and 32 bytes). A subwave's parent is named in its document, not in the
/// signed fields.
fn wave_create(body: &Map<String, Value>) -> Checked<()> {
  let wave_type = uint(body.get("waveType"), 8)?;
  let controller = word(body.get("controller"))?;
  let mut latest = true;
  for field in ["readGroup", "postGroup", "adminGroup"] {
    let (_, version) = group_ref(body.get(field))?;
    latest &= version == 0;
  }
  let cid = bytes(body.get("metadataCid"))?;
  let raw_document = cid.len() == 36 && cid[..4] == [0x01, 0x55, 0x12, 0x20];
  ensure(wave_type == WAVE_TYPE_CHAT && is_zero(&controller) && latest && raw_document)
}

/// The most holders one proxy TDH grant names (PTDH_PARAMS
/// maxGranteesPerTx).
const PTDH_MAX_HOLDERS: usize = 20;
/// The most once any holder is a wallet (the website's drafting limit: more
/// wallet holders don't fit one transaction's work).
const PTDH_MAX_HOLDERS_WITH_WALLETS: usize = 18;
/// The most ids a grant's scope lists, its four lists together
/// (maxScopeItems).
const PTDH_MAX_SCOPE_ITEMS: usize = 8;
/// The most grants one end names (maxRevokesPerTx).
const PTDH_MAX_GRANT_IDS: usize = 16;
/// The least TDH a holder is granted (minGrantAmount).
const PTDH_MIN_AMOUNT: u128 = 1;
/// GrantScope.flags: UNLIMITED stands alone; bits 5 to 7 are reserved.
const SCOPE_UNLIMITED: u128 = 1;
const SCOPE_REP: u128 = 4;
const SCOPE_DECISIONS: u128 = 8;
const SCOPE_WAVE_REP: u128 = 16;
const SCOPE_RESERVED: u128 = 0xe0;
/// PtdhGrantee.kind: an identity's id, or a wallet's address word.
const HOLDER_IDENTITY: u128 = 1;
const HOLDER_WALLET: u128 = 2;

/// Each id non-zero and above the one before it, as the chain takes a
/// list of ids.
fn ascending(ids: &[[u8; 32]]) -> bool {
  ids.iter().all(|id| !is_zero(id)) && ids.windows(2).all(|pair| pair[0] < pair[1])
}

/// A list of bytes32 ids.
fn words(value: Option<&Value>) -> Checked<Vec<[u8; 32]>> {
  list(value)?.iter().map(|id| word(Some(id))).collect()
}

/// A proxy TDH grant's scope as the chain takes it: no reserved flag;
/// UNLIMITED alone; no list beside the flag that covers all of it (REP and
/// categories, wave REP and waves, all decisions and waves or decisions);
/// not empty; at most PTDH_MAX_SCOPE_ITEMS ids in all, each list ascending
/// with no zero id, and no category of all ones.
fn grant_scope(value: Option<&Value>) -> Checked<()> {
  let names: Vec<&str> = GRANT_SCOPE.iter().map(|(name, _)| *name).collect();
  let scope = exact(value, &names)?;
  let flags = uint(scope.get("flags"), 8)?;
  let categories = words(scope.get("categories"))?;
  let rep_waves = words(scope.get("repWaves"))?;
  let waves = words(scope.get("waves"))?;
  let decisions = words(scope.get("decisions"))?;
  let count = categories.len() + rep_waves.len() + waves.len() + decisions.len();
  let has = |flag: u128| flags & flag != 0;
  ensure(
    flags & SCOPE_RESERVED == 0
      && !(has(SCOPE_UNLIMITED) && (flags != SCOPE_UNLIMITED || count > 0))
      && (!has(SCOPE_REP) || categories.is_empty())
      && (!has(SCOPE_WAVE_REP) || rep_waves.is_empty())
      && !(has(SCOPE_DECISIONS) && waves.len() + decisions.len() > 0)
      && (flags != 0 || count > 0)
      && count <= PTDH_MAX_SCOPE_ITEMS
      && ascending(&categories)
      && ascending(&rep_waves)
      && ascending(&waves)
      && ascending(&decisions)
      && !categories.contains(&[0xff; 32]),
  )
}

/// A grant's holders: 1 to PTDH_MAX_HOLDERS (PTDH_MAX_HOLDERS_WITH_WALLETS
/// once any is a wallet), each an identity (a non-zero id other than the
/// grantor's) or a wallet (a non-zero address word other than the signing
/// wallet's), none named twice. Returns how many.
fn grant_holders(value: Option<&Value>, principal: &[u8; 32], wallet: &Address) -> Checked<usize> {
  let mut named: Vec<(u128, [u8; 32])> = Vec::new();
  for entry in list(value)? {
    let holder = exact(Some(entry), &["kind", "id"])?;
    let kind = uint(holder.get("kind"), 8)?;
    let id = word(holder.get("id"))?;
    ensure(
      !is_zero(&id)
        && match kind {
          HOLDER_IDENTITY => &id != principal,
          HOLDER_WALLET => is_zero(&id[..12]) && id != address_word(wallet),
          _ => false,
        }
        && !named.contains(&(kind, id)),
    )?;
    named.push((kind, id));
  }
  let most = if named.iter().any(|(kind, _)| *kind == HOLDER_WALLET) {
    PTDH_MAX_HOLDERS_WITH_WALLETS
  } else {
    PTDH_MAX_HOLDERS
  };
  ensure((1..=most).contains(&named.len()))?;
  Ok(named.len())
}

/// PTDH_GRANT (0x0801, rule version 10) as the website drafts it
/// (`ptdhGrantRequest`): the identity (principal p, never zero) grants
/// proxy TDH to each holder, signed by one of its wallets. One amount for
/// every holder or one each, each from PTDH_MIN_AMOUNT to the largest
/// uint64, and an end day of 1 or more. The browser page also checks the end
/// day against its clock (tomorrow to 366 days ahead, UTC); the 6529 Network
/// checks it against the TDH day in force, and that no holder is another of
/// the grantor's wallets. The host has no clock and no 6529 Network data.
fn ptdh_grant(body: &Map<String, Value>, header: &Header, wallet: &Address) -> Checked<()> {
  grant_scope(body.get("scope"))?;
  let end_day = uint(body.get("endDay"), 32)?;
  let holders = grant_holders(body.get("grantees"), &header.principal, wallet)?;
  let amounts = list(body.get("amounts"))?
    .iter()
    .map(|amount| uint(Some(amount), 64))
    .collect::<Checked<Vec<u128>>>()?;
  ensure(
    end_day >= 1
      && (amounts.len() == 1 || amounts.len() == holders)
      && amounts.iter().all(|amount| *amount >= PTDH_MIN_AMOUNT),
  )
}

/// PTDH_REVOKE (0x0802, rule version 10) as the website drafts it
/// (`ptdhRevokeRequest`): 1 to PTDH_MAX_GRANT_IDS grant ids, each non-zero,
/// ascending and named once. The 6529 Network checks that each grant is
/// live and that the signer may end it.
fn ptdh_revoke(body: &Map<String, Value>) -> Checked<()> {
  let ids = words(body.get("grantIds"))?;
  ensure((1..=PTDH_MAX_GRANT_IDS).contains(&ids.len()) && ascending(&ids))
}

fn check_body(
  operation: &str,
  body: &Map<String, Value>,
  header: &Header,
  wallet: &Address,
) -> Checked<()> {
  match operation {
    "IdentityCreate" => identity_create(body),
    "HandleClaim" => handle_claim(body, header.rule_version),
    "ProfileReplace" => profile_replace(body),
    "RatingSet" => rating_set(body, &header.principal),
    "CapabilityGrant" => capability_grant(body, header),
    "CapabilityRevoke" => capability_revoke(body),
    "VoteSet" => vote_set(body),
    "PollBallotSet" => poll_ballot_set(body),
    "SubmissionCreate" => submission_create(body),
    "SubmissionWithdraw" => submission_withdraw(body),
    "SubmissionEdit" => submission_edit(body),
    "SettlementRequest" => settlement_request(body, header),
    "BalanceTransfer" => balance_transfer(body),
    "IdentityRemove" => identity_remove(body, wallet),
    "IdentityJoin" => identity_join(body, wallet),
    "DelegationSet" => delegation_set(body, wallet),
    "DelegationRevoke" => delegation_revoke(body, header, wallet),
    "WavePolicyReplace" => wave_policy_replace(body),
    "PolicyCancel" => policy_cancel(body),
    "WavePauseSet" => wave_pause_set(body, header),
    "WavePauseRemove" => wave_pause_remove(body),
    "DecisionArchive" => decision_archive(body),
    "GroupCreate" => group_create(body),
    "GroupReplace" => group_replace(body),
    "ModerationDecide" => moderation_decide(body),
    "WaveCreate" => wave_create(body),
    "PtdhGrant" => ptdh_grant(body, header, wallet),
    "PtdhRevoke" => ptdh_revoke(body),
    "PtdhEndSet" => {
      ensure(!is_zero(&word(body.get("grantId"))?))?;
      ensure(uint(body.get("endDay"), 32)? > 0)
    }
    "PtdhRate" => {
      ensure(!is_zero(&word(body.get("grantId"))?))?;
      ensure(int64(body.get("value"))?.abs() <= MAX_SAFE_INTEGER)?;
      rating_set(body, &header.principal)
    }
    _ => Err(RULE),
  }
}

/// The message rules (`checkNetworkMessage`) for typed data whose domain and
/// types already equal `domain()` and `types(primary_type)`.
pub fn check(
  primary_type: &str,
  message: &Map<String, Value>,
  wallet: &Address,
) -> Result<(), NetworkProblem> {
  if primary_type == PROFILE_DOCUMENT {
    let doc = exact_map(message, &["principal", "version", "docHash"])?;
    let principal = word(doc.get("principal"))?;
    let version = uint(doc.get("version"), 32)?;
    word(doc.get("docHash"))?;
    return ensure(!is_zero(&principal) && version >= 1);
  }
  let body_names: Vec<&str> = body_fields(primary_type)
    .ok_or(RULE)?
    .iter()
    .map(|(name, _)| *name)
    .collect();
  let outer = exact_map(message, &["header", "body"])?;
  let header_names: Vec<&str> = HEADER.iter().map(|(name, _)| *name).collect();
  let header = exact(outer.get("header"), &header_names)?;
  // A key other than the wallet's own (another wallet, a session key).
  if let Some(key) = header.get("keyId").and_then(Value::as_str) {
    let own = format!("0x{}", crypto::hex(&address_word(wallet)));
    if key.to_ascii_lowercase() != own {
      return Err(NetworkProblem::WrongWallet);
    }
  }
  let principal_zero = if PRINCIPAL_EITHER_OPERATIONS.contains(&primary_type) {
    None
  } else {
    Some(PRINCIPAL_ZERO_OPERATIONS.contains(&primary_type))
  };
  let read = read_header(header, wallet, principal_zero)?;
  if let Some(lane) = operation_lane(primary_type) {
    ensure(read.nonce_lane == u128::from(lane))?;
  }
  let body = exact(outer.get("body"), &body_names)?;
  check_body(primary_type, body, &read, wallet)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn ids_and_names() {
    // Same as the website's codec (repCategoryId("Art") in chain fixtures).
    assert_eq!(category_id("Art"), category_id("art"));
    assert_ne!(category_id("Art"), category_id("Music"));
    assert!(is_handle("punk6529") && !is_handle("ab") && !is_handle("Punk"));
    assert!(claim_name("ordinary", 20));
    assert!(!claim_name("t-riverbot", 20));
    assert!(claim_name("t-riverbot", 21));
    assert!(claim_name("t-1234567890123", 21));
    for bad in [
      "T-riverbot",
      "t-1234567",
      "t-12345678901234",
      "t-river-bot",
      "x-riverbot",
    ] {
      assert!(!claim_name(bad, 21));
    }
    let rename = json!({"handle":"ordinary", "expectedCurrent":"t-riverbot"});
    let body = rename.as_object().unwrap();
    assert!(handle_claim(body, 20).is_err());
    assert!(handle_claim(body, 21).is_ok());
    assert!(is_category_name("Art & Design") && !is_category_name(" Art"));
    assert!(!is_category_name("Art  x") && !is_category_name("Art ") && !is_category_name(""));
    assert_eq!(decimal("0", false), Some(0));
    assert_eq!(decimal("-5", true), Some(-5));
    assert_eq!(decimal("-0", true), None);
    assert_eq!(decimal("01", false), None);
    assert_eq!(decimal("-1", false), None);
    let mut cid = vec![0x01, 0x55, 0x12, 0x20];
    cid.extend([0xab; 32]);
    assert!(is_cid(&cid));
    cid[0] = 0;
    assert!(!is_cid(&cid));
    // A two-byte codec varint: 0x80 0x01 (codec 128) is minimal; 0x80 0x00
    // is not, and the chain refuses it.
    let mut wide = vec![0x01, 0x80, 0x01, 0x12, 0x20];
    wide.extend([0xab; 32]);
    assert!(is_cid(&wide));
    wide[2] = 0x00;
    assert!(!is_cid(&wide));
  }

  #[test]
  fn the_fee_asset_is_fake6529() {
    // DerivedId(0, 1, ASSET): H("6529.DerivedId.v1", 0, uint64 1, uint16 0x0902).
    let mut index = [0u8; 32];
    index[31] = 1;
    let mut kind = [0u8; 32];
    kind[30] = 0x09;
    kind[31] = 0x02;
    let id = tagged_hash("6529.DerivedId.v1", &[[0u8; 32], index, kind]);
    assert_eq!(format!("0x{}", crypto::hex(&id)), FEE_ASSET);
  }

  #[test]
  fn network_types_have_a_header_and_their_body() {
    let grant = types("CapabilityGrant").unwrap();
    let names: Vec<&String> = grant.as_object().unwrap().keys().collect();
    assert_eq!(names.len(), 5, "{names:?}");
    let transfer = types("BalanceTransfer").unwrap();
    assert_eq!(transfer.as_object().unwrap().len(), 3);
    assert!(types("IdentityJoin").is_some());
    assert!(types("DelegationSet").is_some());
    // Body, header, GroupRef and DecisionConfig.
    let wave = types("WavePolicyReplace").unwrap();
    assert_eq!(wave.as_object().unwrap().len(), 5);
    // Header and body only.
    let cancel = types("PolicyCancel").unwrap();
    assert_eq!(cancel.as_object().unwrap().len(), 3);
    assert_eq!(
      cancel["PolicyCancelBody"],
      json!([
        { "name": "kind", "type": "uint8" },
        { "name": "proposalId", "type": "bytes32" },
      ])
    );
    // A decision's pause, resume and archive: header and body only.
    for operation in ["WavePauseSet", "WavePauseRemove", "DecisionArchive"] {
      let typed = types(operation).unwrap();
      assert_eq!(typed.as_object().unwrap().len(), 3, "{operation}");
    }
    assert_eq!(
      types("WavePauseSet").unwrap()["WavePauseSetBody"],
      json!([
        { "name": "decisionId", "type": "bytes32" },
        { "name": "expectedConfigVersion", "type": "uint32" },
        { "name": "pauseId", "type": "uint32" },
        { "name": "expectedPauseVersion", "type": "uint32" },
        { "name": "start", "type": "uint64" },
        { "name": "end", "type": "uint64" },
        { "name": "reason", "type": "uint16" },
      ])
    );
    assert!(types("DecisionOpen").is_none());
    assert!(types("GroupDelete").is_none());
    let group = types("GroupReplace").unwrap();
    assert_eq!(
      group["GroupReplaceBody"][0],
      json!({ "name": "groupId", "type": "bytes32" })
    );
    assert_eq!(
      group["GroupReplaceBody"][1],
      json!({ "name": "expectedVersion", "type": "uint32" })
    );
    assert!(types(PROFILE_DOCUMENT).is_some());
  }

  /// A transfer message as the website drafts it, with `body` changes.
  fn transfer(wallet: &Address, change: &[(&str, Value)]) -> Map<String, Value> {
    let mut keyword = [0u8; 32];
    keyword[12..].copy_from_slice(wallet);
    let mut body = json!({
      "assetId": FEE_ASSET,
      "amount": "25000000000000000000",
      "recipientKind": "1",
      "recipient": format!("0x{}", "11".repeat(32)),
      "memo": format!("0x{}", "00".repeat(32)),
    });
    for (key, value) in change {
      body[*key] = value.clone();
    }
    let zero = format!("0x{}", "00".repeat(32));
    json!({
      "header": {
        "ruleVersion": "7", "principal": zero, "keyType": "1",
        "keyId": format!("0x{}", crypto::hex(&keyword)), "authRef": zero,
        "nonceLane": "0", "nonce": "3", "notBefore": "1800000000000",
        "expiresAt": "1800003600000", "ethRefNumber": "0", "ethRefHash": zero,
        "feeMode": "0", "sponsorRef": zero, "maxFee": "2250000000000000",
        "maxWork": "124200", "tipPerRU": "0",
      },
      "body": body,
    })
    .as_object()
    .unwrap()
    .clone()
  }

  #[test]
  fn a_wallet_leaves_only_for_itself() {
    let wallet: Address = [0x70; 20];
    let mut leave = transfer(&wallet, &[]);
    leave["header"]["principal"] = json!(format!("0x{}", "11".repeat(32)));
    leave["body"] = json!({ "wallet": format!("0x{}", "70".repeat(20)) });
    assert_eq!(check("IdentityRemove", &leave, &wallet), Ok(()));
    leave["body"]["wallet"] = json!(format!("0x{}", "7A".repeat(20)));
    assert_eq!(
      check("IdentityRemove", &leave, &[0x7a; 20]),
      Err(NetworkProblem::WrongWallet)
    );
    for other in [
      format!("0x{}", "44".repeat(20)),
      format!("0x{}", "00".repeat(20)),
      format!("0x{}", "70".repeat(19)),
      "0x".to_owned(),
    ] {
      leave["body"]["wallet"] = json!(other);
      assert_eq!(
        check("IdentityRemove", &leave, &wallet),
        Err(RULE),
        "{other}"
      );
    }
    leave["body"]["wallet"] = json!(format!("0x{}", "70".repeat(20)));
    let mut no_identity = leave.clone();
    no_identity["header"]["principal"] = json!(format!("0x{}", "00".repeat(32)));
    assert_eq!(check("IdentityRemove", &no_identity, &wallet), Err(RULE));
    let mut lane_one = leave.clone();
    lane_one["header"]["nonceLane"] = json!("1");
    assert_eq!(check("IdentityRemove", &lane_one, &wallet), Err(RULE));
  }

  #[test]
  fn a_wave_settings_change_keeps_the_wave_scope_and_a_raw_document() {
    let wallet: Address = [0x70; 20];
    let zero = format!("0x{}", "00".repeat(32));
    let no_group = json!({ "groupId": zero, "version": "0" });
    let mut decision = Map::new();
    for (name, ty) in DECISION_CONFIG {
      decision.insert(
        name.to_owned(),
        match ty {
          "uint64[]" => json!([]),
          "bool" => json!(false),
          "bytes32" => json!(zero),
          _ => json!("0"),
        },
      );
    }
    let mut change = transfer(&wallet, &[]);
    change["header"]["principal"] = json!(format!("0x{}", "11".repeat(32)));
    change["body"] = json!({
      "waveId": format!("0x{}", "05".repeat(32)),
      "expectedVersion": "1",
      "decisionId": zero,
      "expectedConfigVersion": "0",
      "newController": zero,
      "readGroup": no_group,
      "postGroup": no_group,
      "adminGroup": { "groupId": format!("0x{}", "41".repeat(32)), "version": "0" },
      "submitGroup": no_group,
      "voteGroup": no_group,
      "metadataCid": format!("0x01551220{}", "e5".repeat(32)),
      "decision": decision,
    });
    assert_eq!(check("WavePolicyReplace", &change, &wallet), Ok(()));
    // These groups may change. Their field sets and uint32 bounds still apply.
    for name in ["readGroup", "postGroup", "adminGroup"] {
      let mut valid = change.clone();
      valid["body"][name]["version"] = json!(u32::MAX);
      assert_eq!(
        check("WavePolicyReplace", &valid, &wallet),
        Ok(()),
        "{name}"
      );
      for (key, value) in [
        ("extra", json!(false)),
        ("version", json!(1u64 << 32)),
        ("version", json!("4294967296")),
      ] {
        let mut bad = valid.clone();
        bad["body"][name][key] = value;
        assert_eq!(
          check("WavePolicyReplace", &bad, &wallet),
          Err(RULE),
          "{name}.{key}"
        );
      }
    }
    for len in [31, 33] {
      let mut bad = change.clone();
      bad["body"]["metadataCid"] = json!(format!("0x01551220{}", "e5".repeat(len)));
      assert_eq!(
        check("WavePolicyReplace", &bad, &wallet),
        Err(RULE),
        "digest length {len}"
      );
    }

    let bad_bodies: [(&str, Value); 9] = [
      ("waveId", json!(zero)),
      ("expectedVersion", json!("0")),
      ("decisionId", json!(format!("0x{}", "d1".repeat(32)))),
      ("expectedConfigVersion", json!("1")),
      ("newController", json!(format!("0x{}", "22".repeat(32)))),
      ("submitGroup", json!({ "groupId": zero, "version": "1" })),
      (
        "voteGroup",
        json!({ "groupId": format!("0x{}", "22".repeat(32)), "version": "0" }),
      ),
      (
        "metadataCid",
        json!(format!("0x01701220{}", "e5".repeat(32))),
      ),
      ("metadataCid", json!("0x")),
    ];
    for (field, value) in bad_bodies {
      let mut bad = change.clone();
      bad["body"][field] = value;
      assert_eq!(
        check("WavePolicyReplace", &bad, &wallet),
        Err(RULE),
        "{field}"
      );
    }
    for (field, value) in [
      ("kind", json!("1")),
      ("rolling", json!(true)),
      ("gaps", json!(["3600000"])),
      ("minVote", json!("-1")),
    ] {
      let mut bad = change.clone();
      bad["body"]["decision"][field] = value;
      assert_eq!(
        check("WavePolicyReplace", &bad, &wallet),
        Err(RULE),
        "decision {field}"
      );
    }
    let mut lane_one = change.clone();
    lane_one["header"]["nonceLane"] = json!("1");
    assert_eq!(check("WavePolicyReplace", &lane_one, &wallet), Err(RULE));
    let mut no_identity = change.clone();
    no_identity["header"]["principal"] = json!(zero);
    assert_eq!(check("WavePolicyReplace", &no_identity, &wallet), Err(RULE));
  }

  #[test]
  fn a_join_adds_another_wallet_on_lane_one() {
    let wallet: Address = [0x70; 20];
    let mut join = transfer(&wallet, &[]);
    join["header"]["principal"] = json!(format!("0x{}", "11".repeat(32)));
    join["header"]["nonceLane"] = json!("1");
    join["body"] = json!({ "wallet": format!("0x{}", "44".repeat(20)) });
    assert_eq!(check("IdentityJoin", &join, &wallet), Ok(()));
    for joining in [
      format!("0x{}", "70".repeat(20)),
      format!("0x{}", "00".repeat(20)),
      format!("0x{}", "44".repeat(21)),
    ] {
      let mut bad = join.clone();
      bad["body"]["wallet"] = json!(joining);
      assert_eq!(check("IdentityJoin", &bad, &wallet), Err(RULE), "{joining}");
    }
    for lane in ["0", "4", "8"] {
      let mut bad = join.clone();
      bad["header"]["nonceLane"] = json!(lane);
      assert_eq!(
        check("IdentityJoin", &bad, &wallet),
        Err(RULE),
        "lane {lane}"
      );
    }
    let mut no_identity = join.clone();
    no_identity["header"]["principal"] = json!(format!("0x{}", "00".repeat(32)));
    assert_eq!(check("IdentityJoin", &no_identity, &wallet), Err(RULE));
    // The joining wallet asked to co-sign: the header's key is not its own.
    assert_eq!(
      check("IdentityJoin", &join, &[0x44; 20]),
      Err(NetworkProblem::WrongWallet)
    );
  }

  #[test]
  fn a_cancel_is_kind_4_with_a_proposal_for_an_identity() {
    let wallet: Address = [0x70; 20];
    let zero = format!("0x{}", "00".repeat(32));
    let mut cancel = transfer(&wallet, &[]);
    cancel["header"]["principal"] = json!(format!("0x{}", "11".repeat(32)));
    cancel["body"] = json!({ "kind": "4", "proposalId": format!("0x{}", "c4".repeat(32)) });
    assert_eq!(check("PolicyCancel", &cancel, &wallet), Ok(()));
    // Kinds 1 to 3 cancel signing-rule changes, recoveries and shared-account
    // proposals; no other kind is a waiting control change either.
    for kind in ["1", "2", "3", "0", "5", "255", "256", "04", "-4"] {
      let mut bad = cancel.clone();
      bad["body"]["kind"] = json!(kind);
      assert_eq!(
        check("PolicyCancel", &bad, &wallet),
        Err(RULE),
        "kind {kind}"
      );
    }
    for proposal in [
      zero.clone(),
      format!("0x{}", "c4".repeat(31)),
      "0x".to_owned(),
    ] {
      let mut bad = cancel.clone();
      bad["body"]["proposalId"] = json!(proposal);
      assert_eq!(
        check("PolicyCancel", &bad, &wallet),
        Err(RULE),
        "{proposal}"
      );
    }
    // A body field more or fewer.
    let mut extra = cancel.clone();
    extra["body"]["note"] = json!("hidden");
    assert_eq!(check("PolicyCancel", &extra, &wallet), Err(RULE));
    let mut missing = cancel.clone();
    missing["body"] = json!({ "kind": "4" });
    assert_eq!(check("PolicyCancel", &missing, &wallet), Err(RULE));
    // No identity, or another lane.
    let mut no_identity = cancel.clone();
    no_identity["header"]["principal"] = json!(zero);
    assert_eq!(check("PolicyCancel", &no_identity, &wallet), Err(RULE));
    for lane in ["1", "4", "8"] {
      let mut bad = cancel.clone();
      bad["header"]["nonceLane"] = json!(lane);
      assert_eq!(
        check("PolicyCancel", &bad, &wallet),
        Err(RULE),
        "lane {lane}"
      );
    }
    // Signed by another wallet's key or a session key, not the wallet's own.
    assert_eq!(
      check("PolicyCancel", &cancel, &[0x44; 20]),
      Err(NetworkProblem::WrongWallet)
    );
    let mut session = cancel.clone();
    session["header"]["keyType"] = json!("2");
    session["header"]["keyId"] = json!(format!("0x{}", "f6".repeat(32)));
    assert_eq!(
      check("PolicyCancel", &session, &wallet),
      Err(NetworkProblem::WrongWallet)
    );
  }

  /// A decision's pause, resume or archive for identity 0x11..: `body`
  /// replaces the transfer body of `transfer`; the header expires at
  /// 1800003600000.
  fn decision_admin(wallet: &Address, body: Value) -> Map<String, Value> {
    let mut message = transfer(wallet, &[]);
    message["header"]["principal"] = json!(format!("0x{}", "11".repeat(32)));
    message["body"] = body;
    message
  }

  /// The refusals the three share: a body field more or fewer, no identity,
  /// another lane, another wallet's key, a session key, or another key type
  /// with the wallet's own key id.
  fn assert_decision_admin_header_rules(operation: &str, message: &Map<String, Value>) {
    let wallet: Address = [0x70; 20];
    assert_eq!(check(operation, message, &wallet), Ok(()), "{operation}");
    let mut extra = message.clone();
    extra["body"]["note"] = json!("hidden");
    assert_eq!(check(operation, &extra, &wallet), Err(RULE), "{operation}");
    let fields: Vec<String> = message["body"]
      .as_object()
      .expect("a body")
      .keys()
      .cloned()
      .collect();
    for field in fields {
      let mut missing = message.clone();
      missing["body"]
        .as_object_mut()
        .expect("a body")
        .remove(&field);
      assert_eq!(
        check(operation, &missing, &wallet),
        Err(RULE),
        "{operation} without {field}"
      );
    }
    let mut no_identity = message.clone();
    no_identity["header"]["principal"] = json!(format!("0x{}", "00".repeat(32)));
    assert_eq!(
      check(operation, &no_identity, &wallet),
      Err(RULE),
      "{operation}"
    );
    for lane in ["1", "4", "8", "15"] {
      let mut bad = message.clone();
      bad["header"]["nonceLane"] = json!(lane);
      assert_eq!(
        check(operation, &bad, &wallet),
        Err(RULE),
        "{operation} lane {lane}"
      );
    }
    assert_eq!(
      check(operation, message, &[0x44; 20]),
      Err(NetworkProblem::WrongWallet)
    );
    let mut session = message.clone();
    session["header"]["keyType"] = json!("2");
    session["header"]["keyId"] = json!(format!("0x{}", "f6".repeat(32)));
    assert_eq!(
      check(operation, &session, &wallet),
      Err(NetworkProblem::WrongWallet)
    );
    let mut key_type = message.clone();
    key_type["header"]["keyType"] = json!("2");
    assert_eq!(
      check(operation, &key_type, &wallet),
      Err(RULE),
      "{operation} key type 2"
    );
  }

  #[test]
  fn a_pause_is_new_with_no_end_and_starts_when_it_expires() {
    let wallet: Address = [0x70; 20];
    let zero = format!("0x{}", "00".repeat(32));
    let pause = decision_admin(
      &wallet,
      json!({
        "decisionId": format!("0x{}", "da".repeat(32)),
        "expectedConfigVersion": "4",
        "pauseId": "0",
        "expectedPauseVersion": "0",
        "start": "1800003600000",
        "end": "0",
        "reason": "6",
      }),
    );
    assert_eq!(check("WavePauseSet", &pause, &wallet), Ok(()));
    let bad_bodies: [(&str, Value); 12] = [
      ("decisionId", json!(zero)),
      ("expectedConfigVersion", json!("0")),
      // A change of pause 1, not a new pause.
      ("pauseId", json!("1")),
      ("expectedPauseVersion", json!("1")),
      ("end", json!("1800007200000")),
      ("reason", json!("1")),
      ("reason", json!("2")),
      ("reason", json!("0")),
      // Valid after the pause starts, or before it.
      ("start", json!("1800003599999")),
      ("start", json!("1800003600001")),
      ("start", json!("0")),
      ("reason", json!("65536")),
    ];
    for (field, value) in bad_bodies {
      let mut bad = pause.clone();
      bad["body"][field] = value.clone();
      assert_eq!(
        check("WavePauseSet", &bad, &wallet),
        Err(RULE),
        "{field} {value}"
      );
    }
    assert_decision_admin_header_rules("WavePauseSet", &pause);
  }

  #[test]
  fn a_resume_names_one_pause_and_its_version() {
    let wallet: Address = [0x70; 20];
    let resume = decision_admin(
      &wallet,
      json!({
        "decisionId": format!("0x{}", "da".repeat(32)),
        "pauseId": "2",
        "expectedPauseVersion": "1",
      }),
    );
    assert_eq!(check("WavePauseRemove", &resume, &wallet), Ok(()));
    let mut later = resume.clone();
    later["body"]["pauseId"] = json!("4294967295");
    later["body"]["expectedPauseVersion"] = json!("3");
    assert_eq!(check("WavePauseRemove", &later, &wallet), Ok(()));
    for (field, value) in [
      ("decisionId", json!(format!("0x{}", "00".repeat(32)))),
      ("pauseId", json!("0")),
      ("pauseId", json!("4294967296")),
      ("expectedPauseVersion", json!("0")),
    ] {
      let mut bad = resume.clone();
      bad["body"][field] = value.clone();
      assert_eq!(
        check("WavePauseRemove", &bad, &wallet),
        Err(RULE),
        "{field} {value}"
      );
    }
    assert_decision_admin_header_rules("WavePauseRemove", &resume);
  }

  #[test]
  fn an_archive_has_disposition_archive() {
    let wallet: Address = [0x70; 20];
    let archive = decision_admin(
      &wallet,
      json!({
        "decisionId": format!("0x{}", "da".repeat(32)),
        "expectedConfigVersion": "4",
        "disposition": "1",
      }),
    );
    assert_eq!(check("DecisionArchive", &archive, &wallet), Ok(()));
    for (field, value) in [
      ("decisionId", json!(format!("0x{}", "00".repeat(32)))),
      ("expectedConfigVersion", json!("0")),
      ("disposition", json!("0")),
      ("disposition", json!("2")),
      ("disposition", json!("256")),
    ] {
      let mut bad = archive.clone();
      bad["body"][field] = value.clone();
      assert_eq!(
        check("DecisionArchive", &bad, &wallet),
        Err(RULE),
        "{field} {value}"
      );
    }
    assert_decision_admin_header_rules("DecisionArchive", &archive);
  }

  /// A delegation message: `body` replaces the transfer body of `transfer`.
  fn delegation(wallet: &Address, principal: &str, body: Value) -> Map<String, Value> {
    let mut message = transfer(wallet, &[]);
    message["header"]["principal"] = json!(principal);
    message["body"] = body;
    message
  }

  #[test]
  fn a_delegation_keeps_each_rule() {
    let wallet: Address = [0x70; 20];
    let identity = format!("0x{}", "11".repeat(32));
    let zero = format!("0x{}", "00".repeat(32));
    let set = json!({
      "collection": "0x33FD426905F149f8376e227d0C9D3340AaD17aF1",
      "delegate": format!("0x{}", "44".repeat(20)),
      "useCase": "2", "allTokens": "1", "tokenId": zero, "expiry": "0",
    });
    let check_set = |principal: &str, change: &[(&str, Value)]| {
      let mut body = set.clone();
      for (key, value) in change {
        body[*key] = value.clone();
      }
      check(
        "DelegationSet",
        &delegation(&wallet, principal, body),
        &wallet,
      )
    };
    assert_eq!(check_set(&identity, &[]), Ok(()));
    assert_eq!(check_set(&zero, &[]), Ok(()));
    for use_case in DELEGATION_HIGH_IMPACT.into_iter().chain([5]) {
      let change = [("useCase", json!(use_case.to_string()))];
      assert_eq!(check_set(&identity, &change), Ok(()), "identity {use_case}");
      assert_eq!(check_set(&zero, &change), Ok(()), "wallet {use_case}");
    }
    assert_eq!(
      check_set(
        &identity,
        &[("useCase", json!("998")), ("expiry", json!("64060588800"))]
      ),
      Ok(())
    );
    assert_eq!(
      check_set(
        &identity,
        &[("allTokens", json!("0")), ("tokenId", json!(zero))]
      ),
      Ok(())
    );
    for change in [
      ("collection", json!(format!("0x{}", "55".repeat(20)))),
      ("delegate", json!(format!("0x{}", "00".repeat(20)))),
      ("delegate", json!(format!("0x{}", "70".repeat(20)))),
      ("useCase", json!("0")),
      ("useCase", json!("18")),
      ("useCase", json!("999")),
      ("allTokens", json!("2")),
      ("tokenId", json!(format!("0x{}", "05".repeat(32)))),
      ("expiry", json!("64060588801")),
    ] {
      assert_eq!(
        check_set(&identity, std::slice::from_ref(&change)),
        Err(RULE),
        "{change:?}"
      );
    }
    let mut lane_one = delegation(&wallet, &identity, set.clone());
    lane_one["header"]["nonceLane"] = json!("1");
    assert_eq!(check("DelegationSet", &lane_one, &wallet), Err(RULE));

    let wallet_word = format!("0x{}{}", "00".repeat(12), "70".repeat(20));
    let revoke = |scope: &str, holder: &str| {
      json!({
        "scope": scope, "holder": holder,
        "collection": format!("0x{}", "55".repeat(20)),
        "delegate": format!("0x{}", "44".repeat(20)),
        "useCase": "500", "allTokens": "1", "tokenId": zero,
      })
    };
    let check_revoke = |principal: &str, body: Value| {
      check(
        "DelegationRevoke",
        &delegation(&wallet, principal, body),
        &wallet,
      )
    };
    let other_word = format!("0x{}{}", "00".repeat(12), "44".repeat(20));
    assert_eq!(check_revoke(&zero, revoke("2", &wallet_word)), Ok(()));
    assert_eq!(check_revoke(&identity, revoke("1", &identity)), Ok(()));
    assert_eq!(check_revoke(&identity, revoke("2", &other_word)), Ok(()));
    assert_eq!(check_revoke(&zero, revoke("1", &identity)), Err(RULE));
    assert_eq!(check_revoke(&zero, revoke("2", &other_word)), Err(RULE));
    assert_eq!(
      check_revoke(&identity, revoke("1", &format!("0x{}", "22".repeat(32)))),
      Err(RULE)
    );
    assert_eq!(
      check_revoke(&identity, revoke("2", &format!("0x{}", "22".repeat(32)))),
      Err(RULE)
    );
    assert_eq!(check_revoke(&identity, revoke("2", &zero)), Err(RULE));
    assert_eq!(check_revoke(&identity, revoke("3", &identity)), Err(RULE));
    let mut use_case_999 = revoke("1", &identity);
    use_case_999["useCase"] = json!("999");
    assert_eq!(check_revoke(&identity, use_case_999), Err(RULE));
  }

  #[test]
  fn a_transfer_keeps_each_rule() {
    let wallet: Address = [0x70; 20];
    let check_transfer =
      |change: &[(&str, Value)]| check("BalanceTransfer", &transfer(&wallet, change), &wallet);
    assert_eq!(check_transfer(&[]), Ok(()));
    assert_eq!(
      check_transfer(&[("amount", json!("10000000000000000000000"))]),
      Ok(())
    );
    for change in [
      ("amount", json!("10000000000000000000001")),
      ("amount", json!("0")),
      ("assetId", json!(format!("0x{}", "34".repeat(32)))),
      ("recipientKind", json!("2")),
      ("recipient", json!(format!("0x{}", "00".repeat(32)))),
      ("memo", json!(format!("0x{}", "22".repeat(32)))),
    ] {
      assert_eq!(
        check_transfer(std::slice::from_ref(&change)),
        Err(RULE),
        "{change:?}"
      );
    }
    // From the identity's account, or on another lane.
    let mut from_identity = transfer(&wallet, &[]);
    from_identity["header"]["principal"] = json!(format!("0x{}", "11".repeat(32)));
    assert_eq!(check("BalanceTransfer", &from_identity, &wallet), Err(RULE));
    for lane in ["1", "4", "8", "15"] {
      let mut other_lane = transfer(&wallet, &[]);
      other_lane["header"]["nonceLane"] = json!(lane);
      assert_eq!(
        check("BalanceTransfer", &other_lane, &wallet),
        Err(RULE),
        "lane {lane}"
      );
    }
    // Another wallet's key.
    assert_eq!(
      check("BalanceTransfer", &transfer(&wallet, &[]), &[0x44; 20]),
      Err(NetworkProblem::WrongWallet)
    );
  }

  /// A word of one repeated byte.
  fn repeated(byte: u8) -> String {
    format!("0x{}", format!("{byte:02x}").repeat(32))
  }

  /// A proxy TDH grant as the website drafts it: the identity 0x11…11
  /// grants 1,000 TDH for one wave's decisions to the identity 0x22…22.
  fn ptdh_grant_message(wallet: &Address) -> Map<String, Value> {
    let mut grant = transfer(wallet, &[]);
    grant["header"]["ruleVersion"] = json!("10");
    grant["header"]["principal"] = json!(repeated(0x11));
    grant["body"] = json!({
      "scope": {
        "flags": "0", "categories": [], "repWaves": [],
        "waves": [repeated(0x05)], "decisions": [],
      },
      "endDay": "20863",
      "grantees": [{ "kind": "1", "id": repeated(0x22) }],
      "amounts": ["1000"],
    });
    grant
  }

  #[test]
  fn proxy_tdh_types_are_the_pinned_ones() {
    // Header, body, GrantScope and PtdhGrantee.
    let grant = types("PtdhGrant").unwrap();
    assert_eq!(grant.as_object().unwrap().len(), 5);
    assert_eq!(
      grant["PtdhGrantee"],
      json!([{ "name": "kind", "type": "uint8" }, { "name": "id", "type": "bytes32" }])
    );
    assert_eq!(
      grant["GrantScope"][4],
      json!({ "name": "decisions", "type": "bytes32[]" })
    );
    // Header and body only.
    let end = types("PtdhRevoke").unwrap();
    assert_eq!(end.as_object().unwrap().len(), 3);
    assert_eq!(
      end["PtdhRevokeBody"],
      json!([{ "name": "grantIds", "type": "bytes32[]" }])
    );
    assert_eq!(operation_lane("PtdhGrant"), Some(0));
    assert_eq!(operation_lane("PtdhRevoke"), Some(0));
    assert_eq!(operation_lane("PtdhEndSet"), Some(0));
    assert_eq!(operation_lane("PtdhRate"), Some(0));
    assert_eq!(
      types("PtdhEndSet").unwrap()["PtdhEndSetBody"][1]["name"],
      "endDay"
    );
    assert_eq!(
      types("PtdhRate").unwrap()["PtdhRateBody"][7]["name"],
      "grantId"
    );
  }

  #[test]
  fn a_proxy_tdh_grant_keeps_each_rule() {
    let wallet: Address = [0x70; 20];
    let grant = ptdh_grant_message(&wallet);
    let check_grant = |change: &dyn Fn(&mut Map<String, Value>)| {
      let mut message = grant.clone();
      change(&mut message);
      check("PtdhGrant", &message, &wallet)
    };
    assert_eq!(check_grant(&|_| {}), Ok(()));
    let identities = |count: u8| -> Value {
      (0..count)
        .map(|index| json!({ "kind": "1", "id": repeated(0x30 + index) }))
        .collect()
    };
    let other_wallet =
      json!({ "kind": "2", "id": format!("0x{}{}", "00".repeat(12), "44".repeat(20)) });
    // A scope of flags alone: the grant's, without its wave.
    let flags_only = |flags: &str| {
      let mut scope = grant["body"]["scope"].clone();
      scope["flags"] = json!(flags);
      scope["waves"] = json!([]);
      scope
    };
    let most_scope = json!({
      "flags": "2",
      "categories": [repeated(0x0a), repeated(0x0b)],
      "repWaves": [],
      "waves": [repeated(0x05), repeated(0x06)],
      "decisions": [repeated(0xd1), repeated(0xd2), repeated(0xd3), repeated(0xd4)],
    });
    let mut most_with_a_wallet = identities(17).as_array().unwrap().clone();
    most_with_a_wallet.push(other_wallet.clone());
    // Accepted: everything to a wallet; every family but UNLIMITED; NIC and
    // the most scope items; the most holders, with and without a wallet; an
    // amount each; the largest amount; a far end day (the host has no clock).
    for change in [
      json!({ "scope": flags_only("1"), "grantees": [other_wallet.clone()] }),
      json!({ "scope": flags_only("30") }),
      json!({ "scope": most_scope }),
      json!({ "grantees": identities(20) }),
      json!({ "grantees": most_with_a_wallet }),
      json!({ "grantees": identities(2), "amounts": ["5", "7"] }),
      json!({ "amounts": ["18446744073709551615"] }),
      json!({ "endDay": "4294967295" }),
    ] {
      let accepted = check_grant(&|message| {
        for (key, value) in change.as_object().unwrap() {
          message["body"][key] = value.clone();
        }
      });
      assert_eq!(accepted, Ok(()), "{change}");
    }
    // Refused scopes.
    let zero = repeated(0x00);
    for (field, value) in [
      ("flags", json!("32")),
      ("flags", json!("128")),
      ("flags", json!("256")),
      // UNLIMITED beside a list or another flag.
      ("flags", json!("1")),
      ("flags", json!("3")),
      // REP and wave REP never list; all decisions lists no wave.
      ("flags", json!("8")),
      ("waves", json!([])),
      ("waves", json!([zero.clone()])),
      ("waves", json!([repeated(0x06), repeated(0x05)])),
      ("waves", json!([repeated(0x05), repeated(0x05)])),
      ("waves", json!((1..=9).map(repeated).collect::<Vec<_>>())),
      ("categories", json!([repeated(0xff)])),
      ("decisions", json!([repeated(0xd1)])),
    ] {
      let refused = check_grant(&|message| {
        message["body"]["scope"][field] = value.clone();
        if field == "flags" && value == json!("3") {
          message["body"]["scope"]["waves"] = json!([]);
        }
        if field == "decisions" {
          message["body"]["scope"]["flags"] = json!("8");
          message["body"]["scope"]["waves"] = json!([]);
        }
      });
      assert_eq!(refused, Err(RULE), "{field} {value}");
    }
    for (flag, list) in [("4", "categories"), ("16", "repWaves")] {
      let refused = check_grant(&|message| {
        message["body"]["scope"]["flags"] = json!(flag);
        message["body"]["scope"][list] = json!([repeated(0x0a)]);
      });
      assert_eq!(refused, Err(RULE), "{flag} {list}");
    }
    // Refused holders.
    for grantees in [
      json!([]),
      identities(21),
      {
        let mut many = identities(18).as_array().unwrap().clone();
        many.push(other_wallet.clone());
        json!(many)
      },
      json!([{ "kind": "3", "id": repeated(0x22) }]),
      json!([{ "kind": "0", "id": repeated(0x22) }]),
      json!([{ "kind": "1", "id": zero.clone() }]),
      json!([{ "kind": "2", "id": zero.clone() }]),
      // The grantor's identity, the signing wallet, a wallet that is no
      // address word, and a holder named twice.
      json!([{ "kind": "1", "id": repeated(0x11) }]),
      json!([{ "kind": "2", "id": format!("0x{}{}", "00".repeat(12), "70".repeat(20)) }]),
      json!([{ "kind": "2", "id": repeated(0x22) }]),
      json!([{ "kind": "1", "id": repeated(0x22) }, { "kind": "1", "id": repeated(0x22) }]),
      json!([{ "kind": "1", "id": repeated(0x22), "note": "hidden" }]),
    ] {
      let refused = check_grant(&|message| message["body"]["grantees"] = grantees.clone());
      assert_eq!(refused, Err(RULE), "{grantees}");
    }
    // Refused amounts and end days.
    for (field, value) in [
      ("amounts", json!([])),
      ("amounts", json!(["0"])),
      ("amounts", json!(["1000", "1000"])),
      ("amounts", json!(["18446744073709551616"])),
      ("amounts", json!(["-1"])),
      ("endDay", json!("0")),
      ("endDay", json!("4294967296")),
    ] {
      let refused = check_grant(&|message| message["body"][field] = value.clone());
      assert_eq!(refused, Err(RULE), "{field} {value}");
    }
    // No identity, another lane, a field more.
    assert_eq!(
      check_grant(&|message| message["header"]["principal"] = json!(zero)),
      Err(RULE)
    );
    for lane in ["1", "4", "8"] {
      let refused = check_grant(&|message| message["header"]["nonceLane"] = json!(lane));
      assert_eq!(refused, Err(RULE), "lane {lane}");
    }
    assert_eq!(
      check_grant(&|message| message["body"]["note"] = json!("hidden")),
      Err(RULE)
    );
    // Another wallet's key.
    assert_eq!(
      check("PtdhGrant", &grant, &[0x44; 20]),
      Err(NetworkProblem::WrongWallet)
    );
  }

  #[test]
  fn an_end_of_proxy_tdh_grants_keeps_each_rule() {
    let wallet: Address = [0x70; 20];
    let mut end = transfer(&wallet, &[]);
    end["header"]["ruleVersion"] = json!("10");
    end["header"]["principal"] = json!(repeated(0x11));
    end["body"] = json!({ "grantIds": [repeated(0x9a), repeated(0x9b)] });
    assert_eq!(check("PtdhRevoke", &end, &wallet), Ok(()));
    // A wallet ends grants it holds on its own: principal zero.
    let mut own = end.clone();
    own["header"]["principal"] = json!(repeated(0x00));
    assert_eq!(check("PtdhRevoke", &own, &wallet), Ok(()));
    let most: Vec<String> = (0x60..0x70).map(repeated).collect();
    let mut sixteen = end.clone();
    sixteen["body"]["grantIds"] = json!(most);
    assert_eq!(check("PtdhRevoke", &sixteen, &wallet), Ok(()));
    for ids in [
      json!([]),
      json!((0x60..0x71).map(repeated).collect::<Vec<_>>()),
      json!([repeated(0x00)]),
      json!([repeated(0x9b), repeated(0x9a)]),
      json!([repeated(0x9a), repeated(0x9a)]),
      json!([format!("0x{}", "9a".repeat(31))]),
    ] {
      let mut bad = end.clone();
      bad["body"]["grantIds"] = ids.clone();
      assert_eq!(check("PtdhRevoke", &bad, &wallet), Err(RULE), "{ids}");
    }
    for lane in ["1", "4", "8"] {
      let mut bad = end.clone();
      bad["header"]["nonceLane"] = json!(lane);
      assert_eq!(check("PtdhRevoke", &bad, &wallet), Err(RULE), "lane {lane}");
    }
    let mut extra = end.clone();
    extra["body"]["note"] = json!("hidden");
    assert_eq!(check("PtdhRevoke", &extra, &wallet), Err(RULE));
    let mut session = end.clone();
    session["header"]["keyType"] = json!("2");
    session["header"]["keyId"] = json!(repeated(0xf6));
    assert_eq!(
      check("PtdhRevoke", &session, &wallet),
      Err(NetworkProblem::WrongWallet)
    );
  }
}
