// Makes vectors.json for wallet/tests.rs with viem, following the website's
// lib/desktop/walletForwarding.ts (envelope, fragment, request code) and
// viem's serializeTypedData / hashTypedData / signTypedData. Keys: the public
// Hardhat/Anvil development accounts 0 and 1 (never funded).
import { createRequire } from "node:module";
// Run from anywhere with a website checkout that has its dependencies:
//   WEBSITE_DIR=<6529seize-frontend checkout> node gen-vectors.mjs > vectors.json
const require = createRequire(`${process.env.WEBSITE_DIR}/package.json`);
const viem = require("viem");
const { privateKeyToAccount } = require("viem/accounts");
const { getTypesForEIP712Domain, serializeTypedData, toHex, hashTypedData, sha256, hashMessage } = viem;
const SHELL_KEY = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
const OTHER_KEY = "0x59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d";
const shell = privateKeyToAccount(SHELL_KEY), other = privateKeyToAccount(OTHER_KEY);
const ADDRESS = "0x1111111111111111111111111111111111111111";
const ID = "A".repeat(43);
const ser = (v) => serializeTypedData({ ...v, types: { EIP712Domain: getTypesForEIP712Domain({ domain: v.domain }), ...v.types } });
const code = (id) => { const d = sha256(new TextEncoder().encode(id)).slice(2, 8).toUpperCase(); return `${d.slice(0,3)}-${d.slice(3)}`; };
const b64u = (bytes) => Buffer.from(bytes).toString("base64").replaceAll("+","-").replaceAll("/","_").replace(/=+$/,"");
const out = { shellAddress: shell.address, otherAddress: other.address, codeA: code(ID), codeB: code("B".repeat(43)) };
const env = (request) => ({ v: 1, id: ID, scheme: "core6529", origin: "http://localhost:6529", issuedAt: 1800000000000, expiresAt: 1800000120000, request });
async function envVec(request) {
  const json = JSON.stringify(env(request));
  const bytes = new TextEncoder().encode(json);
  const signature = await shell.signMessage({ message: { raw: bytes } });
  const fragment = `#${new URLSearchParams({ w: b64u(bytes), s: signature }).toString()}`;
  return { json, signature, fragment };
}
out.envPersonal = await envVec({ method: "personal_sign", params: [toHex("hello"), ADDRESS], address: ADDRESS, chainId: 1 });
const tds = {
  grant: { domain: { name: "6529", version: "1", chainId: 1 }, types: { Grant: [{ name: "wallet", type: "address" }, { name: "items", type: "uint256[]" }] }, primaryType: "Grant", message: { wallet: other.address, items: [1n, 2n] } },
  mail: { domain: { name: "Ether Mail", version: "1", chainId: 1, verifyingContract: "0xCcCCccccCCCCcCCCCCCcCcCccCcCCCcCcccccccC" },
    types: { Person: [{ name: "name", type: "string" }, { name: "wallets", type: "address[]" }], Mail: [{ name: "from", type: "Person" }, { name: "to", type: "Person[]" }, { name: "contents", type: "string" }], Group: [{name:"name",type:"string"},{name:"members",type:"Person[]"}] },
    primaryType: "Mail",
    message: { from: { name: "Cow", wallets: ["0xCD2a3d9F938E13CD947Ec05AbC7FE734Df8DD826", "0xDeaDbeefdEAdbeefdEadbEEFdeadbeEFdEaDbeeF"] }, to: [{ name: "Bob", wallets: ["0xbBbBBBBbbBBBbbbBbbBbbbbBBbBbbbbBbBbbBBbB"] }], contents: "Hello, Bob! Grüße \u0001 \u2028 \"q\"" } },
  mixed: { domain: { name: "Mixed", chainId: 1, salt: "0x" + "ab".repeat(32) },
    types: { Item: [{ name: "neg", type: "int256" }, { name: "small", type: "int8" }, { name: "flag", type: "bool" }, { name: "sel", type: "bytes4" }, { name: "blob", type: "bytes" }, { name: "fixed", type: "uint8[3]" }, { name: "nested", type: "uint16[][]" }, { name: "key", type: "bytes32" }, { name: "big", type: "uint256" }, {name:"u",type:"uint"}] },
    primaryType: "Item",
    message: { neg: -123456789012345678901234567890n, small: -128, flag: true, sel: "0xa9059cbb", blob: "0xdeadbeef00", fixed: [1, 2, 255], nested: [[1, 2], [], [65535]], key: "0x" + "11".repeat(32), big: 2n**256n - 1n, u: 7n } },
  mls: { domain: { name: "6529 E2EE", version: "2", chainId: 1 },
    types: { MlsDeviceGrant: [{ name: "statement", type: "string" }, { name: "wallet", type: "address" }, { name: "deviceKey", type: "bytes32" }, { name: "ciphersuites", type: "uint16[]" }, { name: "issuedAt", type: "uint64" }, { name: "expiresAt", type: "uint64" }, { name: "origin", type: "string" }] },
    primaryType: "MlsDeviceGrant",
    message: { statement: "Let this device send and read messages.", wallet: other.address, deviceKey: "0x" + "22".repeat(32), ciphersuites: [1, 3], issuedAt: 1800000000n, expiresAt: 1815552000n, origin: "http://localhost:6529" } },
};
out.typed = {};
for (const [k, v] of Object.entries(tds)) {
  const payload = ser(v);
  const digest = hashTypedData(v);
  const signature = await other.signTypedData(v);
  out.typed[k] = { payload, digest, signature };
}
out.envTyped = await envVec({ method: "eth_signTypedData_v4", params: [ADDRESS, out.typed.mail.payload], address: ADDRESS, chainId: 1 });
const msg = toHex("Vote for entry 7");
out.personal = { message: msg, hash: hashMessage({ raw: msg }), signature: await other.signMessage({ message: { raw: msg } }) };
console.log(JSON.stringify(out, null, 2));
