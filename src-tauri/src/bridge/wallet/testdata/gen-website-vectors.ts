// Makes website-schemas.json, website-typed-data.json, website-messages.json,
// website-tx-rules.json, website-transactions.json, website-safetx.json,
// website-safetx-vectors.json, website-network.json, website-network-vectors.json,
// website-market.json and website-market-vectors.json for wallet/tests.rs from the
// website's own sources
// (the transaction rules from lib/desktop/wallet-transactions/, Wallet Complete
// steps 2 and 4 and provenance publishing; the SafeTx table and vectors from
// lib/desktop/wallet-safe-tx/, step 3; the 6529 Network table and vectors from
// lib/desktop/wallet-network/, rc.5; SettlementRequest and the settle lanes, rc.6; the
// market table and vectors from lib/desktop/wallet-market/, rc.6 trades; the
// post-quantum enrolment of encrypted chats from lib/e2ee/pq/records.ts, D258(b)).
// The website keeps byte-identical copies of
// the last four under __tests__/fixtures/ (its tests rewrite them with
// UPDATE_DESKTOP_TX_FIXTURES=1), so copying those files is equivalent.
// Copy this file into a checkout of that branch (with its dependencies) and run it with
// the website's tsx and placeholder public endpoints (no secrets are involved):
//   export PUBLIC_RUNTIME='{"ALLOWLIST_API_ENDPOINT":"https://allowlist.example","API_ENDPOINT":"https://api.6529.io","BASE_ENDPOINT":"https://6529.io","IPFS_GATEWAY_ENDPOINT":"https://ipfs.example"}'
//   npx tsx gen-website-vectors.ts schemas  > website-schemas.json
//   npx tsx gen-website-vectors.ts typed    > website-typed-data.json
//   npx tsx gen-website-vectors.ts messages > website-messages.json
//   npx tsx gen-website-vectors.ts txrules   > website-tx-rules.json
//   npx tsx gen-website-vectors.ts txvectors > website-transactions.json
//   npx tsx gen-website-vectors.ts safetx    > website-safetx.json
//   npx tsx gen-website-vectors.ts safetxvectors > website-safetx-vectors.json
//   npx tsx gen-website-vectors.ts network > website-network.json
//   npx tsx gen-website-vectors.ts networkvectors > website-network-vectors.json
//   npx tsx gen-website-vectors.ts market > website-market.json
//   npx tsx gen-website-vectors.ts marketvectors > website-market-vectors.json
// Keys: the public Hardhat/Anvil development account 1 (never funded).
import { getTypesForEIP712Domain, hashTypedData, serializeTypedData } from "viem";
import { privateKeyToAccount } from "viem/accounts";
import { DESKTOP_GRANT_ORIGIN } from "@/components/e2ee/e2eePlatform";
import {
  APP_GRANT_DOMAIN,
  APP_GRANT_DOMAIN_V2,
  APP_GRANT_PRIMARY_TYPE,
  APP_GRANT_TYPES,
  APP_GRANT_TYPES_V2,
  buildAppGrantTypedData,
} from "@/lib/device-signing/app-grant";
import {
  buildGrant,
  buildGrantTypedData,
  GRANT_DOMAIN,
  GRANT_DOMAIN_V2,
  GRANT_PRIMARY_TYPE,
  GRANT_TYPES,
  GRANT_TYPES_V2,
} from "@/lib/e2ee/grant";
import {
  PROFILE_CMS_PUBLISH_DOMAIN_NAME,
  PROFILE_CMS_PUBLISH_DOMAIN_VERSION,
  PROFILE_CMS_PUBLISH_EIP712_TYPES,
  PROFILE_CMS_PUBLISH_PRIMARY_TYPE,
} from "@/lib/profile-cms/builder/publish";
import { MEMES_SUBMISSION_DOMAIN, MEMES_SUBMISSION_TYPES } from "@/services/wallet-signatures/memes-submission-signature";
import { buildStructuredWalletSignatureMessage } from "@/services/wallet-signatures/structured-wallet-signatures";
import { canonicalTransactionRulesJson } from "@/lib/desktop/wallet-transactions";
import { buildWalletTransactionVectors, VECTOR_FROM } from "@/__tests__/fixtures/desktop-wallet-transactions/vectors";
import { canonicalSafeTxJson, walletSafeTxHash } from "@/lib/desktop/wallet-safe-tx/hash";
import { buildSafeTxVectors, SAFE_TX_SIGNER } from "@/__tests__/fixtures/desktop-wallet-safe-tx/vectors";
import { canonicalNetworkJson, walletNetworkHash } from "@/lib/desktop/wallet-network/table";
import {
  PQ_DOMAIN,
  PQ_ENROLMENT_PRIMARY_TYPE,
  PQ_ENROLMENT_TYPES,
  PQ_STATEMENT,
} from "@/lib/e2ee/pq/records";
import {
  buildNetworkVectors,
  NETWORK_SETTLE_LANE_VECTORS,
  NETWORK_VECTOR_ID,
  NETWORK_VECTOR_NOW,
  NETWORK_VECTOR_WALLET,
} from "@/__tests__/fixtures/desktop-wallet-network/vectors";
import { canonicalMarketJson, walletMarketHash } from "@/lib/desktop/wallet-market/table";
import { buildMarketVectors, MARKET_VECTOR_FROM, MARKET_VECTOR_NOW } from "@/__tests__/fixtures/desktop-wallet-market/vectors";

const wallet = privateKeyToAccount("0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d");
const ORIGIN = "http://localhost:6529";

function schemas() {
  return {
    DESKTOP_GRANT_ORIGIN,
    grant: { primaryType: GRANT_PRIMARY_TYPE, v1: { domain: GRANT_DOMAIN, types: GRANT_TYPES }, v2: { domain: GRANT_DOMAIN_V2, types: GRANT_TYPES_V2 } },
    appGrant: { primaryType: APP_GRANT_PRIMARY_TYPE, v1: { domain: APP_GRANT_DOMAIN, types: APP_GRANT_TYPES }, v2: { domain: APP_GRANT_DOMAIN_V2, types: APP_GRANT_TYPES_V2 } },
    memes: { primaryType: "MemeCardSubmission", domain: MEMES_SUBMISSION_DOMAIN, types: MEMES_SUBMISSION_TYPES },
    profileCms: { primaryType: PROFILE_CMS_PUBLISH_PRIMARY_TYPE, name: PROFILE_CMS_PUBLISH_DOMAIN_NAME, version: PROFILE_CMS_PUBLISH_DOMAIN_VERSION, types: PROFILE_CMS_PUBLISH_EIP712_TYPES },
    pqEnrolment: { primaryType: PQ_ENROLMENT_PRIMARY_TYPE, domain: PQ_DOMAIN, types: PQ_ENROLMENT_TYPES, statement: PQ_STATEMENT },
  };
}

async function typed() {
  const addr = wallet.address.toLowerCase();
  const ser = (v: any) =>
    serializeTypedData({ ...v, types: { EIP712Domain: getTypesForEIP712Domain({ domain: v.domain }), ...v.types } } as any);
  const e2ee = buildGrantTypedData(buildGrant({ wallet: addr, deviceKey: "0x" + "22".repeat(32), issuedAtSeconds: 1_800_000_000, origin: "6529 Desktop" }));
  const app = buildAppGrantTypedData({ wallet: addr, deviceKeyHex: "0x" + "33".repeat(32), scopes: ["post"], mls: { deviceKeyHex: "0x" + "44".repeat(32), ciphersuites: [78] }, issuedAtSeconds: 1_800_000_000, expiresAtSeconds: 1_815_552_000, origin: "6529 Desktop" });
  const { EIP712Domain: _d, ...memesTypes } = MEMES_SUBMISSION_TYPES as any;
  const memes = { domain: MEMES_SUBMISSION_DOMAIN, types: memesTypes, primaryType: "MemeCardSubmission", message: {
    Action: "Submit artwork to The Memes", Artwork: "Test", Destination: "Wave Test", Agreement: "I agree", Notice: "Notice text", ExpiresAt: "2027-01-01T00:00:00.000Z",
    Verification: { Wallet: wallet.address, WaveId: "w-1", Audience: "api.6529.io", Origin: ORIGIN, IssuedAt: "2026-11-14T00:00:00.000Z", Nonce: "n-1", PayloadHash: "0x" + "55".repeat(32), TermsHash: "0x" + "66".repeat(32) } } };
  const cms = { domain: { name: PROFILE_CMS_PUBLISH_DOMAIN_NAME, version: PROFILE_CMS_PUBLISH_DOMAIN_VERSION, chainId: 1 }, types: PROFILE_CMS_PUBLISH_EIP712_TYPES, primaryType: PROFILE_CMS_PUBLISH_PRIMARY_TYPE, message: {
    action: "publish", profileId: "p-1", handle: "punk", packageId: "pk-1", version: 3n, draftId: "d-1", payloadHash: "ph", packageHash: "pkh", primaryPath: "/", storageProvider: "arweave", storageUri: "ar://x", storageContentHash: "ch", deadline: 1_800_000_600_000n } };
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries({ e2eeGrant: e2ee, appGrant: app, memesSubmission: memes, profileCms: cms })) {
    out[k] = { payload: ser(v), digest: hashTypedData(v as any), signature: await wallet.signTypedData(v as any) };
  }
  return out;
}

function messages() {
  const common = { address: wallet.address, audience: "api.6529.io", domain: "localhost:6529", clientOrigin: ORIGIN, nonce: "7f8e1a52-5c1e-4d55-9a49-7f4a2c6f0b11", issuedAt: new Date("2026-11-14T00:00:00.000Z") };
  const build = (p: any) => buildStructuredWalletSignatureMessage({ ...common, ...p }).message;
  return {
    createDrop: build({ kind: "action", action: "create_drop", payloadHash: "a".repeat(64), purpose: "Sign this message to create a 6529 drop." }),
    addRememe: build({ kind: "action", action: "add_rememe", payloadHash: "b".repeat(64), purpose: "Sign this message to add a 6529 ReMeme." }),
    nextgenAdmin: build({ kind: "action", action: "nextgen_admin", payloadHash: "c".repeat(64), purpose: "Sign this message to perform a 6529 NextGen admin action." }),
    authentication: build({ kind: "authentication", action: "login", sessionType: "first_party_web", purpose: "Sign in to 6529." }),
    actionLogin: build({ kind: "action", action: "login", purpose: "Sign in." }),
  };
}

(async () => {
  const which = process.argv[2];
  // The transaction table exactly as the website hashes it (transactions.rs compares
  // its table with this and hashes the same canonical JSON).
  const txrules = () => JSON.parse(canonicalTransactionRulesJson());
  // The website's shared transaction vectors (its own test asserts each one).
  const txvectors = () => ({ from: VECTOR_FROM, vectors: buildWalletTransactionVectors() });
  // The SafeTx table exactly as the website hashes it, with that hash.
  const safetx = () => ({ sha256: walletSafeTxHash(), canonical: JSON.parse(canonicalSafeTxJson()) });
  // The website's shared SafeTx vectors (its own test asserts each one).
  const safetxvectors = () => ({ signer: SAFE_TX_SIGNER, vectors: buildSafeTxVectors() });
  // The 6529 Network table for the production network (the host's NETWORK_ID), with its hash.
  const network = () => ({ sha256: walletNetworkHash(NETWORK_VECTOR_ID), canonical: JSON.parse(canonicalNetworkJson(NETWORK_VECTOR_ID)) });
  // The website's shared 6529 Network vectors (its own test asserts each one), and the
  // decision-id-to-settle-lane rows.
  const networkvectors = () => ({ wallet: NETWORK_VECTOR_WALLET, networkId: NETWORK_VECTOR_ID, now: NETWORK_VECTOR_NOW, vectors: buildNetworkVectors(), settleLanes: NETWORK_SETTLE_LANE_VECTORS });
  // The market table (trades) exactly as the website hashes it, with that hash.
  const market = () => ({ sha256: walletMarketHash(), canonical: JSON.parse(canonicalMarketJson()) });
  // The website's shared market vectors, each with the website's verdict.
  const marketvectors = () => ({ from: MARKET_VECTOR_FROM, now: MARKET_VECTOR_NOW, ...buildMarketVectors() });
  const modes: Record<string, () => unknown> = { schemas, typed, messages, txrules, txvectors, safetx, safetxvectors, network, networkvectors, market, marketvectors };
  const out = modes[which] ? await modes[which]() : null;
  if (!out) throw new Error("usage: gen-website-vectors.ts schemas|typed|messages|txrules|txvectors|safetx|safetxvectors|network|networkvectors|market|marketvectors");
  console.log(JSON.stringify(out, null, 2));
})();
