// Unit test for window.desktopWallet (bridge-js/35-wallet.js) over a fake
// Tauri IPC: it calls only the wallet commands, resolves (never rejects)
// requests with the host's answer or { ok: false, code: "failed" }, and
// relays the host's waiting-state and late-transaction events.
//   node --test tests/bridge/wallet.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const read = (file) =>
  readFileSync(new URL(`../../src-tauri/bridge-js/${file}`, import.meta.url), "utf8");
const FILES = ["00-core.js", "21-api-info-external.js", "35-wallet.js"];
const WALLET_COMMANDS = [
  "wallet_request",
  "wallet_request_cancel",
  "wallet_request_reopen",
  "wallet_request_status",
  "wallet_capabilities",
];

function loadBridge(answer) {
  const invoked = [];
  const handlers = new Map();
  const listeners = new Map();
  let nextId = 1;
  const window = {
    location: { href: "http://localhost:1/", pathname: "/" },
    addEventListener() {},
    __TAURI_INTERNALS__: {
      transformCallback(fn) {
        const id = nextId++;
        handlers.set(id, fn);
        return id;
      },
      invoke(cmd, args) {
        if (cmd === "plugin:event|listen") {
          const list = listeners.get(args.event) || [];
          list.push(args.handler);
          listeners.set(args.event, list);
          return Promise.resolve(list.length);
        }
        invoked.push({ cmd, args });
        return answer(cmd, args);
      },
    },
  };
  const errors = [];
  const console = { error: (...args) => errors.push(args), warn() {}, log() {} };
  const body = FILES.map(
    (file) => `try {\n${read(file)}\n} catch (e) { console.error("bridge-js/${file} failed", e); }`,
  ).join("\n");
  // eslint-disable-next-line no-new-func
  new Function("window", "console", "navigator", "document", `"use strict";\n${body}`)(
    window,
    console,
    { platform: "Win32", userAgent: "test" },
    {},
  );
  const hostEmit = (event, payload) => {
    for (const id of listeners.get(event) || []) handlers.get(id)({ event, payload });
  };
  return { window, invoked, hostEmit, errors };
}

const tick = () => new Promise((r) => setTimeout(r, 0));
const request = {
  method: "personal_sign",
  params: ["0x6869", "0x70997970C51812dc3A010C7d01b50e0d17dc79C8"],
  address: "0x70997970C51812dc3A010C7d01b50e0d17dc79C8",
  chainId: 1,
};

test("request passes the input through and returns the host's answer", async () => {
  const signature = `0x${"ab".repeat(65)}`;
  const { window, invoked } = loadBridge(() => Promise.resolve({ ok: true, value: signature }));
  assert.deepEqual(await window.desktopWallet.request(request), { ok: true, value: signature });
  assert.deepEqual(invoked, [{ cmd: "wallet_request", args: { request } }]);
});

test("handled host rejections report the wallet method without private details", async () => {
  const { window, errors } = loadBridge(async () => { throw new Error("private details"); });
  for (const method of ["capabilities", "status", "cancel", "reopen"]) {
    await assert.rejects(window.desktopWallet[method](), /private details/);
    assert.deepEqual(errors.pop(), ["[6529 Desktop] window.desktopWallet." + method + " failed"]);
  }
});

test("request never rejects", async () => {
  const failing = loadBridge(() => Promise.reject(new Error("denied")));
  assert.deepEqual(await failing.window.desktopWallet.request(request), {
    ok: false,
    code: "failed",
  });
  const odd = loadBridge(() => Promise.resolve("0x"));
  assert.deepEqual(await odd.window.desktopWallet.request(request), { ok: false, code: "failed" });
  const refused = loadBridge(() =>
    Promise.resolve({ ok: false, code: "unsupported", reason: "unsupported-method" }),
  );
  assert.deepEqual(await refused.window.desktopWallet.request(), {
    ok: false,
    code: "unsupported",
    reason: "unsupported-method",
  });
  assert.deepEqual(refused.invoked[0].args, { request: null });
});

test("a transaction request passes through and its answers come back as sent", async () => {
  const tx = {
    method: "eth_sendTransaction",
    params: [
      {
        from: "0x70997970c51812dc3a010c7d01b50e0d17dc79c8",
        to: "0xcaac2b43b1b40edbfaddb5aebde9a90a27e1a3be",
        data: "0x",
        value: "0xe7f3e1c8fd4a000",
      },
    ],
    address: "0x70997970C51812dc3A010C7d01b50e0d17dc79C8",
    chainId: 1,
  };
  const hash = `0x${"42".repeat(32)}`;
  const sent = loadBridge(() => Promise.resolve({ ok: true, value: hash }));
  assert.deepEqual(await sent.window.desktopWallet.request(tx), { ok: true, value: hash });
  assert.deepEqual(sent.invoked, [{ cmd: "wallet_request", args: { request: tx } }]);
  await tick();
  assert.deepEqual(sent.invoked[1], {cmd: "wallet_request_status", args: {acknowledged: hash}});
  const unverified = {
    ok: false,
    code: "unverified",
    reason: "transaction-not-visible",
    transactionHash: hash,
  };
  const pending = loadBridge(() => Promise.resolve(unverified));
  assert.deepEqual(await pending.window.desktopWallet.request(tx), unverified);
});

test("cancel, reopen, status and capabilities call their commands only", async () => {
  const answers = {
    wallet_request_cancel: null,
    wallet_request_reopen: true,
    wallet_request_status: { pending: false },
    wallet_capabilities: {
      version: 1,
      methods: ["personal_sign", "eth_signTypedData_v4", "eth_sendTransaction"],
      context: true,
      transactionRules: "ab".repeat(32),
    },
  };
  const { window, invoked } = loadBridge((cmd) => Promise.resolve(answers[cmd]));
  assert.equal(await window.desktopWallet.cancel(), undefined);
  assert.equal(await window.desktopWallet.reopen(), undefined);
  assert.deepEqual(await window.desktopWallet.status(), { pending: false });
  assert.deepEqual(await window.desktopWallet.capabilities(), answers.wallet_capabilities);
  assert.deepEqual(
    invoked.map((c) => c.cmd),
    ["wallet_request_cancel", "wallet_request_reopen", "wallet_request_status", "wallet_capabilities"],
  );
  for (const call of invoked) assert.deepEqual(call.args, {});
});

test("onStatusChange relays the host's waiting state", async () => {
  const { window, hostEmit } = loadBridge(() => Promise.resolve(null));
  const got = [];
  const off = window.desktopWallet.onStatusChange((status) => got.push(status));
  await tick();
  const waiting = { pending: true, code: "0F0-073", method: "personal_sign", expiresAt: 1 };
  hostEmit("desktop-wallet-request", waiting);
  off();
  hostEmit("desktop-wallet-request", { pending: false });
  assert.deepEqual(got, [waiting]);
  assert.equal(typeof window.desktopWallet.onStatusChange(null), "function");
});

test("a reloaded page recovers a hash without sending a request", async () => {
  const event = { ok: false, code: "unverified", transactionHash: "0x" + "05".repeat(32), chainId: 1 };
  const { window, invoked } = loadBridge(async () => ({pending: false, lastTransaction: event}));
  const received = [];
  window.desktopWallet.onLateTransaction((result) => received.push(result));
  await tick();
  assert.deepEqual(received, [event]);
  assert.deepEqual(invoked.map((call) => call.cmd), ["wallet_request_status"]);
});

test("a delivered transaction stays available without another late notice", async () => {
  const event = {ok: true, value: "0x" + "42".repeat(32), chainId: 1, delivered: true};
  const {window} = loadBridge(async () => ({pending: false, lastTransaction: event}));
  const received = [];
  window.desktopWallet.onLateTransaction((result) => received.push(result));
  await tick();
  assert.deepEqual(received, []);
  assert.deepEqual((await window.desktopWallet.status()).lastTransaction, event);
});

for (const pending of [{pending: true, verifying: true}, {pending: true, method: "personal_sign"}]) {
  test("reload recovers the result after " + (pending.method || "verification"), async () => {
    const event = {ok: false, transactionHash: "0x" + "ab".repeat(32), chainId: 1};
    let state = pending;
    const { window, hostEmit, invoked } = loadBridge(async () => state);
    const received = [];
    window.desktopWallet.onLateTransaction((value) => received.push(value));
    await tick();
    assert.deepEqual(received, []);
    state = {pending: false, lastTransaction: event};
    hostEmit("desktop-wallet-request", {pending: false});
    await tick();
    assert.deepEqual(received, [event]);
    assert.deepEqual(invoked.map((call) => call.cmd), ["wallet_request_status", "wallet_request_status"]);
  });
}

test("onLateTransaction relays the host's late-transaction event", async () => {
  const { window, hostEmit } = loadBridge(() => Promise.resolve(null));
  const got = [];
  const off = window.desktopWallet.onLateTransaction((result) => got.push(result));
  await tick();
  const late = { ok: true, value: `0x${"09".repeat(32)}`, chainId: 1 };
  hostEmit("desktop-wallet-late-transaction", late);
  hostEmit("desktop-wallet-request", { pending: false });
  off();
  hostEmit("desktop-wallet-late-transaction", late);
  assert.deepEqual(got, [late]);
  assert.equal(typeof window.desktopWallet.onLateTransaction(undefined), "function");
});

test("window.desktopWallet cannot be replaced or extended by the page", () => {
  const { window } = loadBridge(() => Promise.resolve(null));
  assert.ok(Object.isFrozen(window.desktopWallet));
  const descriptor = Object.getOwnPropertyDescriptor(window, "desktopWallet");
  assert.equal(descriptor.writable, false);
  assert.equal(descriptor.configurable, false);
  assert.deepEqual(Object.keys(window.desktopWallet).sort(), [
    "cancel",
    "capabilities",
    "onLateTransaction",
    "onStatusChange",
    "reopen",
    "request",
    "status",
  ]);
});

test("the bridge file calls only the wallet commands and no plugin", () => {
  const source = read("35-wallet.js");
  const called = [...source.matchAll(/invoke\("([^"]+)"/g)].map((m) => m[1]).sort();
  assert.deepEqual(called, [...WALLET_COMMANDS].sort());
  assert.ok(!/plugin:/.test(source));
});
