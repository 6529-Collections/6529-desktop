// A scripted WalletConnect wallet for end-to-end tests of 6529 Desktop's
// phone-wallet path (the bundled website's own Reown AppKit connector).
//
// It pairs from a `wc:` URI, approves Ethereum mainnet (eip155:1) and Sepolia
// (eip155:11155111) with the methods the dapp asks for, signs with a THROWAWAY
// key, broadcasts transactions on Sepolia only and refuses every transaction
// on any other chain (mainnet signatures are allowed: sign-in is a signature).
//
// Mainnet safety does not rest on inspecting each request: the wallet has no
// mainnet send path at all (its only wallet client is bound to a Sepolia RPC,
// whose chain id is checked before every broadcast). Requests routed to any
// other chain are refused before that point.
//
// Key: WC_WALLET_PRIVATE_KEY (0x + 64 hex) or WC_WALLET_KEY_FILE (a file holding
// it). Never commit or print it. At start the wallet refuses a key whose
// address has a mainnet nonce or balance (a throwaway key has neither), and
// refuses to start if that cannot be checked (unless WC_ALLOW_UNVERIFIED_KEY=1).
//
// Library: `createWallet(options)`; see harness.mjs. CLI (stand-alone pairing):
//   node tests/wallet-e2e/wc-wallet.mjs <wc:uri>
// prints one JSON event per line and keeps running until Ctrl+C.
import { readFileSync } from "node:fs";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { importDependency } from "./modules.mjs";

export const SEPOLIA = 11155111;
export const MAINNET = 1;
const APPROVED_CHAINS = [MAINNET, SEPOLIA];
const DEFAULT_SEPOLIA_RPC = "https://ethereum-sepolia-rpc.publicnode.com";
const DEFAULT_MAINNET_RPC = "https://ethereum-rpc.publicnode.com";
/** Sanity cap for one Sepolia send (test ETH is scarce too). */
const MAX_SEPOLIA_VALUE_WEI = 50_000_000_000_000_000n; // 0.05 ETH

// Functions the 6529 website writes (decoded for the log only; the wallet's
// decision depends on the chain alone).
const KNOWN_FUNCTIONS = [
  "function registerDelegationAddress(address _collectionAddress,address _delegationAddress,uint256 _expiryDate,uint256 _useCase,bool _allTokens,uint256 _tokenId)",
  "function registerDelegationAddressUsingSubDelegation(address _delegatorAddress,address _collectionAddress,address _delegationAddress,uint256 _expiryDate,uint256 _useCase,bool _allTokens,uint256 _tokenId)",
  "function updateDelegationAddress(address _collectionAddress,address _olddelegationAddress,address _newdelegationAddress,uint256 _expiryDate,uint256 _useCase,bool _allTokens,uint256 _tokenId)",
  "function revokeDelegationAddress(address _collectionAddress,address _delegationAddress,uint256 _useCase)",
  "function revokeDelegationAddressUsingSubdelegation(address _delegatorAddress,address _collectionAddress,address _delegationAddress,uint256 _useCase)",
  "function batchDelegations(address[] _collectionAddresses,address[] _delegationAddresses,uint256[] _expiryDates,uint256[] _useCases,bool[] _allTokens,uint256[] _tokenIds)",
  "function batchRevocations(address[] _collectionAddresses,address[] _delegationAddresses,uint256[] _useCases)",
  "function setCollectionLock(address _collectionAddress,bool _status)",
  "function setCollectionUsecaseLock(address _collectionAddress,uint256 _useCase,bool _status)",
  "function mint(address creatorContractAddress,uint256 instanceId,uint32 mintIndex,bytes32[] merkleProof,address mintFor)",
  "function mintBatch(address creatorContractAddress,uint256 instanceId,uint16 mintCount,uint32[] mintIndices,bytes32[][] merkleProofs,address mintFor)",
  "function mintProxy(address creatorContractAddress,uint256 instanceId,uint16 mintCount,uint32[] mintIndices,bytes32[][] merkleProofs,address mintFor)",
  "function safeTransferFrom(address from,address to,uint256 tokenId)",
  "function safeTransferFrom(address from,address to,uint256 id,uint256 amount,bytes data)",
  "function safeBatchTransferFrom(address from,address to,uint256[] ids,uint256[] amounts,bytes data)",
];

function loadKey(env) {
  let key = env.WC_WALLET_PRIVATE_KEY?.trim();
  if (!key && env.WC_WALLET_KEY_FILE) key = readFileSync(env.WC_WALLET_KEY_FILE, "utf8").trim();
  if (!key) throw new Error("set WC_WALLET_PRIVATE_KEY or WC_WALLET_KEY_FILE (a throwaway test key)");
  if (!/^0x[0-9a-fA-F]{64}$/.test(key)) throw new Error("the wallet key must be 0x followed by 64 hex digits");
  return key;
}

function chainNumber(caip) {
  const m = /^eip155:(\d+)$/.exec(String(caip ?? ""));
  return m ? Number(m[1]) : null;
}

function bigintSafe(value) {
  return JSON.parse(JSON.stringify(value, (_k, v) => (typeof v === "bigint" ? v.toString() : v)));
}

/**
 * Starts the wallet. Options:
 *   projectId   WalletConnect project id (required)
 *   storageDir  folder for the WalletConnect session store (pairings survive a wallet restart)
 *   onEvent     (event) => void, receives every decision as a plain object
 *   env         defaults to process.env (key, RPC overrides)
 *   checkFresh  refuse a key with mainnet history (default true)
 * Returns { address, pair(uri), sessions(), close() }.
 */
export async function createWallet({ projectId, storageDir, onEvent = () => {}, env = process.env, checkFresh = true }) {
  if (!projectId) throw new Error("projectId is required (WC_PROJECT_ID)");
  const viem = await importDependency("viem");
  const { privateKeyToAccount } = await importDependency("viem/accounts");
  const { mainnet, sepolia } = await importDependency("viem/chains");
  const { SignClient } = await importDependency("@walletconnect/sign-client");

  const account = privateKeyToAccount(loadKey(env));
  const address = account.address;
  const emit = (type, data = {}) => onEvent(bigintSafe({ at: new Date().toISOString(), type, ...data }));
  const abi = viem.parseAbi(KNOWN_FUNCTIONS);

  const sepoliaRpc = env.WC_SEPOLIA_RPC || DEFAULT_SEPOLIA_RPC;
  const sepoliaPublic = viem.createPublicClient({ chain: sepolia, transport: viem.http(sepoliaRpc) });
  const sepoliaWallet = viem.createWalletClient({ account, chain: sepolia, transport: viem.http(sepoliaRpc) });

  if (checkFresh) {
    // Fails closed: a key with any mainnet nonce or balance is not a throwaway.
    // WC_ALLOW_UNVERIFIED_KEY=1 lets a run continue when the RPC cannot answer.
    let sent;
    let balance;
    try {
      const mainnetPublic = viem.createPublicClient({
        chain: mainnet,
        transport: viem.http(env.WC_MAINNET_RPC || DEFAULT_MAINNET_RPC),
      });
      sent = await mainnetPublic.getTransactionCount({ address });
      balance = await mainnetPublic.getBalance({ address });
    } catch {
      if (env.WC_ALLOW_UNVERIFIED_KEY !== "1") {
        throw new Error("refusing to run: could not check the key's mainnet history (set WC_ALLOW_UNVERIFIED_KEY=1 to skip)");
      }
      emit("warning", { message: "mainnet history not checked (RPC failed, WC_ALLOW_UNVERIFIED_KEY=1)" });
    }
    if (sent > 0 || balance > 0n) {
      throw new Error(`refusing to run: ${address} has mainnet history (nonce or balance); use a throwaway key`);
    }
  }

  const initOptions = {
    projectId,
    metadata: {
      name: "6529 Desktop test wallet",
      description: "Scripted WalletConnect wallet for 6529 Desktop end-to-end tests",
      url: "https://6529.io",
      icons: [],
    },
  };
  if (storageDir) {
    mkdirSync(storageDir, { recursive: true });
    initOptions.storageOptions = { database: join(storageDir, "wc-wallet.db") };
  }
  const client = await SignClient.init(initOptions);
  emit("ready", { address, sepoliaRpc });

  function decodeTx(tx, chainId) {
    const data = (tx.data ?? tx.input ?? "0x").toLowerCase();
    const out = {
      chainId,
      from: tx.from,
      to: tx.to,
      value: tx.value ? BigInt(tx.value).toString() : "0",
      valueEth: tx.value ? viem.formatEther(BigInt(tx.value)) : "0",
      dataBytes: (data.length - 2) / 2,
      selector: data.length >= 10 ? data.slice(0, 10) : null,
      extraKeys: Object.keys(tx).filter((k) => !["from", "to", "data", "value", "input"].includes(k)),
    };
    if (data.length >= 10) {
      try {
        const decoded = viem.decodeFunctionData({ abi, data });
        out.function = decoded.functionName;
        out.args = decoded.args;
      } catch {
        out.function = null;
      }
    }
    return out;
  }

  client.on("session_proposal", async ({ id, params }) => {
    const wanted = { ...(params.optionalNamespaces ?? {}) };
    for (const [k, v] of Object.entries(params.requiredNamespaces ?? {})) {
      wanted[k] = {
        chains: [...new Set([...(wanted[k]?.chains ?? []), ...(v.chains ?? [])])],
        methods: [...new Set([...(wanted[k]?.methods ?? []), ...(v.methods ?? [])])],
        events: [...new Set([...(wanted[k]?.events ?? []), ...(v.events ?? [])])],
      };
    }
    emit("session_proposal", {
      proposer: params.proposer?.metadata?.url,
      required: params.requiredNamespaces,
      optional: params.optionalNamespaces,
    });
    const requiredChains = Object.values(params.requiredNamespaces ?? {}).flatMap((n) => n.chains ?? []);
    const unsupported = requiredChains.filter((c) => !APPROVED_CHAINS.includes(chainNumber(c)));
    if (unsupported.length || Object.keys(params.requiredNamespaces ?? {}).some((k) => k !== "eip155")) {
      emit("session_rejected", { reason: "unsupported required chains or namespaces", unsupported });
      await client.reject({ id, reason: { code: 5100, message: "Unsupported chains" } });
      return;
    }
    const chains = APPROVED_CHAINS.map((c) => `eip155:${c}`);
    const methods = [
      ...new Set([
        ...(wanted.eip155?.methods ?? []),
        "eth_sendTransaction",
        "personal_sign",
        "eth_signTypedData_v4",
        "wallet_switchEthereumChain",
      ]),
    ];
    const events = [...new Set([...(wanted.eip155?.events ?? []), "chainChanged", "accountsChanged"])];
    const namespaces = {
      eip155: { chains, methods, events, accounts: chains.map((c) => `${c}:${address}`) },
    };
    try {
      const { acknowledged } = await client.approve({ id, namespaces });
      const session = await acknowledged();
      emit("session_approved", { topic: session.topic, chains, methods, events, peer: session.peer?.metadata?.url });
    } catch (err) {
      emit("session_error", { message: String(err?.message ?? err) });
    }
  });

  async function respond(topic, id, result, error) {
    const response = error ? { id, jsonrpc: "2.0", error } : { id, jsonrpc: "2.0", result };
    await client.respond({ topic, response });
  }

  async function handleRequest({ topic, id, params }) {
    const { request, chainId: caip } = params;
    const chainId = chainNumber(caip);
    const method = request?.method;
    const rpcParams = request?.params ?? [];
    switch (method) {
      case "personal_sign": {
        const [message, signer] = rpcParams;
        if (signer?.toLowerCase() !== address.toLowerCase()) {
          emit("refused", { method, chainId, reason: "signer is not this wallet" });
          return respond(topic, id, null, { code: 4100, message: "Unknown signer" });
        }
        const text = viem.isHex(message) ? viem.hexToString(message) : String(message);
        const signature = await account.signMessage({ message: viem.isHex(message) ? { raw: message } : message });
        emit("signed", { method, chainId, message: text });
        return respond(topic, id, signature);
      }
      case "eth_signTypedData_v4": {
        const [signer, json] = rpcParams;
        if (signer?.toLowerCase() !== address.toLowerCase()) {
          emit("refused", { method, chainId, reason: "signer is not this wallet" });
          return respond(topic, id, null, { code: 4100, message: "Unknown signer" });
        }
        const typed = typeof json === "string" ? JSON.parse(json) : json;
        const { EIP712Domain: _domainType, ...types } = typed.types ?? {};
        const signature = await account.signTypedData({
          domain: typed.domain,
          types,
          primaryType: typed.primaryType,
          message: typed.message,
        });
        emit("signed", { method, chainId, primaryType: typed.primaryType, domain: typed.domain });
        return respond(topic, id, signature);
      }
      case "eth_sendTransaction": {
        const tx = rpcParams[0] ?? {};
        const decoded = decodeTx(tx, chainId);
        emit("transaction_request", decoded);
        if (chainId !== SEPOLIA || (tx.chainId !== undefined && Number(tx.chainId) !== SEPOLIA)) {
          emit("refused", { method, chainId, reason: "this test wallet sends on Sepolia only", tx: decoded });
          return respond(topic, id, null, { code: 4001, message: "User rejected the request." });
        }
        if (tx.from?.toLowerCase() !== address.toLowerCase()) {
          emit("refused", { method, chainId, reason: "from is not this wallet" });
          return respond(topic, id, null, { code: 4100, message: "Unknown sender" });
        }
        const value = tx.value ? BigInt(tx.value) : 0n;
        if (value > MAX_SEPOLIA_VALUE_WEI) {
          emit("refused", { method, chainId, reason: "value above the test cap" });
          return respond(topic, id, null, { code: 4001, message: "User rejected the request." });
        }
        // Belt and braces: the RPC itself must be Sepolia before anything is broadcast.
        const rpcChain = await sepoliaPublic.getChainId();
        if (rpcChain !== SEPOLIA) {
          emit("refused", { method, chainId, reason: `RPC reports chain ${rpcChain}` });
          return respond(topic, id, null, { code: -32603, message: "Wrong RPC chain" });
        }
        try {
          const hash = await sepoliaWallet.sendTransaction({
            to: tx.to,
            data: tx.data ?? tx.input ?? undefined,
            value,
            ...(tx.gas ? { gas: BigInt(tx.gas) } : {}),
          });
          emit("broadcast", { method, chainId, hash, tx: decoded });
          return respond(topic, id, hash);
        } catch (err) {
          const message = String(err?.shortMessage ?? err?.message ?? err).slice(0, 300);
          emit("send_failed", { method, chainId, message });
          return respond(topic, id, null, { code: -32000, message });
        }
      }
      case "wallet_switchEthereumChain": {
        const target = Number(BigInt(rpcParams[0]?.chainId ?? "0x0"));
        if (!APPROVED_CHAINS.includes(target)) {
          emit("refused", { method, chainId, target, reason: "chain not approved" });
          return respond(topic, id, null, { code: 4902, message: "Unrecognized chain" });
        }
        await respond(topic, id, null);
        await client.emit({ topic, chainId: `eip155:${target}`, event: { name: "chainChanged", data: target } });
        emit("switched", { method, from: chainId, to: target });
        return;
      }
      default:
        emit("refused", { method, chainId, reason: "method not supported by the test wallet" });
        return respond(topic, id, null, { code: 4200, message: "Method not supported" });
    }
  }

  client.on("session_request", (event) => {
    handleRequest(event).catch((err) => {
      emit("request_error", { method: event.params?.request?.method, message: String(err?.message ?? err) });
      respond(event.topic, event.id, null, { code: -32603, message: "Internal error" }).catch(() => undefined);
    });
  });
  client.on("session_delete", ({ topic }) => emit("session_deleted", { topic }));
  client.on("session_event", (e) => emit("session_event", { name: e.params?.event?.name }));
  client.core.relayer.on("relayer_connect", () => emit("relay", { state: "connected" }));
  client.core.relayer.on("relayer_disconnect", () => emit("relay", { state: "disconnected" }));
  client.core.relayer.on("relayer_error", (e) => emit("relay", { state: "error", message: String(e?.message ?? e) }));

  return {
    address,
    async pair(uri) {
      if (!/^wc:/.test(uri)) throw new Error("not a wc: URI");
      emit("pairing", {});
      await client.core.pairing.pair({ uri });
    },
    sessions() {
      return client.session.getAll().map((s) => ({
        topic: s.topic,
        peer: s.peer?.metadata?.url,
        expiry: s.expiry,
        accounts: s.namespaces?.eip155?.accounts ?? [],
      }));
    },
    async close() {
      try {
        await client.core.relayer.transportClose();
      } catch {
        // already closed
      }
    },
  };
}

// ---------- CLI ----------
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const uri = process.argv[2];
  const wallet = await createWallet({
    projectId: process.env.WC_PROJECT_ID,
    storageDir: process.env.WC_WALLET_STORAGE,
    onEvent: (e) => console.log(JSON.stringify(e)),
  });
  if (uri) await wallet.pair(uri);
  process.on("SIGINT", async () => {
    await wallet.close();
    process.exit(0);
  });
}
