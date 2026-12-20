// OWNER: rc6-trades (wallet-forwarding)
//
// Trades through forwarding (rc.6, D256): the Seaport calls and orders a
// browser wallet may send or sign for 6529 Desktop, and the approvals they
// need. Mirrors the website's `lib/desktop/wallet-market/` (table and
// checks), whose pins are the Collect market's own
// (`components/collect/market-validation.ts`): Seaport 1.6 on Ethereum, the
// OpenSea conduit and signed zone, the four 6529 collections, ETH and WETH.
//
// Everything a trade costs or pays is in the call or the order itself, so
// the check needs only the request, the table compiled in here and, for
// listings and offers, the clock (an order must be live now): no 6529 API
// and no marketplace. The browser page shows the same decoded terms in
// full; the wallet prompt is the last look.
//
// - Buy (`fulfillAdvancedOrder` of a listing): strict decoding (abi.rs), a
//   table collection and currency, no criteria, tips or auctions, the
//   seller paid first, an exact fraction, a plausible NFT recipient, and
//   exactly the total sent in ETH (nothing for WETH), at most
//   `MAX_SPEND_WEI`.
// - Accept (`fulfillAdvancedOrder` of a WETH offer): the WETH to the
//   sender, the NFT (exact, or a collection offer's proven token) to the
//   bidder, WETH fees within `MAX_FEE_BPS`.
// - Cancel (`cancel`): exactly one of the sender's own orders.
// - List and offer (`OrderComponents` signatures, routed here by
//   schemas.rs): the signer's order through the conduit, fixed amounts in
//   one currency, fees within `MAX_FEE_BPS`, live now and for at most
//   `MAX_ORDER_SECONDS`.
// - Approve: WETH up to `MAX_SPEND_WEI`, one ERC-721 token or all of an
//   ERC-1155 collection, for the conduit only.
//
// `testdata/website-market.json` is the website's table with its SHA-256
// (`marketOrders` in `capabilities()`); `testdata/website-market-vectors.json`
// holds the website's verdicts, which the tests below reproduce.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::abi::{Function, Value as Abi, U256};
use super::crypto::{self, Address};
use super::transactions::{self, Allowed, Risk, Transaction};

pub const CHAIN_ID: u64 = 1;
pub const SEAPORT: &str = "0x0000000000000068f116a894984e2db1123eb395";
const DOMAIN_NAME: &str = "Seaport";
const DOMAIN_VERSION: &str = "1.6";
/// The OpenSea conduit: its key and the conduit it names.
const CONDUIT_KEY: &str = "0x0000007b02230091a7ed01230072f7006a004d60a8d4e71d599b8104250f0000";
const CONDUIT: &str = "0x1e0049783f008a0085193e00003d00cd54003c71";
/// The OpenSea signed zone, required on restricted orders (types 2 and 3).
const ZONE: &str = "0x000056f7000000ece9003ca63978907a00ffd100";
const WETH: &str = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
const ZERO: &str = "0x0000000000000000000000000000000000000000";
const ZERO_HASH: [u8; 32] = [0; 32];
const BURN: &str = "0x000000000000000000000000000000000000dead";
const ZERO_HASH_TEXT: &str = "0x0000000000000000000000000000000000000000000000000000000000000000";
/// The longest collection-offer proof a sale carries.
const MAX_CRITERIA_PROOF: usize = 32;

/// Format version of the canonical table.
const TABLE_VERSION: u64 = 1;

/// The trades forwarded (each later item adds its action).
const ACTIONS: [&str; 6] = ["buy", "cancel", "list", "offer", "approve", "accept"];

/// The most one buy may spend (ETH sent or WETH paid), one offer may give
/// and one WETH approval may allow: 10 ETH.
const MAX_SPEND_WEI: u128 = 10_000_000_000_000_000_000;
/// The most copies one order may carry (ERC-1155).
const MAX_COPIES: u128 = 100_000;
/// Consideration items after the seller's.
const MAX_FEE_ITEMS: usize = 15;
/// The signed zone's data on a restricted order.
const MAX_EXTRA_DATA_BYTES: usize = 512;
/// A bulk listing's signature proof depth (Seaport allows 24).
const MAX_BULK_PROOF_DEPTH: usize = 24;
/// Fees as a share of a listing's or offer's price, in basis points.
const MAX_FEE_BPS: u64 = 1500;
/// The longest a listing or offer may run: 30 days.
const MAX_ORDER_SECONDS: u64 = 2_592_000;
/// How far a listing or offer may start after the host's clock (and end
/// after it plus `MAX_ORDER_SECONDS`): clock skew between host and page.
const ORDER_CLOCK_SKEW_SECONDS: u64 = 600;

struct Collection {
  address: &'static str,
  standard: &'static str,
  /// Seaport item type: 2 (ERC-721) or 3 (ERC-1155).
  item_type: u64,
}

/// The market's collections, in the website's order.
const COLLECTIONS: [Collection; 4] = [
  Collection {
    address: "0x33fd426905f149f8376e227d0c9d3340aad17af1",
    standard: "erc1155",
    item_type: 3,
  },
  Collection {
    address: "0x4db52a61dc491e15a2f78f5ac001c14ffe3568cb",
    standard: "erc1155",
    item_type: 3,
  },
  Collection {
    address: "0x0c58ef43ff3032005e472cb5709f8908acb00205",
    standard: "erc721",
    item_type: 2,
  },
  Collection {
    address: "0x45882f9bc325e14fbb298a1df930c43a874b83ae",
    standard: "erc721",
    item_type: 2,
  },
];

struct Currency {
  symbol: &'static str,
  token: &'static str,
  /// Seaport item type: 0 (native) or 1 (ERC-20).
  item_type: u64,
}

const CURRENCIES: [Currency; 2] = [
  Currency {
    symbol: "ETH",
    token: ZERO,
    item_type: 0,
  },
  Currency {
    symbol: "WETH",
    token: WETH,
    item_type: 1,
  },
];

const ORDER_PARAMETERS: &str = "(address,address,(uint8,address,uint256,uint256,uint256)[],(uint8,address,uint256,uint256,uint256,address)[],uint8,uint256,uint256,bytes32,uint256,bytes32,uint256)";

fn buy_signature() -> String {
  format!(
    "fulfillAdvancedOrder(({ORDER_PARAMETERS},uint120,uint120,bytes,bytes),(uint256,uint8,uint256,uint256,bytes32[])[],bytes32,address)"
  )
}

fn buy_function() -> Option<&'static Function> {
  static FUNCTION: OnceLock<Option<Function>> = OnceLock::new();
  FUNCTION
    .get_or_init(|| Function::parse(&buy_signature()))
    .as_ref()
}

/// Approvals for the conduit only: a WETH amount, one ERC-721 token, or all
/// of an ERC-1155 collection.
const APPROVE: &str = "approve(address,uint256)";
const APPROVE_ALL: &str = "setApprovalForAll(address,bool)";

fn approve_function() -> Option<&'static Function> {
  static FUNCTION: OnceLock<Option<Function>> = OnceLock::new();
  FUNCTION.get_or_init(|| Function::parse(APPROVE)).as_ref()
}

fn approve_all_function() -> Option<&'static Function> {
  static FUNCTION: OnceLock<Option<Function>> = OnceLock::new();
  FUNCTION
    .get_or_init(|| Function::parse(APPROVE_ALL))
    .as_ref()
}

/// `cancel(OrderComponents[])`: the same tuple, with `counter` last.
fn cancel_signature() -> String {
  format!("cancel({ORDER_PARAMETERS}[])")
}

fn cancel_function() -> Option<&'static Function> {
  static FUNCTION: OnceLock<Option<Function>> = OnceLock::new();
  FUNCTION
    .get_or_init(|| Function::parse(&cancel_signature()))
    .as_ref()
}

fn fields(items: &[(&str, &str)]) -> Value {
  Value::Array(
    items
      .iter()
      .map(|(name, ty)| json!({ "name": name, "type": ty }))
      .collect(),
  )
}

/// Seaport's EIP-712 order types (the website's `MARKET_ORDER_TYPES`).
fn order_types() -> Value {
  json!({
    "OrderComponents": fields(&[
      ("offerer", "address"),
      ("zone", "address"),
      ("offer", "OfferItem[]"),
      ("consideration", "ConsiderationItem[]"),
      ("orderType", "uint8"),
      ("startTime", "uint256"),
      ("endTime", "uint256"),
      ("zoneHash", "bytes32"),
      ("salt", "uint256"),
      ("conduitKey", "bytes32"),
      ("counter", "uint256"),
    ]),
    "OfferItem": fields(&[
      ("itemType", "uint8"),
      ("token", "address"),
      ("identifierOrCriteria", "uint256"),
      ("startAmount", "uint256"),
      ("endAmount", "uint256"),
    ]),
    "ConsiderationItem": fields(&[
      ("itemType", "uint8"),
      ("token", "address"),
      ("identifierOrCriteria", "uint256"),
      ("startAmount", "uint256"),
      ("endAmount", "uint256"),
      ("recipient", "address"),
    ]),
  })
}

/// The table in the website's form (`marketTable()`).
pub fn table() -> Value {
  json!({
    "v": TABLE_VERSION,
    "chainId": CHAIN_ID,
    "seaport": SEAPORT,
    "domain": { "name": DOMAIN_NAME, "version": DOMAIN_VERSION },
    "orderTypes": order_types(),
    "conduitKey": CONDUIT_KEY,
    "conduit": CONDUIT,
    "zone": ZONE,
    "collections": COLLECTIONS
      .iter()
      .map(|c| json!({ "address": c.address, "standard": c.standard, "itemType": c.item_type }))
      .collect::<Vec<_>>(),
    "currencies": CURRENCIES
      .iter()
      .map(|c| json!({ "symbol": c.symbol, "token": c.token, "itemType": c.item_type }))
      .collect::<Vec<_>>(),
    "actions": ACTIONS,
    "functions": {
      "buy": buy_signature(),
      "cancel": cancel_signature(),
      "approve": APPROVE,
      "approveAll": APPROVE_ALL,
    },
    "limits": {
      "maxSpendWei": MAX_SPEND_WEI.to_string(),
      "maxCopies": MAX_COPIES.to_string(),
      "maxFeeItems": MAX_FEE_ITEMS,
      "maxExtraDataBytes": MAX_EXTRA_DATA_BYTES,
      "maxBulkProofDepth": MAX_BULK_PROOF_DEPTH,
      "maxFeeBps": MAX_FEE_BPS,
      "maxOrderSeconds": MAX_ORDER_SECONDS,
      "orderClockSkewSeconds": ORDER_CLOCK_SKEW_SECONDS,
      "maxOrderAmount": MAX_ORDER_AMOUNT.to_string(),
      "maxCriteriaProof": MAX_CRITERIA_PROOF,
      "burnAddress": BURN,
      "fillConduitKeys": [ZERO_HASH_TEXT, CONDUIT_KEY],
    },
  })
}

/// Seaport's EIP-712 domain exactly as the market signs it.
pub fn order_domain() -> Value {
  json!({
    "name": DOMAIN_NAME,
    "version": DOMAIN_VERSION,
    "chainId": CHAIN_ID,
    "verifyingContract": SEAPORT,
  })
}

/// Seaport's order types (the request's types without `EIP712Domain`).
pub fn order_type_set() -> Value {
  order_types()
}

/// The host's clock in Unix seconds (0 if it cannot be read, which refuses
/// every listing and offer). Tests set it per thread.
fn now_seconds() -> u64 {
  #[cfg(test)]
  if let Some(now) = TEST_NOW.with(std::cell::Cell::get) {
    return now;
  }
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|d| d.as_secs())
    .unwrap_or(0)
}

#[cfg(test)]
thread_local! {
  static TEST_NOW: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Tests: the clock `now_seconds` reads on this thread.
#[cfg(test)]
fn set_test_now(now: Option<u64>) {
  TEST_NOW.with(|cell| cell.set(now));
}

/// Tests: sets this thread's clock and resets it when dropped, also when the
/// test panics.
#[cfg(test)]
struct TestClock;

#[cfg(test)]
impl TestClock {
  fn at(now: u64) -> Self {
    set_test_now(Some(now));
    TestClock
  }

  fn set(&self, now: u64) {
    set_test_now(Some(now));
  }
}

#[cfg(test)]
impl Drop for TestClock {
  fn drop(&mut self) {
    set_test_now(None);
  }
}

/// `marketOrders` for `capabilities()`: lower-case hex SHA-256 of the
/// canonical table.
pub fn market_hash() -> &'static str {
  static HASH: OnceLock<String> = OnceLock::new();
  HASH.get_or_init(|| {
    crypto::hex(&crypto::sha256(
      transactions::canonical_json(&table()).as_bytes(),
    ))
  })
}

/// Why a Seaport call is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarketProblem {
  /// A Seaport function the table does not list.
  Unknown,
  /// A listed function whose call breaks a rule.
  Rule,
}

/// A checked buy: every value comes from the calldata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Buy {
  pub collection: &'static str,
  pub token_id: U256,
  /// Copies bought by this fill.
  pub quantity: u128,
  pub currency: &'static str,
  /// Everything this fill pays: seller and fees.
  pub total_wei: u128,
  /// What the seller receives.
  pub seller_wei: u128,
  /// Each fee recipient and what this fill pays it.
  pub fees: Vec<(Address, u128)>,
  pub seller: Address,
  pub recipient: Address,
  pub order_type: u64,
}

fn address(text: &str) -> Address {
  crypto::parse_address(text).unwrap_or([0; 20])
}

fn bytes32(text: &str) -> Vec<u8> {
  crypto::parse_hex_bytes(text).unwrap_or_default()
}

/// The conduit keys another wallet's filled order may name (the table's
/// `fillConduitKeys`).
fn fill_conduit_key(key: &[u8]) -> bool {
  [ZERO_HASH_TEXT, CONDUIT_KEY]
    .iter()
    .any(|text| bytes32(text).as_slice() == key)
}

/// Addresses a buyer never sends an NFT to.
fn forbidden_recipient(a: &Address) -> bool {
  [ZERO, BURN, SEAPORT, CONDUIT, ZONE, WETH]
    .iter()
    .chain(COLLECTIONS.iter().map(|c| &c.address))
    .any(|text| &address(text) == a)
}

/// Seaport's signature sizes: 64/65 bytes, or a bulk listing's
/// 64/65 + 3 + 32 * depth.
fn signature_length_ok(bytes: usize) -> bool {
  if bytes == 64 || bytes == 65 {
    return true;
  }
  [67usize, 68].iter().any(|base| {
    bytes > *base
      && (bytes - base).is_multiple_of(32)
      && (bytes - base) / 32 <= MAX_BULK_PROOF_DEPTH
  })
}

/// A uint that fits in 128 bits.
fn small(value: &U256) -> Option<u128> {
  if value.0[..16].iter().any(|b| *b != 0) {
    return None;
  }
  Some(u128::from_be_bytes(value.0[16..].try_into().ok()?))
}

fn uint(value: &Abi) -> Option<&U256> {
  match value {
    Abi::Uint(v) => Some(v),
    _ => None,
  }
}

fn addr(value: &Abi) -> Option<Address> {
  match value {
    Abi::Address(a) => Some(*a),
    _ => None,
  }
}

fn tuple(value: &Abi) -> Option<&[Abi]> {
  match value {
    Abi::Tuple(items) => Some(items),
    _ => None,
  }
}

fn array(value: &Abi) -> Option<&[Abi]> {
  match value {
    Abi::Array(items) => Some(items),
    _ => None,
  }
}

fn bytes(value: &Abi) -> Option<&[u8]> {
  match value {
    Abi::Bytes(b) | Abi::FixedBytes(b) => Some(b),
    _ => None,
  }
}

/// One offer or consideration item.
struct Item {
  item_type: u64,
  token: Address,
  identifier: U256,
  start: U256,
  end: U256,
  recipient: Option<Address>,
}

fn item(value: &Abi) -> Option<Item> {
  let fields = tuple(value)?;
  Some(Item {
    item_type: uint(fields.first()?)?.to_u64()?,
    token: addr(fields.get(1)?)?,
    identifier: *uint(fields.get(2)?)?,
    start: *uint(fields.get(3)?)?,
    end: *uint(fields.get(4)?)?,
    recipient: match fields.get(5) {
      Some(v) => Some(addr(v)?),
      None => None,
    },
  })
}

/// `amount * numerator / denominator`, which must be exact and fit.
fn scale(amount: u128, numerator: u128, denominator: u128) -> Option<u128> {
  let product = amount.checked_mul(numerator)?;
  (product % denominator == 0).then_some(product / denominator)
}

fn ensure(condition: bool) -> Option<()> {
  condition.then_some(())
}

fn check_buy(tx: &Transaction) -> Option<Buy> {
  let values = buy_function()?.decode(&tx.data).ok()?;
  let [advanced, resolvers, fulfiller_key, recipient] = values.as_slice() else {
    return None;
  };
  let advanced = tuple(advanced)?;
  let [parameters, numerator, denominator, signature, extra_data] = advanced else {
    return None;
  };
  let p = tuple(parameters)?;
  let [offerer, zone, offer, consideration, order_type, start_time, end_time, zone_hash, _salt, conduit_key, total_original] =
    p
  else {
    return None;
  };
  // Who and where.
  ensure(array(resolvers)?.is_empty())?;
  ensure(bytes(fulfiller_key)? == bytes32(CONDUIT_KEY).as_slice())?;
  let recipient = addr(recipient)?;
  ensure(!forbidden_recipient(&recipient))?;
  let seller = addr(offerer)?;
  ensure(seller != address(ZERO) && seller != tx.from)?;
  // The order's shape: one NFT for sale, the seller paid first, no tips.
  let order_type = uint(order_type)?.to_u64()?;
  ensure(order_type <= 3)?;
  let expected_zone = if order_type >= 2 { ZONE } else { ZERO };
  ensure(addr(zone)? == address(expected_zone))?;
  ensure(bytes(zone_hash)? == ZERO_HASH.as_slice())?;
  let seller_key = bytes(conduit_key)?;
  ensure(fill_conduit_key(seller_key))?;
  ensure(uint(start_time)? < uint(end_time)?)?;
  let offer = array(offer)?;
  let consideration = array(consideration)?;
  ensure(offer.len() == 1)?;
  ensure(!consideration.is_empty() && consideration.len() <= MAX_FEE_ITEMS + 1)?;
  ensure(*uint(total_original)? == U256::from_u64(consideration.len() as u64))?;
  let nft = item(offer.first()?)?;
  let collection = COLLECTIONS
    .iter()
    .find(|c| address(c.address) == nft.token)?;
  ensure(nft.item_type == collection.item_type)?;
  ensure(nft.start == nft.end && !nft.start.is_zero())?;
  let copies = small(&nft.start)?;
  ensure(if collection.item_type == 2 {
    copies == 1
  } else {
    copies <= MAX_COPIES
  })?;
  let items = consideration.iter().map(item).collect::<Option<Vec<_>>>()?;
  let first = items.first()?;
  let currency = CURRENCIES.iter().find(|c| c.item_type == first.item_type)?;
  for entry in &items {
    ensure(
      entry.item_type == currency.item_type
        && entry.token == address(currency.token)
        && entry.identifier.is_zero()
        && entry.start == entry.end
        && !entry.start.is_zero()
        && entry.recipient.is_some_and(|r| r != address(ZERO)),
    )?;
  }
  ensure(first.recipient == Some(seller))?;
  // An exact fraction of the listing: whole copies, exact payments.
  let numerator = small(uint(numerator)?)?;
  let denominator = small(uint(denominator)?)?;
  ensure(numerator > 0 && numerator <= denominator && denominator <= copies)?;
  ensure(order_type % 2 == 1 || numerator == denominator)?;
  let quantity = scale(copies, numerator, denominator)?;
  let payments = items
    .iter()
    .map(|entry| scale(small(&entry.start)?, numerator, denominator))
    .collect::<Option<Vec<_>>>()?;
  let total_wei = payments
    .iter()
    .try_fold(0u128, |sum, amount| sum.checked_add(*amount))?;
  ensure(total_wei <= MAX_SPEND_WEI)?;
  let expected_value = if currency.item_type == 0 {
    total_wei
  } else {
    0
  };
  ensure(small(&tx.value) == Some(expected_value))?;
  // A real listing signature, and the signed zone's data only where it applies.
  ensure(signature_length_ok(bytes(signature)?.len()))?;
  let extra = bytes(extra_data)?.len();
  ensure(if order_type >= 2 {
    extra > 0 && extra <= MAX_EXTRA_DATA_BYTES
  } else {
    extra == 0
  })?;
  Some(Buy {
    collection: collection.address,
    token_id: nft.identifier,
    quantity,
    currency: currency.symbol,
    total_wei,
    seller_wei: *payments.first()?,
    fees: items
      .iter()
      .zip(&payments)
      .skip(1)
      .map(|(entry, amount)| Some((entry.recipient?, *amount)))
      .collect::<Option<Vec<_>>>()?,
    seller,
    recipient,
    order_type,
  })
}

/// Payment amounts in an order stay below 2^100, so scaled fills and 16 of
/// them add up exactly (the website's `MAX_ORDER_AMOUNT`).
const MAX_ORDER_AMOUNT: u128 = 1 << 100;

/// A checked cancel of one of the sender's own orders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cancel {
  /// "listing" (the order sells the NFT) or "offer" (it buys it).
  pub side: &'static str,
  pub collection: &'static str,
  pub token_id: U256,
  /// Copies the order covers.
  pub quantity: u128,
  pub currency: &'static str,
  /// The listing's price or the offer's amount.
  pub total_wei: u128,
}

/// A table NFT item: its collection, with a fixed amount (one copy of an
/// ERC-721, at most `MAX_COPIES` of an ERC-1155).
fn nft_of(item: &Item) -> Option<&'static Collection> {
  let collection = COLLECTIONS
    .iter()
    .find(|c| address(c.address) == item.token)?;
  let copies = small(&item.start)?;
  ensure(
    item.item_type == collection.item_type
      && item.start == item.end
      && copies > 0
      && if collection.item_type == 2 {
        copies == 1
      } else {
        copies <= MAX_COPIES
      },
  )?;
  Some(collection)
}

/// An amount below `MAX_ORDER_AMOUNT`.
fn order_amount(value: &U256) -> Option<u128> {
  small(value).filter(|v| *v < MAX_ORDER_AMOUNT)
}

fn check_cancel(tx: &Transaction) -> Option<Cancel> {
  let values = cancel_function()?.decode(&tx.data).ok()?;
  let [orders] = values.as_slice() else {
    return None;
  };
  ensure(tx.value.is_zero())?;
  let [order] = array(orders)? else {
    return None;
  };
  let o = tuple(order)?;
  let [offerer, _zone, offer, consideration, ..] = o else {
    return None;
  };
  ensure(addr(offerer)? == tx.from)?;
  let offer = array(offer)?;
  let consideration = array(consideration)?;
  ensure(
    offer.len() == 1 && !consideration.is_empty() && consideration.len() <= MAX_FEE_ITEMS + 1,
  )?;
  let offered = item(offer.first()?)?;
  let items = consideration.iter().map(item).collect::<Option<Vec<_>>>()?;
  let asked = items.first()?;
  if let Some(listed) = nft_of(&offered) {
    // A listing: the NFT for a price, all of it in one currency.
    let currency = CURRENCIES.iter().find(|c| c.item_type == asked.item_type)?;
    let mut total_wei = 0u128;
    for entry in &items {
      ensure(
        entry.item_type == currency.item_type
          && entry.token == address(currency.token)
          && entry.start == entry.end,
      )?;
      total_wei = total_wei.checked_add(order_amount(&entry.start)?)?;
    }
    return Some(Cancel {
      side: "listing",
      collection: listed.address,
      token_id: offered.identifier,
      quantity: small(&offered.start)?,
      currency: currency.symbol,
      total_wei,
    });
  }
  // An offer: WETH for one table NFT.
  let weth = CURRENCIES.iter().find(|c| c.symbol == "WETH")?;
  let wanted = nft_of(asked)?;
  ensure(
    offered.item_type == weth.item_type
      && offered.token == address(weth.token)
      && offered.start == offered.end,
  )?;
  Some(Cancel {
    side: "offer",
    collection: wanted.address,
    token_id: asked.identifier,
    quantity: small(&asked.start)?,
    currency: weth.symbol,
    total_wei: order_amount(&offered.start)?,
  })
}

/// A checked listing or offer signature: every value comes from the order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
  /// "list" or "offer".
  pub action: &'static str,
  pub collection: &'static str,
  pub token_id: U256,
  /// Copies the order covers.
  pub quantity: u128,
  pub currency: &'static str,
  /// The price: what a buyer pays for a listing, what the signer gives for
  /// an offer.
  pub total_wei: u128,
  /// What the seller receives after fees (the signer, for a listing).
  pub seller_wei: u128,
  pub fees: Vec<(Address, u128)>,
  pub order_type: u64,
  pub start_time: U256,
  pub end_time: U256,
}

/// Why a Seaport order signature is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderProblem {
  /// The order is another wallet's.
  WrongWallet,
  /// The order breaks a market rule.
  Rule,
}

/// A uint as the wallet's JSON carries it: a safe integer (at most
/// 2^53 - 1) or a canonical decimal string (the website's `uintField`).
fn uint_field(value: Option<&Value>) -> Option<U256> {
  match value? {
    Value::Number(n) => n.as_u64().filter(|v| *v < (1u64 << 53)).map(U256::from_u64),
    Value::String(text) => U256::from_dec(text),
    _ => None,
  }
}

fn address_field(value: Option<&Value>) -> Option<Address> {
  let text = value?.as_str()?;
  (text.len() == 42 && text.starts_with("0x"))
    .then(|| crypto::parse_address(text))
    .flatten()
}

fn bytes32_field(value: Option<&Value>) -> Option<Vec<u8>> {
  let text = value?.as_str()?;
  (text.len() == 66 && text.starts_with("0x"))
    .then(|| crypto::parse_hex_bytes(text))
    .flatten()
}

fn signed_item(value: &Value, with_recipient: bool) -> Option<Item> {
  let item = value.as_object()?;
  Some(Item {
    item_type: uint_field(item.get("itemType"))?.to_u64()?,
    token: address_field(item.get("token"))?,
    identifier: uint_field(item.get("identifierOrCriteria"))?,
    start: uint_field(item.get("startAmount"))?,
    end: uint_field(item.get("endAmount"))?,
    recipient: if with_recipient {
      Some(address_field(item.get("recipient"))?)
    } else {
      None
    },
  })
}

/// A payment item in `currency`: identifier 0, a fixed amount above 0 and
/// below `MAX_ORDER_AMOUNT`, a recipient other than the zero address.
fn payment(item: &Item, currency: &Currency) -> Option<u128> {
  let amount = order_amount(&item.start)?;
  ensure(
    item.item_type == currency.item_type
      && item.token == address(currency.token)
      && item.identifier.is_zero()
      && item.start == item.end
      && amount > 0
      && item.recipient.is_some_and(|r| r != address(ZERO)),
  )?;
  Some(amount)
}

fn u256(value: u128) -> U256 {
  let mut out = [0u8; 32];
  out[16..].copy_from_slice(&value.to_be_bytes());
  U256(out)
}

/// The order's terms once its shape is known: (action, collection, NFT
/// item, currency, price, fee items with amounts).
type Terms<'a> = (
  &'static str,
  &'static Collection,
  &'a Item,
  &'static Currency,
  u128,
  Vec<(&'a Item, u128)>,
);

/// A listing: the NFT, for payments in one currency, the signer first.
fn listing_terms<'a>(
  offerer: &Address,
  offered: &'a Item,
  collection: &'static Collection,
  items: &'a [Item],
) -> Option<Terms<'a>> {
  let first = items.first()?;
  let currency = CURRENCIES.iter().find(|c| c.item_type == first.item_type)?;
  ensure(first.recipient == Some(*offerer))?;
  let amounts = items
    .iter()
    .map(|entry| payment(entry, currency))
    .collect::<Option<Vec<_>>>()?;
  let total = amounts
    .iter()
    .try_fold(0u128, |sum, a| sum.checked_add(*a))?;
  let fees = items.iter().zip(amounts).skip(1).collect();
  Some(("list", collection, offered, currency, total, fees))
}

/// An offer: WETH (at most `MAX_SPEND_WEI`) for one exact table NFT
/// delivered to the signer.
fn offer_terms<'a>(offerer: &Address, offered: &'a Item, items: &'a [Item]) -> Option<Terms<'a>> {
  let first = items.first()?;
  let weth = CURRENCIES.iter().find(|c| c.symbol == "WETH")?;
  let wanted = nft_of(first)?;
  let total = small(&offered.start)?;
  ensure(
    first.recipient == Some(*offerer)
      && offered.item_type == weth.item_type
      && offered.token == address(weth.token)
      && offered.identifier.is_zero()
      && offered.start == offered.end
      && total > 0
      && total <= MAX_SPEND_WEI,
  )?;
  let fees = items
    .iter()
    .skip(1)
    .map(|entry| Some((entry, payment(entry, weth)?)))
    .collect::<Option<Vec<_>>>()?;
  Some(("offer", wanted, first, weth, total, fees))
}

fn check_order_rules(
  message: &serde_json::Map<String, Value>,
  signer: &Address,
) -> Result<Order, OrderProblem> {
  let offerer = address_field(message.get("offerer")).ok_or(OrderProblem::Rule)?;
  if &offerer != signer {
    return Err(OrderProblem::WrongWallet);
  }
  order_terms(message, &offerer).ok_or(OrderProblem::Rule)
}

fn order_terms(message: &serde_json::Map<String, Value>, offerer: &Address) -> Option<Order> {
  let order_type = uint_field(message.get("orderType"))?.to_u64()?;
  ensure(order_type <= 3)?;
  let expected_zone = if order_type >= 2 { ZONE } else { ZERO };
  ensure(address_field(message.get("zone"))? == address(expected_zone))?;
  ensure(bytes32_field(message.get("zoneHash"))? == ZERO_HASH.as_slice())?;
  ensure(bytes32_field(message.get("conduitKey"))? == bytes32(CONDUIT_KEY))?;
  uint_field(message.get("salt"))?;
  uint_field(message.get("counter"))?;
  let start_time = uint_field(message.get("startTime"))?;
  let end_time = uint_field(message.get("endTime"))?;
  ensure(start_time < end_time)?;
  // Times below 2^64 (the website's rule), at most `MAX_ORDER_SECONDS` apart.
  let start = start_time.to_u64()?;
  let end = end_time.to_u64()?;
  ensure(end - start <= MAX_ORDER_SECONDS)?;
  // Live now, not later: the order starts by the clock (with skew) and ends
  // within the longest run from it.
  let now = now_seconds();
  ensure(
    start <= now.saturating_add(ORDER_CLOCK_SKEW_SECONDS)
      && end <= now.saturating_add(MAX_ORDER_SECONDS + ORDER_CLOCK_SKEW_SECONDS),
  )?;
  let offer = message.get("offer")?.as_array()?;
  let consideration = message.get("consideration")?.as_array()?;
  ensure(offer.len() == 1)?;
  ensure(!consideration.is_empty() && consideration.len() <= MAX_FEE_ITEMS + 1)?;
  let offered = signed_item(offer.first()?, false)?;
  let items = consideration
    .iter()
    .map(|entry| signed_item(entry, true))
    .collect::<Option<Vec<_>>>()?;
  let (action, collection, nft, currency, total_wei, fees) = match nft_of(&offered) {
    Some(listed) => listing_terms(offerer, &offered, listed, &items)?,
    None => offer_terms(offerer, &offered, &items)?,
  };
  ensure(
    fees
      .iter()
      .all(|(entry, _)| entry.recipient != Some(*offerer)),
  )?;
  let fee_wei = fees
    .iter()
    .try_fold(0u128, |sum, (_, amount)| sum.checked_add(*amount))?;
  let scaled_fees = u256(fee_wei).checked_mul(U256::from_u64(10_000))?;
  let allowed = u256(total_wei).checked_mul(U256::from_u64(MAX_FEE_BPS))?;
  ensure(scaled_fees <= allowed && fee_wei < total_wei)?;
  Some(Order {
    action,
    collection: collection.address,
    token_id: nft.identifier,
    quantity: small(&nft.start)?,
    currency: currency.symbol,
    total_wei,
    seller_wei: total_wei - fee_wei,
    fees: fees
      .iter()
      .map(|(entry, amount)| Some((entry.recipient?, *amount)))
      .collect::<Option<Vec<_>>>()?,
    order_type,
    start_time,
    end_time,
  })
}

/// Checks a Seaport `OrderComponents` message (domain and types already
/// matched by schemas.rs) for the signing wallet.
pub fn check_order(
  message: &serde_json::Map<String, Value>,
  signer: &Address,
) -> Result<Order, OrderProblem> {
  check_order_rules(message, signer)
}

/// A checked sale into an offer: every value comes from the calldata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accept {
  pub collection: &'static str,
  /// The token the sender gives.
  pub token_id: U256,
  pub quantity: u128,
  /// The offer's amount for this fill (WETH).
  pub total_wei: u128,
  /// What the sender receives after fees.
  pub seller_wei: u128,
  pub fees: Vec<(Address, u128)>,
  /// The offer's maker, who receives the NFT.
  pub buyer: Address,
  pub order_type: u64,
  /// A collection (criteria) offer, filled with the token above.
  pub criteria: bool,
}

/// The root a criteria proof leads to from a token (sorted pairs, as
/// Seaport).
fn criteria_root(token_id: &U256, proof: &[Abi]) -> Option<[u8; 32]> {
  let mut hash = crypto::keccak256(&token_id.0);
  for sibling in proof {
    let sibling: [u8; 32] = bytes(sibling)?.try_into().ok()?;
    let mut pair = Vec::with_capacity(64);
    if hash <= sibling {
      pair.extend_from_slice(&hash);
      pair.extend_from_slice(&sibling);
    } else {
      pair.extend_from_slice(&sibling);
      pair.extend_from_slice(&hash);
    }
    hash = crypto::keccak256(&pair);
  }
  Some(hash)
}

/// The token a sale gives: exact, or the criteria resolver's (proof
/// checked against the order's root; root 0 means any token, no proof).
fn accepted_token(wanted: &Item, criteria: bool, resolvers: &[Abi]) -> Option<U256> {
  if !criteria {
    ensure(resolvers.is_empty())?;
    return Some(wanted.identifier);
  }
  let [resolver] = resolvers else {
    return None;
  };
  let [order_index, side, index, identifier, proof] = tuple(resolver)? else {
    return None;
  };
  let proof = array(proof)?;
  ensure(
    uint(order_index)?.is_zero()
      && uint(side)?.to_u64()? == 1
      && uint(index)?.is_zero()
      && proof.len() <= MAX_CRITERIA_PROOF,
  )?;
  let identifier = *uint(identifier)?;
  if wanted.identifier.is_zero() {
    ensure(proof.is_empty())?;
  } else {
    ensure(criteria_root(&identifier, proof)? == wanted.identifier.0)?;
  }
  Some(identifier)
}

/// A decoded WETH payment: identifier 0, a fixed amount above 0 and below
/// `MAX_ORDER_AMOUNT`, a recipient other than the zero address.
fn weth_payment(entry: &Item) -> Option<u128> {
  let weth = CURRENCIES.iter().find(|c| c.symbol == "WETH")?;
  payment(entry, weth)
}

fn check_accept(tx: &Transaction) -> Option<Accept> {
  let values = buy_function()?.decode(&tx.data).ok()?;
  let [advanced, resolvers, fulfiller_key, recipient] = values.as_slice() else {
    return None;
  };
  let advanced = tuple(advanced)?;
  let [parameters, numerator, denominator, signature, extra_data] = advanced else {
    return None;
  };
  let p = tuple(parameters)?;
  let [offerer, zone, offer, consideration, order_type, start_time, end_time, zone_hash, _salt, conduit_key, total_original] =
    p
  else {
    return None;
  };
  // Who and where: the WETH comes to the sender, the NFT goes to the bidder.
  ensure(tx.value.is_zero())?;
  ensure(bytes(fulfiller_key)? == bytes32(CONDUIT_KEY).as_slice())?;
  ensure(addr(recipient)? == tx.from)?;
  let buyer = addr(offerer)?;
  ensure(buyer != address(ZERO) && buyer != tx.from)?;
  let order_type = uint(order_type)?.to_u64()?;
  ensure(order_type <= 3)?;
  let expected_zone = if order_type >= 2 { ZONE } else { ZERO };
  ensure(addr(zone)? == address(expected_zone))?;
  ensure(bytes(zone_hash)? == ZERO_HASH.as_slice())?;
  let bidder_key = bytes(conduit_key)?;
  ensure(fill_conduit_key(bidder_key))?;
  ensure(uint(start_time)? < uint(end_time)?)?;
  let offer = array(offer)?;
  let consideration = array(consideration)?;
  ensure(offer.len() == 1)?;
  ensure(!consideration.is_empty() && consideration.len() <= MAX_FEE_ITEMS + 1)?;
  ensure(*uint(total_original)? == U256::from_u64(consideration.len() as u64))?;
  // The offer: WETH.
  let offered = item(offer.first()?)?;
  let offer_amount = weth_payment(&Item {
    recipient: Some(buyer),
    ..offered
  })?;
  // What it asks for: a table NFT (or any of a set) for the bidder, then
  // WETH fees.
  let items = consideration.iter().map(item).collect::<Option<Vec<_>>>()?;
  let wanted = items.first()?;
  let collection = COLLECTIONS
    .iter()
    .find(|c| address(c.address) == wanted.token)?;
  let criteria = wanted.item_type == collection.item_type + 2;
  ensure(wanted.item_type == collection.item_type || criteria)?;
  let copies = small(&wanted.start)?;
  let limit = if collection.item_type == 2 {
    1
  } else {
    MAX_COPIES
  };
  ensure(wanted.start == wanted.end && copies > 0 && copies <= limit)?;
  ensure(wanted.recipient == Some(buyer))?;
  let fee_items = &items[1..];
  let fee_amounts = fee_items
    .iter()
    .map(|entry| {
      ensure(entry.recipient != Some(tx.from))?;
      weth_payment(entry)
    })
    .collect::<Option<Vec<_>>>()?;
  let token_id = accepted_token(wanted, criteria, array(resolvers)?)?;
  // An exact fraction of the offer.
  let numerator = small(uint(numerator)?)?;
  let denominator = small(uint(denominator)?)?;
  ensure(numerator > 0 && numerator <= denominator && denominator <= copies)?;
  ensure(order_type % 2 == 1 || numerator == denominator)?;
  let quantity = scale(copies, numerator, denominator)?;
  let total_wei = scale(offer_amount, numerator, denominator)?;
  let fees_scaled = fee_amounts
    .iter()
    .map(|amount| scale(*amount, numerator, denominator))
    .collect::<Option<Vec<_>>>()?;
  let fee_wei = fees_scaled
    .iter()
    .try_fold(0u128, |sum, amount| sum.checked_add(*amount))?;
  let scaled_fees = u256(fee_wei).checked_mul(U256::from_u64(10_000))?;
  let allowed = u256(total_wei).checked_mul(U256::from_u64(MAX_FEE_BPS))?;
  ensure(scaled_fees <= allowed && fee_wei < total_wei)?;
  ensure(signature_length_ok(bytes(signature)?.len()))?;
  let extra = bytes(extra_data)?.len();
  ensure(if order_type >= 2 {
    extra > 0 && extra <= MAX_EXTRA_DATA_BYTES
  } else {
    extra == 0
  })?;
  Some(Accept {
    collection: collection.address,
    token_id,
    quantity,
    total_wei,
    seller_wei: total_wei - fee_wei,
    fees: fee_items
      .iter()
      .zip(&fees_scaled)
      .map(|(entry, amount)| Some((entry.recipient?, *amount)))
      .collect::<Option<Vec<_>>>()?,
    buyer,
    order_type,
    criteria,
  })
}

/// Whether a fill's order offers WETH (a sale into an offer) rather than an
/// NFT (a buy).
fn fill_offers_weth(tx: &Transaction) -> Option<bool> {
  let values = buy_function()?.decode(&tx.data).ok()?;
  let advanced = tuple(values.first()?)?;
  let parameters = tuple(advanced.first()?)?;
  let offer = array(parameters.get(2)?)?;
  Some(item(offer.first()?)?.item_type == 1)
}

/// A checked approval for the OpenSea conduit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
  /// "currency" (WETH up to an amount), "token" (one ERC-721 token) or
  /// "collection" (all of an ERC-1155 collection).
  pub kind: &'static str,
  /// The approved contract: WETH or a table collection.
  pub contract: Address,
  /// The WETH amount (currency), else 0.
  pub amount_wei: u128,
  /// The token (token), else 0.
  pub token_id: U256,
}

/// Whether a call is an approval for the conduit on WETH or a table
/// collection (the market checks it); any other approval is left to the
/// transaction allow-list, which refuses it.
fn conduit_approval(tx: &Transaction) -> bool {
  let target = tx.to == address(WETH) || COLLECTIONS.iter().any(|c| address(c.address) == tx.to);
  let approval = calls(tx, approve_function()) || calls(tx, approve_all_function());
  target
    && approval
    && tx.data.len() >= 36
    && tx.data[4..16].iter().all(|b| *b == 0)
    && tx.data[16..36] == address(CONDUIT)
}

fn check_approval(tx: &Transaction) -> Option<Approval> {
  ensure(tx.value.is_zero())?;
  let collection = COLLECTIONS.iter().find(|c| address(c.address) == tx.to);
  if calls(tx, approve_all_function()) {
    // All of an ERC-1155 collection (listing several copies needs it).
    let values = approve_all_function()?.decode(&tx.data).ok()?;
    let [operator, approved] = values.as_slice() else {
      return None;
    };
    ensure(addr(operator)? == address(CONDUIT))?;
    ensure(matches!(approved, Abi::Bool(true)))?;
    ensure(collection?.item_type == 3)?;
    return Some(Approval {
      kind: "collection",
      contract: tx.to,
      amount_wei: 0,
      token_id: U256::ZERO,
    });
  }
  let values = approve_function()?.decode(&tx.data).ok()?;
  let [spender, amount] = values.as_slice() else {
    return None;
  };
  ensure(addr(spender)? == address(CONDUIT))?;
  let amount = uint(amount)?;
  if tx.to == address(WETH) {
    // A WETH amount, never unlimited.
    let amount = small(amount)?;
    ensure(amount > 0 && amount <= MAX_SPEND_WEI)?;
    return Some(Approval {
      kind: "currency",
      contract: tx.to,
      amount_wei: amount,
      token_id: U256::ZERO,
    });
  }
  // One ERC-721 token.
  ensure(collection?.item_type == 2)?;
  Some(Approval {
    kind: "token",
    contract: tx.to,
    amount_wei: 0,
    token_id: *amount,
  })
}

/// A checked trade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trade {
  Buy(Buy),
  Cancel(Cancel),
  Approve(Approval),
  Accept(Accept),
}

fn calls(tx: &Transaction, function: Option<&'static Function>) -> bool {
  function.is_some_and(|f| tx.data.len() >= 4 && tx.data[..4] == f.selector)
}

/// The trade a transaction is, `None` when the market does not check it (not
/// a call to Seaport nor an approval for the conduit on WETH or a table
/// collection, on the market's chain): the transaction allow-list decides
/// those.
pub fn check(tx: &Transaction) -> Option<Result<Trade, MarketProblem>> {
  if tx.chain_id != CHAIN_ID {
    return None;
  }
  if conduit_approval(tx) {
    return Some(
      check_approval(tx)
        .map(Trade::Approve)
        .ok_or(MarketProblem::Rule),
    );
  }
  if tx.to != address(SEAPORT) {
    return None;
  }
  let trade = if calls(tx, buy_function()) {
    if fill_offers_weth(tx) == Some(true) {
      check_accept(tx).map(Trade::Accept)
    } else {
      check_buy(tx).map(Trade::Buy)
    }
  } else if calls(tx, cancel_function()) {
    check_cancel(tx).map(Trade::Cancel)
  } else {
    return Some(Err(MarketProblem::Unknown));
  };
  Some(trade.ok_or(MarketProblem::Rule))
}

/// `check` in the transaction allow-list's terms: a buy is `market.buy`,
/// shown by the browser page as a purchase (high); a cancel is
/// `market.cancel` (normal: it can only end the sender's own order); an
/// approval is `market.approveCurrency`, `market.approveToken` (normal) or
/// `market.approveCollection` (high); a sale into an offer is
/// `market.accept` (high).
pub fn check_transaction(tx: &Transaction) -> Option<Result<Allowed, MarketProblem>> {
  check(tx).map(|result| {
    result.map(|trade| match trade {
      Trade::Buy(_) => Allowed {
        rule_id: "market.buy",
        risk: Risk::High,
      },
      Trade::Cancel(_) => Allowed {
        rule_id: "market.cancel",
        risk: Risk::Normal,
      },
      // All of a collection: the page warns and asks for a confirmation.
      Trade::Approve(approval) if approval.kind == "collection" => Allowed {
        rule_id: "market.approveCollection",
        risk: Risk::High,
      },
      Trade::Approve(approval) if approval.kind == "currency" => Allowed {
        rule_id: "market.approveCurrency",
        risk: Risk::Normal,
      },
      Trade::Approve(_) => Allowed {
        rule_id: "market.approveToken",
        risk: Risk::Normal,
      },
      // A sale: the page shows what goes and what comes, with a confirmation.
      Trade::Accept(_) => Allowed {
        rule_id: "market.accept",
        risk: Risk::High,
      },
    })
  })
}

#[cfg(test)]
mod tests {
  use super::super::contract::{self, parse_request, Problem};
  use super::super::forwarder::Forwarder;
  use super::*;

  const ORIGIN: &str = "http://localhost:6529";

  fn dump() -> Value {
    serde_json::from_str(include_str!("testdata/website-market.json")).unwrap()
  }

  fn vectors() -> Value {
    serde_json::from_str(include_str!("testdata/website-market-vectors.json")).unwrap()
  }

  fn hex_address(a: &Address) -> String {
    format!("0x{}", crypto::hex(a))
  }

  /// The host's table is the website's, and `marketOrders` is its hash.
  #[test]
  fn the_market_table_matches_the_website_dump() {
    let dump = dump();
    assert_eq!(
      transactions::canonical_json(&table()),
      transactions::canonical_json(&dump["canonical"])
    );
    assert_eq!(market_hash(), dump["sha256"].as_str().unwrap());
    assert_eq!(Forwarder::capabilities()["marketOrders"], market_hash());
    let buy = buy_function().unwrap();
    assert_eq!(buy.selector_hex(), "0xe7acab24");
  }

  /// Every website vector gets the website's verdict through the host's
  /// request parsing, and an accepted buy has the website's terms.
  #[test]
  fn website_market_vectors_get_the_same_verdict() {
    let v = vectors();
    let from = v["from"].as_str().unwrap();
    let vectors = v["transactions"].as_array().unwrap();
    assert!(vectors.len() >= 50);
    let mut names = std::collections::BTreeSet::new();
    let mut accepted = 0;
    for vector in vectors {
      let name = vector["name"].as_str().unwrap();
      assert!(names.insert(name), "duplicate vector name {name}");
      let chain_id = vector["chainId"].as_u64().unwrap();
      let input = json!({
        "method": "eth_sendTransaction",
        "params": [vector["tx"]],
        "address": from,
        "chainId": chain_id,
      });
      let got = parse_request(&input, &contract::ALLOWED_CHAIN_IDS, ORIGIN);
      let verdict = &vector["verdict"];
      if verdict["ok"] == true {
        let request = got.unwrap_or_else(|p| panic!("{name}: refused {p:?}"));
        let allowed = request.allowed.unwrap();
        let tx = Transaction {
          chain_id,
          from: address(from),
          to: address(vector["tx"]["to"].as_str().unwrap()),
          data: crypto::parse_hex_bytes(vector["tx"]["data"].as_str().unwrap()).unwrap(),
          value: U256::from_quantity(vector["tx"]["value"].as_str().unwrap(), true).unwrap(),
        };
        if let Some(Ok(Trade::Approve(approval))) = check(&tx) {
          assert!(allowed.rule_id.starts_with("market.approve"), "{name}");
          assert_eq!(verdict["action"], "approve", "{name}");
          assert_eq!(verdict["kind"], approval.kind, "{name}");
          assert_eq!(
            verdict["contract"],
            hex_address(&approval.contract),
            "{name}"
          );
          assert_eq!(
            verdict["amountWei"],
            approval.amount_wei.to_string(),
            "{name}"
          );
          assert_eq!(verdict["tokenId"], approval.token_id.to_dec(), "{name}");
          accepted += 1;
          continue;
        }
        let (collection, token_id, quantity, currency, total_wei) = match check(&tx) {
          Some(Ok(Trade::Buy(buy))) => {
            assert_eq!(allowed.rule_id, "market.buy", "{name}");
            assert_eq!(verdict["action"], "buy", "{name}");
            assert_eq!(verdict["sellerWei"], buy.seller_wei.to_string(), "{name}");
            assert_eq!(verdict["seller"], hex_address(&buy.seller), "{name}");
            assert_eq!(verdict["recipient"], hex_address(&buy.recipient), "{name}");
            assert_eq!(verdict["orderType"], buy.order_type, "{name}");
            let fees: Vec<Value> = buy
              .fees
              .iter()
              .map(|(r, a)| json!({ "recipient": hex_address(r), "amountWei": a.to_string() }))
              .collect();
            assert_eq!(verdict["fees"], Value::Array(fees), "{name}");
            (
              buy.collection,
              buy.token_id,
              buy.quantity,
              buy.currency,
              buy.total_wei,
            )
          }
          Some(Ok(Trade::Accept(accept))) => {
            assert_eq!(allowed.rule_id, "market.accept", "{name}");
            assert_eq!(verdict["action"], "accept", "{name}");
            assert_eq!(
              verdict["sellerWei"],
              accept.seller_wei.to_string(),
              "{name}"
            );
            assert_eq!(verdict["buyer"], hex_address(&accept.buyer), "{name}");
            assert_eq!(verdict["orderType"], accept.order_type, "{name}");
            assert_eq!(verdict["criteria"], accept.criteria, "{name}");
            let fees: Vec<Value> = accept
              .fees
              .iter()
              .map(|(r, a)| json!({ "recipient": hex_address(r), "amountWei": a.to_string() }))
              .collect();
            assert_eq!(verdict["fees"], Value::Array(fees), "{name}");
            (
              accept.collection,
              accept.token_id,
              accept.quantity,
              "WETH",
              accept.total_wei,
            )
          }
          Some(Ok(Trade::Cancel(cancel))) => {
            assert_eq!(allowed.rule_id, "market.cancel", "{name}");
            assert_eq!(verdict["action"], "cancel", "{name}");
            assert_eq!(verdict["side"], cancel.side, "{name}");
            (
              cancel.collection,
              cancel.token_id,
              cancel.quantity,
              cancel.currency,
              cancel.total_wei,
            )
          }
          other => panic!("{name}: not a trade: {other:?}"),
        };
        assert_eq!(verdict["collection"], collection, "{name}");
        assert_eq!(verdict["tokenId"], token_id.to_dec(), "{name}");
        assert_eq!(verdict["quantity"], quantity.to_string(), "{name}");
        assert_eq!(verdict["currency"], currency, "{name}");
        assert_eq!(verdict["totalWei"], total_wei.to_string(), "{name}");
        accepted += 1;
      } else {
        let expected = match verdict["problem"].as_str().unwrap() {
          "market-rule" => Problem::MarketRule,
          "unknown-transaction" => Problem::UnknownTransaction,
          other => panic!("{name}: unknown problem {other}"),
        };
        assert_eq!(got.err(), Some(expected), "{name}");
      }
    }
    assert!(accepted >= 22);
  }

  /// Every website order vector (listing and offer signatures) gets the
  /// website's verdict through the host's request parsing, and an accepted
  /// order has the website's terms.
  #[test]
  fn website_order_vectors_get_the_same_verdict() {
    let v = vectors();
    let from = v["from"].as_str().unwrap();
    let orders = v["orders"].as_array().unwrap();
    assert!(orders.len() >= 30);
    // The website checked these orders at this clock.
    let _clock = TestClock::at(v["now"].as_u64().unwrap());
    let mut accepted = 0;
    let mut digests = 0;
    for vector in orders {
      let name = vector["name"].as_str().unwrap();
      let typed = vector["typedData"].as_str().unwrap();
      let input = json!({
        "method": "eth_signTypedData_v4",
        "params": [from, typed],
        "address": from,
        "chainId": vector["chainId"],
      });
      let got = parse_request(&input, &contract::ALLOWED_CHAIN_IDS, ORIGIN);
      let verdict = &vector["verdict"];
      if verdict["ok"] == true {
        let request = got.unwrap_or_else(|p| panic!("{name}: refused {p:?}"));
        // The digest the host verifies the signature against is viem's.
        if let Some(digest) = vector["digest"].as_str() {
          assert_eq!(
            format!("0x{}", crypto::hex(&request.digest)),
            digest,
            "{name}"
          );
          digests += 1;
        }
        let parsed: Value = serde_json::from_str(typed).unwrap();
        let order = check_order(parsed["message"].as_object().unwrap(), &address(from))
          .unwrap_or_else(|p| panic!("{name}: {p:?}"));
        assert_eq!(verdict["action"], order.action, "{name}");
        assert_eq!(verdict["collection"], order.collection, "{name}");
        assert_eq!(verdict["tokenId"], order.token_id.to_dec(), "{name}");
        assert_eq!(verdict["quantity"], order.quantity.to_string(), "{name}");
        assert_eq!(verdict["currency"], order.currency, "{name}");
        assert_eq!(verdict["totalWei"], order.total_wei.to_string(), "{name}");
        assert_eq!(verdict["sellerWei"], order.seller_wei.to_string(), "{name}");
        assert_eq!(verdict["orderType"], order.order_type, "{name}");
        assert_eq!(verdict["startTime"], order.start_time.to_dec(), "{name}");
        assert_eq!(verdict["endTime"], order.end_time.to_dec(), "{name}");
        let fees: Vec<Value> = order
          .fees
          .iter()
          .map(|(r, a)| json!({ "recipient": hex_address(r), "amountWei": a.to_string() }))
          .collect();
        assert_eq!(verdict["fees"], Value::Array(fees), "{name}");
        accepted += 1;
      } else {
        // The host's own verdict where the vector names one: it refuses
        // typed data it cannot hash before any schema check.
        let problem = vector["hostProblem"]
          .as_str()
          .or(verdict["problem"].as_str())
          .unwrap();
        let expected = match problem {
          // The page words a clock-only refusal apart; the host refuses it
          // as any other market rule.
          "market-rule" | "market-clock" => Problem::MarketRule,
          "wrong-wallet" => Problem::WrongWallet,
          "unknown-typed-data" => Problem::UnknownTypedData,
          "unhashable-typed-data" => Problem::UnhashableTypedData,
          other => panic!("{name}: unknown problem {other}"),
        };
        assert_eq!(got.err(), Some(expected), "{name}");
      }
    }
    assert!(accepted >= 11);
    assert!(digests >= 10);
  }

  /// A listing or offer must be live now: one that starts later than the
  /// clock's skew, or ends later than 30 days from now, is refused.
  #[test]
  fn orders_start_by_the_clock() {
    let v = vectors();
    let from = v["from"].as_str().unwrap();
    let order = |name: &str| {
      let vector = v["orders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["name"] == name)
        .unwrap();
      let parsed: Value = serde_json::from_str(vector["typedData"].as_str().unwrap()).unwrap();
      parsed["message"].as_object().unwrap().clone()
    };
    let now = v["now"].as_u64().unwrap();
    let listing = order("list-gradient");
    let clock = TestClock::at(now);
    assert!(check_order(&listing, &address(from)).is_ok());
    // The same order checked two years earlier would start in the future.
    clock.set(now - 63_072_000);
    assert_eq!(
      check_order(&listing, &address(from)),
      Err(OrderProblem::Rule)
    );
    // An unreadable clock (0) refuses every order.
    clock.set(0);
    assert_eq!(
      check_order(&listing, &address(from)),
      Err(OrderProblem::Rule)
    );
  }

  #[test]
  fn signature_lengths() {
    for ok in [64, 65, 67 + 32, 68 + 32, 67 + 32 * 24, 68 + 32 * 24] {
      assert!(signature_length_ok(ok), "{ok}");
    }
    for bad in [0, 63, 66, 67, 68, 69, 67 + 31, 67 + 32 * 25, 68 + 32 * 25] {
      assert!(!signature_length_ok(bad), "{bad}");
    }
  }

  #[test]
  fn scaling_is_exact_or_refused() {
    assert_eq!(scale(250, 2, 5), Some(100));
    assert_eq!(scale(251, 2, 5), None);
    assert_eq!(scale(u128::MAX, 2, 1), None);
  }

  /// Only Seaport on chain 1 is a trade; every other transaction goes to
  /// the transaction allow-list unchanged.
  #[test]
  fn only_seaport_on_mainnet_is_a_trade() {
    let tx = |chain_id, to: &str| Transaction {
      chain_id,
      from: address("0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266"),
      to: address(to),
      data: vec![0xe7, 0xac, 0xab, 0x24],
      value: U256::ZERO,
    };
    assert_eq!(check(&tx(11_155_111, SEAPORT)), None);
    assert_eq!(check(&tx(1, WETH)), None);
    assert_eq!(check(&tx(1, SEAPORT)), Some(Err(MarketProblem::Rule)));
  }
}
