// Makes tx-request-vectors.json for wallet/tests.rs: eth_sendTransaction
// requests as the page sends them (the request shape: extra keys, non-canonical
// text, size, wrong address or chain) and the expected host answer, plus
// calldata cases. Calldata comes from viem's encodeFunctionData, independent of
// the host's abi.rs. The allow-list verdicts themselves are checked against the
// website's own vectors (website-transactions.json, gen-website-vectors.ts
// txvectors); this file covers the host's request contract around them.
//   WEBSITE_DIR=<6529seize-frontend checkout> node gen-tx-vectors.mjs > tx-request-vectors.json
// Addresses: the public Hardhat/Anvil development accounts 1-3 (never funded).
import { createRequire } from "node:module";
const require = createRequire(`${process.env.WEBSITE_DIR}/package.json`);
const { encodeFunctionData, parseAbi, parseEther, toHex } = require("viem");

const FROM = "0x70997970c51812dc3a010c7d01b50e0d17dc79c8";
const OTHER = "0x3c44cdddb6a900fa2b585dd299e03d12fa4293bc";
const THIRD = "0x90f79bf6eb2c4f870365e785982e1f101e93b906";
const ZERO = "0x0000000000000000000000000000000000000000";
const ANY = "0x8888888888888888888888888888888888888888";
const MEMES = "0x33fd426905f149f8376e227d0c9d3340aad17af1";
const GRADIENT = "0x0c58ef43ff3032005e472cb5709f8908acb00205";
const DELEGATION = "0x2202cb9c00487e7e8ef21e6d8e914b32e709f43d";
const CLAIM = "0x26bbea7803dcac346d5f5f135b57cf2c752a02be";
const SEPOLIA_CREATOR = "0xb84170c1073c7292ed108c3f0d1d2a1f304caa2c";
const MINTER = "0x6113fd2c91514e84e6149c6ede47f2e09545253a";
const SEPOLIA_MINTER = "0xada9027eaf134038d3731f677241c4351b799eb4";
const SUBS = "0xcaac2b43b1b40edbfaddb5aebde9a90a27e1a3be";
const NEVER = 64060588800n;

const abi = parseAbi([
  "function registerDelegationAddress(address _collectionAddress,address _delegationAddress,uint256 _expiryDate,uint256 _useCase,bool _allTokens,uint256 _tokenId)",
  "function registerDelegationAddressUsingSubDelegation(address _delegatorAddress,address _collectionAddress,address _delegationAddress,uint256 _expiryDate,uint256 _useCase,bool _allTokens,uint256 _tokenId)",
  "function updateDelegationAddress(address _collectionAddress,address _olddelegationAddress,address _newdelegationAddress,uint256 _expiryDate,uint256 _useCase,bool _allTokens,uint256 _tokenId)",
  "function batchDelegations(address[] _collectionAddresses,address[] _delegationAddresses,uint256[] _expiryDates,uint256[] _useCases,bool[] _allTokens,uint256[] _tokenIds)",
  "function revokeDelegationAddress(address _collectionAddress,address _delegationAddress,uint256 _useCase)",
  "function revokeDelegationAddressUsingSubdelegation(address _delegatorAddress,address _collectionAddress,address _delegationAddress,uint256 _useCase)",
  "function batchRevocations(address[] _collectionAddresses,address[] _delegationAddresses,uint256[] _useCases)",
  "function setCollectionLock(address _collectionAddress,bool _status)",
  "function setCollectionUsecaseLock(address _collectionAddress,uint256 _useCase,bool _status)",
  "function setGlobalLock(bool _status)",
  "function mint(address creatorContractAddress,uint256 instanceId,uint32 mintIndex,bytes32[] merkleProof,address mintFor)",
  "function mintBatch(address creatorContractAddress,uint256 instanceId,uint16 mintCount,uint32[] mintIndices,bytes32[][] merkleProofs,address mintFor)",
  "function mintProxy(address creatorContractAddress,uint256 instanceId,uint16 mintCount,uint32[] mintIndices,bytes32[][] merkleProofs,address mintFor)",
  "function approve(address to,uint256 amount)",
  "function burnOrSwapExternalToMint(address _erc721Collection,uint256 _burnCollectionID,uint256 _tokenId,uint256 _mintCollectionID,string _tokenData,bytes32[] merkleProof,uint256 _saltfun_o)",
]);
const nextgenAbi = parseAbi([
  "function mint(uint256 _collectionID,uint256 _numberOfTokens,uint256 _maxAllowance,string _tokenData,address _mintTo,bytes32[] merkleProof,address _delegator,uint256 _saltfun_o)",
]);

const call = (functionName, args, a = abi) => encodeFunctionData({ abi: a, functionName, args });
const qty = (wei) => toHex(wei);
const tx = (to, data, value = 0n, chainId = 1, extra = {}) => ({
  method: "eth_sendTransaction",
  params: [{ from: FROM, to, data, value: qty(value), ...extra }],
  address: FROM,
  chainId,
});
const ok = (rule, risk) => ({ ok: true, rule, risk });
const no = (code, reason) => ({ ok: false, code, reason });
const refusedRule = no("refused", "transaction-rule");
const unknown = no("refused", "unknown-transaction");
const invalid = no("invalid", "invalid-params");

const reg = (collection, delegate, expiry, useCase, all, tokenId) =>
  call("registerDelegationAddress", [collection, delegate, expiry, useCase, all, tokenId]);
const proof = (n) => Array.from({ length: n }, (_, i) => `0x${(i + 1).toString(16).padStart(64, "0")}`);
const ng = (count, tokenData, mintTo, delegator) =>
  call("mint", [7n, count, 0n, tokenData, mintTo, [], delegator, 1n], nextgenAbi);

const v = [];
const add = (name, request, expect) => v.push({ name, request, expect });

// Delegation (mainnet).
add("register, normal use case", tx(DELEGATION, reg(MEMES, OTHER, NEVER, 4n, true, 0n)), ok("delegation.register", "normal"));
add("register, consolidation is high", tx(DELEGATION, reg(ANY, OTHER, NEVER, 999n, true, 0n)), ok("delegation.register", "high"));
add("register, one token", tx(DELEGATION, reg(GRADIENT, OTHER, 1800000000n, 5n, false, 42n)), ok("delegation.register", "normal"));
add("register, collection off the list", tx(DELEGATION, reg(OTHER, THIRD, NEVER, 4n, true, 0n)), refusedRule);
add("register, delegate is from", tx(DELEGATION, reg(MEMES, FROM, NEVER, 4n, true, 0n)), refusedRule);
add("register, delegate is zero", tx(DELEGATION, reg(MEMES, ZERO, NEVER, 4n, true, 0n)), refusedRule);
add("register, expiry too late", tx(DELEGATION, reg(MEMES, OTHER, NEVER + 1n, 4n, true, 0n)), refusedRule);
add("register, use case 18", tx(DELEGATION, reg(MEMES, OTHER, NEVER, 18n, true, 0n)), refusedRule);
add("register, token id with all tokens", tx(DELEGATION, reg(MEMES, OTHER, NEVER, 4n, true, 3n)), refusedRule);
add("register, with value", tx(DELEGATION, reg(MEMES, OTHER, NEVER, 4n, true, 0n), 1n), refusedRule);
add("register, on Sepolia", tx(DELEGATION, reg(MEMES, OTHER, NEVER, 4n, true, 0n), 0n, 11155111), unknown);
add(
  "register as manager",
  tx(DELEGATION, call("registerDelegationAddressUsingSubDelegation", [THIRD, MEMES, OTHER, NEVER, 4n, true, 0n])),
  ok("delegation.registerAsManager", "high"),
);
add(
  "register as manager, delegator is from",
  tx(DELEGATION, call("registerDelegationAddressUsingSubDelegation", [FROM, MEMES, OTHER, NEVER, 4n, true, 0n])),
  refusedRule,
);
add(
  "update",
  tx(DELEGATION, call("updateDelegationAddress", [MEMES, THIRD, OTHER, NEVER, 5n, true, 0n])),
  ok("delegation.update", "normal"),
);
add(
  "update, new delegate is from",
  tx(DELEGATION, call("updateDelegationAddress", [MEMES, THIRD, FROM, NEVER, 5n, true, 0n])),
  refusedRule,
);
const batch = (n, overrides = {}) => {
  const a = {
    c: Array(n).fill(MEMES), d: Array(n).fill(OTHER), e: Array(n).fill(NEVER),
    u: Array(n).fill(4n), all: Array(n).fill(true), t: Array(n).fill(0n), ...overrides,
  };
  return call("batchDelegations", [a.c, a.d, a.e, a.u, a.all, a.t]);
};
add("batch register, two", tx(DELEGATION, batch(2, { u: [4n, 5n] })), ok("delegation.batchRegister", "normal"));
add("batch register, one high element", tx(DELEGATION, batch(2, { u: [4n, 2n] })), ok("delegation.batchRegister", "high"));
add("batch register, per-element token rule", tx(DELEGATION, batch(2, { all: [true, false], t: [0n, 9n] })), ok("delegation.batchRegister", "normal"));
add("batch register, token id with all tokens", tx(DELEGATION, batch(2, { all: [false, true], t: [9n, 9n] })), refusedRule);
add("batch register, six", tx(DELEGATION, batch(6)), refusedRule);
add("batch register, empty", tx(DELEGATION, batch(0)), refusedRule);
add("batch register, lengths differ", tx(DELEGATION, batch(2, { d: [OTHER] })), refusedRule);
add("batch register, a zero delegate", tx(DELEGATION, batch(2, { d: [OTHER, ZERO] })), refusedRule);
add("revoke", tx(DELEGATION, call("revokeDelegationAddress", [MEMES, OTHER, 4n])), ok("delegation.revoke", "normal"));
add("revoke, use case off the list", tx(DELEGATION, call("revokeDelegationAddress", [MEMES, OTHER, 1000n])), refusedRule);
add(
  "revoke as manager",
  tx(DELEGATION, call("revokeDelegationAddressUsingSubdelegation", [THIRD, MEMES, OTHER, 4n])),
  ok("delegation.revokeAsManager", "normal"),
);
add(
  "revoke as manager, collection off the list",
  tx(DELEGATION, call("revokeDelegationAddressUsingSubdelegation", [THIRD, OTHER, OTHER, 4n])),
  refusedRule,
);
add(
  "batch revoke, use case off the list",
  tx(DELEGATION, call("batchRevocations", [[MEMES], [OTHER], [18n]])),
  refusedRule,
);
add(
  "batch revoke",
  tx(DELEGATION, call("batchRevocations", [[MEMES, ANY, GRADIENT], [OTHER, OTHER, THIRD], [4n, 999n, 1n]])),
  ok("delegation.batchRevoke", "normal"),
);
add("lock collection", tx(DELEGATION, call("setCollectionLock", [MEMES, true])), ok("delegation.lockCollection", "normal"));
add("lock use case", tx(DELEGATION, call("setCollectionUsecaseLock", [ANY, 998n, false])), ok("delegation.lockUseCase", "normal"));
add("global lock is not allowed", tx(DELEGATION, call("setGlobalLock", [true])), unknown);
add("no calldata to the delegation contract", tx(DELEGATION, "0x"), unknown);
add("three bytes of calldata", tx(DELEGATION, "0x2a243c"), unknown);

// Manifold lazy claim (The Memes).
const mint = (creator, n, mintFor) => call("mint", [creator, 12n, 3, proof(n), mintFor]);
add("memes mint", tx(CLAIM, mint(MEMES, 4, FROM), parseEther("0.06529")), ok("memes.mint", "normal"));
add("memes mint for someone else is high", tx(CLAIM, mint(MEMES, 0, OTHER), parseEther("0.06529")), ok("memes.mint", "high"));
add("memes mint on Sepolia", tx(CLAIM, mint(SEPOLIA_CREATOR, 0, FROM), parseEther("0.01"), 11155111), ok("memes.mint", "normal"));
add("memes mint, mainnet creator on Sepolia", tx(CLAIM, mint(MEMES, 0, FROM), parseEther("0.01"), 11155111), refusedRule);
add("memes mint, other creator", tx(CLAIM, mint(GRADIENT, 0, FROM), parseEther("0.06529")), refusedRule);
add("memes mint, no value", tx(CLAIM, mint(MEMES, 0, FROM), 0n), refusedRule);
add("memes mint, value above the cap", tx(CLAIM, mint(MEMES, 0, FROM), parseEther("0.2") + 1n), refusedRule);
add("memes mint, at the cap", tx(CLAIM, mint(MEMES, 0, FROM), parseEther("0.2")), ok("memes.mint", "normal"));
add("memes mint, proof too long", tx(CLAIM, mint(MEMES, 33, FROM), parseEther("0.06529")), refusedRule);
add("memes mint, zero recipient", tx(CLAIM, mint(MEMES, 0, ZERO), parseEther("0.06529")), refusedRule);
const mintBatch = (fn, count, indices, proofs, mintFor) => call(fn, [MEMES, 12n, count, indices, proofs, mintFor]);
add("memes mint batch, public", tx(CLAIM, mintBatch("mintBatch", 3, [], [], FROM), parseEther("0.3")), ok("memes.mintBatch", "normal"));
add(
  "memes mint batch, allowlist",
  tx(CLAIM, mintBatch("mintBatch", 2, [1, 2], [proof(3), proof(3)], FROM), parseEther("0.13058")),
  ok("memes.mintBatch", "normal"),
);
add("memes mint batch, count 0", tx(CLAIM, mintBatch("mintBatch", 0, [], [], FROM), 1n), refusedRule);
add("memes mint batch, count 101", tx(CLAIM, mintBatch("mintBatch", 101, [], [], FROM), 1n), refusedRule);
add("memes mint batch, above count times the cap", tx(CLAIM, mintBatch("mintBatch", 3, [], [], FROM), parseEther("0.6") + 1n), refusedRule);
add("memes mint batch, proofs and indices differ", tx(CLAIM, mintBatch("mintBatch", 2, [1, 2], [proof(1)], FROM), parseEther("0.1")), refusedRule);
add("memes mint proxy", tx(CLAIM, mintBatch("mintProxy", 1, [], [], OTHER), parseEther("0.06529")), ok("memes.mintProxy", "high"));
add("memes mint proxy for yourself", tx(CLAIM, mintBatch("mintProxy", 1, [], [], FROM), parseEther("0.06529")), refusedRule);

// NextGen minter.
add("nextgen mint", tx(MINTER, ng(2n, "", FROM, ZERO), parseEther("0.2")), ok("nextgen.mint", "normal"));
add("nextgen mint, free", tx(MINTER, ng(1n, "", FROM, ZERO), 0n), ok("nextgen.mint", "normal"));
add("nextgen mint, token data text", tx(MINTER, ng(1n, '{"spots":1}', FROM, ZERO), parseEther("0.1")), ok("nextgen.mint", "normal"));
add("nextgen mint, to another wallet", tx(MINTER, ng(1n, "", OTHER, ZERO), parseEther("0.1")), ok("nextgen.mint", "high"));
add("nextgen mint, as a delegate", tx(MINTER, ng(1n, "", FROM, THIRD), parseEther("0.1")), ok("nextgen.mint", "high"));
add("nextgen mint on Sepolia", tx(SEPOLIA_MINTER, ng(1n, "", FROM, ZERO), parseEther("0.1"), 11155111), ok("nextgen.mint", "normal"));
add("nextgen mint, zero tokens", tx(MINTER, ng(0n, "", FROM, ZERO), 0n), refusedRule);
add("nextgen mint, above tokens times 1 ETH", tx(MINTER, ng(2n, "", FROM, ZERO), parseEther("2") + 1n), refusedRule);
add("nextgen mint, hidden character in token data", tx(MINTER, ng(1n, "a​b", FROM, ZERO), parseEther("0.1")), refusedRule);
add("nextgen mint, token data with a leading space", tx(MINTER, ng(1n, " a", FROM, ZERO), parseEther("0.1")), refusedRule);
add("nextgen mint, token data too long", tx(MINTER, ng(1n, "a".repeat(1025), FROM, ZERO), parseEther("0.1")), refusedRule);
add(
  "burn to mint is not allowed",
  tx(MINTER, call("burnOrSwapExternalToMint", [MEMES, 1n, 2n, 3n, "", [], 4n]), 0n),
  unknown,
);

// Subscriptions top-up.
add("top up", tx(SUBS, "0x", parseEther("0.06529")), ok("subscriptions.topUp", "normal"));
add("top up, above 1 ETH is high", tx(SUBS, "0x", parseEther("1") + 1n), ok("subscriptions.topUp", "high"));
add("top up, 10 ETH", tx(SUBS, "0x", parseEther("10")), ok("subscriptions.topUp", "high"));
add("top up, above 10 ETH", tx(SUBS, "0x", parseEther("10") + 1n), refusedRule);
add("top up, nothing", tx(SUBS, "0x", 0n), refusedRule);
add("top up, with calldata", tx(SUBS, "0x00", parseEther("0.06529")), unknown);
add("top up on Sepolia", tx(SUBS, "0x", parseEther("0.06529"), 11155111), unknown);

// Approvals and other contracts.
add("approve on The Memes", tx(MEMES, call("approve", [OTHER, 1n])), unknown);

// Strict encoding.
const good = reg(MEMES, OTHER, NEVER, 4n, true, 0n);
const dirtyBool = good.slice(0, 2 + 8 + 64 * 4) + "0".repeat(63) + "2" + good.slice(2 + 8 + 64 * 5);
add("register, bool written as 2", tx(DELEGATION, dirtyBool), refusedRule);
add("register, trailing byte", tx(DELEGATION, `${good}00`), refusedRule);
add("register, dirty address padding", tx(DELEGATION, `${good.slice(0, 10)}01${good.slice(12)}`), refusedRule);
add("register, cut short", tx(DELEGATION, good.slice(0, -2)), refusedRule);

// The request shape.
const topUp = () => tx(SUBS, "0x", parseEther("0.06529"));
const edit = (name, fn, expect) => {
  const r = topUp();
  fn(r);
  add(name, r, expect);
};
for (const key of ["gas", "gasPrice", "maxFeePerGas", "maxPriorityFeePerGas", "nonce", "type", "accessList", "chainId", "input"]) {
  edit(`a ${key} key`, (r) => { r.params[0][key] = "0x1"; }, invalid);
}
edit("no value key", (r) => { delete r.params[0].value; }, invalid);
edit("no data key", (r) => { delete r.params[0].data; }, invalid);
edit("no to (contract creation)", (r) => { delete r.params[0].to; }, invalid);
edit("to null", (r) => { r.params[0].to = null; }, invalid);
edit("checksummed to", (r) => { r.params[0].to = "0xCaAc2b43b1b40eDBFAdDB5aebde9A90a27E1A3be"; }, invalid);
edit("value with a leading zero", (r) => { r.params[0].value = "0x0e7f3e1c8fd4a000"; }, invalid);
edit("value in upper case", (r) => { r.params[0].value = "0xE7F3E1C8FD4A000"; }, invalid);
edit("value as a number", (r) => { r.params[0].value = 1; }, invalid);
edit("value above 2^256-1", (r) => { r.params[0].value = `0x1${"0".repeat(64)}`; }, invalid);
edit("data with an odd length", (r) => { r.params[0].data = "0x0"; }, invalid);
edit("data in upper case", (r) => { r.params[0].to = DELEGATION; r.params[0].data = good.toUpperCase().replace("0X", "0x"); }, invalid);
edit("two transactions", (r) => { r.params.push({ ...r.params[0] }); }, invalid);
edit("params is the object", (r) => { r.params = r.params[0]; }, invalid);
edit("context with a transaction", (r) => { r.context = "x"; }, invalid);
edit("from is another wallet", (r) => { r.params[0].from = OTHER; }, no("invalid", "wrong-address"));
edit("from in upper case", (r) => { r.params[0].from = FROM.toUpperCase().replace("0X", "0x"); }, invalid);
edit("chain 5", (r) => { r.chainId = 5; }, no("wrong-chain", "wrong-chain"));
edit("data above 10 KiB", (r) => { r.params[0].data = `0x${"00".repeat(10 * 1024 + 1)}`; }, no("invalid", "too-large"));
add("data of exactly 10 KiB to a rule without calldata", tx(SUBS, `0x${"00".repeat(10 * 1024)}`, 1n), unknown);

console.log(JSON.stringify({ from: FROM, vectors: v }, null, 2));
