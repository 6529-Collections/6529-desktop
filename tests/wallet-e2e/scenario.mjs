// Drives a running harness.mjs through the phone-wallet checks:
//   a  sign in with the scripted WalletConnect wallet
//   c  a mainnet delegation request from the delegation form, refused by the wallet
//   b  a Sepolia 0-value self-transfer through the app's own WalletConnect provider
//      (transport proof: production builds have no Sepolia product surface)
//   d  close and reopen the app; the session must survive and a second request work
//   logout  sign out (removes the native credentials and the WalletConnect session)
//
//   node tests/wallet-e2e/scenario.mjs --token-file <evidence>/control.token [--control-port 9378] [steps...]
// Default steps: a c b d logout. Exit code 1 if a step fails. Never sends on mainnet:
// the wallet refuses every non-Sepolia transaction.

import { readFileSync } from "node:fs";

const argv = process.argv.slice(2);
let port = 9378;
let tokenFile = null;
const steps = [];
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === "--control-port") port = Number(argv[++i]);
  else if (argv[i] === "--token-file") tokenFile = argv[++i];
  else steps.push(argv[i]);
}
const token = process.env.WC_HARNESS_TOKEN || (tokenFile ? readFileSync(tokenFile, "utf8").trim() : "");
if (!token) throw new Error("set WC_HARNESS_TOKEN or pass --token-file <evidence>/control.token");
if (!steps.length) steps.push("a", "c", "b", "d", "logout");
const base = `http://127.0.0.1:${port}`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function call(method, path, body) {
  const res = await fetch(base + path, {
    method,
    headers: { "content-type": "application/json", "x-harness-token": token },
    body: body ? JSON.stringify(body) : undefined,
  });
  const json = await res.json();
  if (!res.ok) throw new Error(`${path}: ${json.error}`);
  return json;
}
const ev = async (expression, timeoutMs) => (await call("POST", "/eval", { expression, timeoutMs })).value;
const shot = (name) => call("POST", "/shot", { name });
const eventCount = async () => (await call("GET", "/status")).events;
async function waitEvent(since, predicate, timeoutMs = 30_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const found = (await call("GET", `/events?since=${since}`)).find(predicate);
    if (found) return found;
    await sleep(500);
  }
  throw new Error("timed out waiting for a wallet event");
}
async function waitFor(expression, timeoutMs = 30_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await ev(expression).catch(() => false)) return;
    await sleep(500);
  }
  throw new Error(`timed out waiting for ${expression.slice(0, 80)}`);
}
async function waitForApp() {
  const deadline = Date.now() + 90_000;
  while (Date.now() < deadline) {
    const s = await call("GET", "/status").catch(() => null);
    if (s?.url?.startsWith("http://localhost") && s.firstAppDocumentAt && s.guardLive) return s;
    await sleep(500);
  }
  throw new Error("the app page did not load (or loaded before the guard)");
}

const CLICK_BY_TEXT = (text, scope = "button") =>
  `(() => { const b = [...document.querySelectorAll(${JSON.stringify(scope)})].filter((b) => b.innerText.trim() === ${JSON.stringify(text)}).pop(); if (!b) return false; b.click(); return true; })()`;
const SIGNED_IN = `(() => { try { const a = JSON.parse(localStorage.getItem("6529-wallet-accounts") || "[]"); return a.length > 0 && !!a[0].jwt; } catch { return false; } })()`;
// The wagmi config, found through React's fiber tree (the website exposes no global).
const FIND_WAGMI = `(() => {
  for (const el of document.querySelectorAll("body *")) {
    const k = Object.keys(el).find((k) => k.startsWith("__reactFiber"));
    if (!k) continue;
    for (let f = el[k]; f; f = f.return) {
      const v = f.memoizedProps?.value;
      if (v && typeof v === "object" && v.connectors && v.state && v.chains) { window.__wcE2eConfig = v; return true; }
    }
  }
  return false;
})()`;
const WAGMI_STATE = `(() => { const v = window.__wcE2eConfig; return { status: v.state.status, chains: v.chains.map((c) => c.id), connections: [...v.state.connections.values()].map((c) => ({ id: c.connector.id, chainId: c.chainId, accounts: c.accounts })) }; })()`;

async function submitDelegation() {
  await ev(`location.assign("/delegation/register-delegation"); true`);
  await waitFor(`document.querySelectorAll("main select").length >= 2`, 45_000);
  await ev(`(() => {
    const set = (el, v) => { const proto = el.tagName === "SELECT" ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
      Object.getOwnPropertyDescriptor(proto, "value").set.call(el, v);
      el.dispatchEvent(new Event(el.tagName === "SELECT" ? "change" : "input", { bubbles: true })); };
    const sels = document.querySelectorAll("main select"); const ins = document.querySelectorAll("main input[type=text]");
    set(sels[0], "0x33FD426905F149f8376e227d0C9D3340AaD17aF1"); // The Memes
    set(ins[1], "0x000000000000000000000000000000000000dEaD");  // delegate
    set(sels[1], "5");                                          // #5 Avatar Display
    return true; })()`);
  await sleep(1000);
  const since = await eventCount();
  if (!(await ev(CLICK_BY_TEXT("Register Delegation", "main button")))) throw new Error("no Register Delegation button");
  const req = await waitEvent(since, (e) => e.type === "transaction_request");
  const refused = await waitEvent(since, (e) => e.type === "refused" || e.type === "broadcast");
  await sleep(2000);
  // What the app shows after the wallet's answer (the delegation result modal).
  const shown = await ev(
    `(document.body.innerText.match(/Registering Delegation\\s+\\S[^\\n]*(\\s+[^\\n]+)?/i) || [""])[0].replace(/\\s+/g, " ")`,
  );
  return { req, refused, shown };
}

const results = {};
const checks = {
  async a() {
    await waitForApp();
    await waitFor(`!!document.querySelector('button[aria-label="Connect Wallet"]')`, 60_000);
    if (await ev(SIGNED_IN)) throw new Error("already signed in: start from a clean profile");
    await ev(`document.querySelector('button[aria-label="Connect Wallet"]').click(); true`);
    await waitFor(`[...document.querySelectorAll("[role=dialog] button")].some((b) => b.innerText.includes("Scan with a phone wallet"))`);
    await shot("a-connect-dialog");
    await ev(`[...document.querySelectorAll("[role=dialog] button")].find((b) => b.innerText.includes("Scan with a phone wallet")).click(); true`);
    let uri = null;
    for (let i = 0; i < 40 && !uri; i++) {
      await sleep(500);
      const { uris } = await call("POST", "/wc-uri");
      if (uris.length > 1) throw new Error(`${uris.length} wc: URIs on the page; expected one modal`);
      uri = uris[0] ?? null;
    }
    if (!uri) throw new Error("no wc: URI in the AppKit modal");
    await shot("a-appkit-qr");
    const since = await eventCount();
    await call("POST", "/pair", { uri });
    await waitEvent(since, (e) => e.type === "session_approved");
    await waitFor(`[...document.querySelectorAll("button")].some((b) => b.innerText.trim() === "Sign message")`);
    await shot("a-sign-in-dialog");
    await ev(CLICK_BY_TEXT("Sign message"));
    const signed = await waitEvent(since, (e) => e.type === "signed" && e.method === "personal_sign");
    await waitFor(SIGNED_IN);
    await shot("a-signed-in");
    return { message: signed.message.split("\n").slice(0, 8) };
  },
  async c() {
    const { req, refused, shown } = await submitDelegation();
    if (req.chainId !== 1 || req.function !== "registerDelegationAddress") throw new Error("unexpected request");
    if (refused.type !== "refused") throw new Error("the wallet did not refuse a mainnet transaction");
    await shot("c-refused");
    return { to: req.to, selector: req.selector, args: req.args, value: req.value, shown };
  },
  async b() {
    if (!(await ev(FIND_WAGMI))) throw new Error("wagmi config not found");
    const state = await ev(WAGMI_STATE);
    const since = await eventCount();
    const out = await ev(
      `(async () => {
        const conn = [...window.__wcE2eConfig.state.connections.values()][0];
        const provider = await conn.connector.getProvider();
        const a = conn.accounts[0];
        try {
          return { hash: await provider.request({ method: "eth_sendTransaction", params: [{ from: a, to: a, value: "0x0", data: "0x" }] }, "eip155:11155111") };
        } catch (e) { return { error: String(e?.message ?? e).slice(0, 300), code: e?.code }; }
      })()`,
      180_000,
    );
    const req = await waitEvent(since, (e) => e.type === "transaction_request");
    if (req.chainId !== 11155111) throw new Error("request did not arrive on Sepolia");
    if (out.error) throw new Error(`Sepolia send failed (fund the wallet?): ${out.error}`);
    return { wagmi: state, hash: out.hash, explorer: `https://sepolia.etherscan.io/tx/${out.hash}` };
  },
  async d() {
    const closed = await call("POST", "/close");
    if (!closed.closed) throw new Error(`the app did not close: ${closed.output ?? ""}`);
    await call("POST", "/launch");
    await waitForApp();
    await waitFor(SIGNED_IN, 30_000);
    await waitFor(FIND_WAGMI, 30_000);
    await waitFor(`window.__wcE2eConfig.state.status === "connected"`, 30_000);
    const wagmi = await ev(WAGMI_STATE);
    await shot("d-after-restart");
    const second = await submitDelegation();
    if (second.refused.type !== "refused") throw new Error("second request did not reach the wallet");
    return { wagmi, secondRequest: second.req.function, sessions: (await call("GET", "/status")).sessions.length };
  },
  async logout() {
    await ev(`location.assign("/"); true`);
    await waitFor(`!!document.querySelector('[aria-label="Open account and profiles menu"]')`, 45_000);
    await ev(`document.querySelector('[aria-label="Open account and profiles menu"]').click(); true`);
    await sleep(1000);
    if (!(await ev(CLICK_BY_TEXT("Logout", "button,[role=menuitem],a")))) throw new Error("no Logout");
    await waitFor(`!(${SIGNED_IN})`, 20_000);
    return { signedIn: false };
  },
};

let failed = false;
for (const step of steps) {
  const fn = checks[step];
  if (!fn) throw new Error(`unknown step ${step}`);
  try {
    results[step] = { pass: true, ...(await fn()) };
  } catch (err) {
    failed = true;
    results[step] = { pass: false, error: String(err?.message ?? err) };
    await shot(`fail-${step}`).catch(() => undefined);
  }
  console.log(JSON.stringify({ step, ...results[step] }));
}
process.exit(failed ? 1 : 0);
