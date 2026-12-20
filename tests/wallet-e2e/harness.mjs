// Runs 6529 Desktop with the scripted WalletConnect wallet (wc-wallet.mjs) and a
// production write guard, and exposes a small local control API so a test (or a
// person with curl) can drive the app step by step. Windows only (WebView2 debug
// port); see README.md.
//
//   node tests/wallet-e2e/harness.mjs --exe <desktop-6529.exe> --evidence <dir>
//        [--cdp-port 9377] [--control-port 9378] [--no-launch]
//
// Environment: WC_PROJECT_ID, WC_WALLET_PRIVATE_KEY or WC_WALLET_KEY_FILE,
// optional WC_WALLET_STORAGE, WC_E2E_MODULES, WC_SEPOLIA_RPC.
//
// Write guard: every page request to *.6529.io / 6529.io that is not GET, HEAD or
// OPTIONS fails before it leaves the page, except POST /api/auth/* (sign-in). The
// guard is attached to the window's page target before the app origin loads (the
// window starts on the built-in tauri://localhost page) and re-attached on every
// launch; the harness refuses to continue if the app document loaded first.
// Requests made by the native host (Rust) are not page requests and are not seen.
//
// Control API (127.0.0.1 only), JSON in and out. Every request needs the header
// `x-harness-token: <token>` (WC_HARNESS_TOKEN, or a random token written to
// <evidence>/control.token); requests with an Origin header are refused. Any
// local process that can read the token can drive the app: single-user machines.
//   GET  /status                  app pid, page URL, guard state, wallet address, sessions
//   GET  /events?since=N          wallet + guard events from index N
//   POST /eval    {expression}    Runtime.evaluate in the app page (awaits promises)
//   POST /shot    {name}          screenshot to <evidence>/<name>.png
//   POST /pair    {uri}           pair the wallet with a wc: URI
//   POST /wc-uri                  find the wc: URI shown by the page's AppKit modal
//   POST /close                   close the app the normal way (WM_CLOSE) and wait
//   POST /launch                  start the app again and re-attach the guard
//   POST /quit                    close the app, the wallet and the harness
import { spawn, spawnSync } from "node:child_process";
import { randomBytes, timingSafeEqual } from "node:crypto";
import { appendFileSync, mkdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { CdpSession, listTargets, sleep } from "../parity/cdp.mjs";
import { createWallet } from "./wc-wallet.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(here, "..", "..");

function parseArgs(argv) {
  const out = { cdpPort: 9377, controlPort: 9378, launch: true };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--exe") out.exe = argv[++i];
    else if (a === "--evidence") out.evidence = argv[++i];
    else if (a === "--cdp-port") out.cdpPort = Number(argv[++i]);
    else if (a === "--control-port") out.controlPort = Number(argv[++i]);
    else if (a === "--no-launch") out.launch = false;
    else throw new Error(`unknown argument ${a}`);
  }
  if (!out.evidence) throw new Error("--evidence <dir> is required");
  if (out.launch && !out.exe) throw new Error("--exe <desktop-6529.exe> is required (or --no-launch)");
  return out;
}

const args = parseArgs(process.argv.slice(2));
mkdirSync(args.evidence, { recursive: true });
const eventsFile = join(args.evidence, "events.jsonl");
const events = [];
function record(e) {
  const event = e.at ? e : { at: new Date().toISOString(), ...e };
  events.push(event);
  appendFileSync(eventsFile, `${JSON.stringify(event)}\n`);
  if (["guard_blocked", "guard_allowed", "refused", "broadcast", "signed", "transaction_request", "session_approved"].includes(event.type)) {
    console.log(JSON.stringify(event));
  }
}

const AUTH_WRITE = /^\/api\/auth\//;
const isProductionHost = (host) => host === "6529.io" || host.endsWith(".6529.io");
const PAGE_URL = /^http:\/\/localhost:\d+\//;

const state = { pid: null, child: null, session: null, guardAttachedAt: null, firstAppDocumentAt: null, guardLive: false, launches: 0 };

function safeUrl(raw) {
  try {
    return new URL(raw);
  } catch {
    return null;
  }
}

async function attachGuard(deadlineMs = 60_000) {
  const deadline = Date.now() + deadlineMs;
  let target = null;
  while (Date.now() < deadline) {
    try {
      const targets = await listTargets(args.cdpPort);
      target = targets.find((t) => t.type === "page");
      if (target) break;
    } catch {
      // debug port not open yet
    }
    await sleep(25);
  }
  if (!target) throw new Error(`no page target on CDP port ${args.cdpPort}`);
  const loadedBefore = PAGE_URL.test(target.url);
  const s = await CdpSession.connect(target.webSocketDebuggerUrl);
  s.on("Fetch.requestPaused", ({ requestId, request, resourceType }) => {
    const u = safeUrl(request.url);
    if (u && PAGE_URL.test(request.url)) {
      // Only the app document is matched here, to prove the guard was live before it.
      if (!state.firstAppDocumentAt) {
        state.firstAppDocumentAt = new Date().toISOString();
        record({ type: "app_document", url: `${u.origin}${u.pathname}` });
      }
      s.send("Fetch.continueRequest", { requestId }).catch(() => undefined);
      return;
    }
    const where = u ? `${u.host}${u.pathname}` : "?";
    if (["GET", "HEAD", "OPTIONS"].includes(request.method)) {
      s.send("Fetch.continueRequest", { requestId }).catch(() => undefined);
      return;
    }
    if (u && request.method === "POST" && isProductionHost(u.hostname) && AUTH_WRITE.test(u.pathname)) {
      record({ type: "guard_allowed", method: request.method, where, resourceType });
      s.send("Fetch.continueRequest", { requestId }).catch(() => undefined);
      return;
    }
    record({ type: "guard_blocked", method: request.method, where, resourceType });
    s.send("Fetch.failRequest", { requestId, errorReason: "BlockedByClient" }).catch(() => undefined);
  });
  await s.send("Fetch.enable", {
    patterns: [
      { urlPattern: "*://*.6529.io/*" },
      { urlPattern: "*://6529.io/*" },
      { urlPattern: "http://localhost:*", resourceType: "Document" },
    ],
  });
  await s.send("Page.enable");
  await s.send("Runtime.enable");
  s.on("Runtime.exceptionThrown", ({ exceptionDetails }) =>
    record({ type: "page_exception", text: String(exceptionDetails?.exception?.description ?? exceptionDetails?.text).slice(0, 300) }),
  );
  // Re-read the URL now that interception is on: the page may have navigated
  // between listing the target and Fetch.enable.
  const urlAfter = await s.evaluate("location.href").catch(() => target.url);
  const late = loadedBefore || (PAGE_URL.test(urlAfter) && !state.firstAppDocumentAt);
  record({ type: "guard_attached", targetUrl: target.url.slice(0, 60), appLoadedBefore: late });
  if (late) {
    // Fail closed on every launch (first start and POST /launch): no session to
    // drive, and the app is closed.
    s.close();
    state.guardLive = false;
    await closeApp();
    throw new Error("the app page loaded before the write guard attached; app closed");
  }
  state.session = s;
  state.guardLive = true;
  state.guardAttachedAt = new Date().toISOString();
}

async function launch() {
  state.firstAppDocumentAt = null;
  state.guardLive = false;
  const env = { ...process.env };
  for (const k of Object.keys(env)) if (k.startsWith("DESKTOP_")) delete env[k];
  env.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = `--remote-debugging-port=${args.cdpPort}`;
  env.DESKTOP_REGISTER_SCHEME = "0"; // WalletConnect needs no link scheme; leave the user's alone
  // The wallet key never reaches the app.
  delete env.WC_WALLET_PRIVATE_KEY;
  delete env.WC_WALLET_KEY_FILE;
  const child = spawn(args.exe, [], { env, stdio: "ignore", detached: false });
  state.child = child;
  state.pid = child.pid;
  state.launches++;
  child.on("exit", (code) => {
    record({ type: "app_exit", pid: child.pid, code });
    if (state.child === child) {
      state.child = null;
      state.pid = null;
    }
  });
  record({ type: "app_launch", pid: child.pid, launch: state.launches });
  await attachGuard();
}

async function closeApp() {
  if (!args.launch) throw new Error("attach-only mode (--no-launch): the harness does not manage the app; close it yourself");
  if (!state.pid) return { closed: true, note: "not running" };
  const pid = state.pid;
  const r = spawnSync(
    "powershell",
    ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", join(repoRoot, "dev", "close-app.ps1"), "-AppPid", String(pid), "-TimeoutSec", "20"],
    { encoding: "utf8" },
  );
  for (let i = 0; i < 100 && state.pid === pid; i++) await sleep(100);
  const closed = r.status === 0 && state.pid !== pid;
  record({ type: "app_close", pid, exit: r.status, closed, output: (r.stdout ?? "").trim().slice(0, 200) });
  // Keep page control while the app still runs; drop it only once it has exited.
  if (closed) {
    state.session?.close();
    state.session = null;
    state.guardLive = false;
  }
  return { closed, output: r.stdout?.trim() };
}

// Finds a wc: URI anywhere in the page, including open shadow roots (AppKit's
// web components keep the QR code's `uri` as a property).
const FIND_WC_URI = `(() => {
  const seen = new Set();
  const stack = [document];
  while (stack.length) {
    const root = stack.pop();
    for (const el of root.querySelectorAll('*')) {
      for (const key of ['uri', 'value']) {
        const v = el[key];
        if (typeof v === 'string' && v.startsWith('wc:') && !seen.has(v)) seen.add(v);
      }
      const attr = el.getAttribute && el.getAttribute('uri');
      if (attr && attr.startsWith('wc:')) seen.add(attr);
      if (el.shadowRoot) stack.push(el.shadowRoot);
    }
  }
  return [...seen];
})()`;

const wallet = await createWallet({
  projectId: process.env.WC_PROJECT_ID,
  storageDir: process.env.WC_WALLET_STORAGE,
  onEvent: record,
});

async function readBody(req) {
  const chunks = [];
  for await (const c of req) chunks.push(c);
  const text = Buffer.concat(chunks).toString("utf8");
  return text ? JSON.parse(text) : {};
}

const routes = {
  "GET /status": async () => {
    let url = null;
    try {
      url = state.session ? await state.session.evaluate("location.href") : null;
    } catch {
      url = null;
    }
    return {
      pid: state.pid,
      url,
      guardAttachedAt: state.guardAttachedAt,
      firstAppDocumentAt: state.firstAppDocumentAt,
      guardLive: state.guardLive,
      wallet: wallet.address,
      sessions: wallet.sessions(),
      events: events.length,
    };
  },
  "GET /events": async (_body, query) => events.slice(Number(query.get("since") ?? 0)),
  "POST /eval": async ({ expression, timeoutMs }) => ({
    value: await state.session.evaluate(expression, { timeoutMs: timeoutMs ?? 30_000, userGesture: true }),
  }),
  "POST /shot": async ({ name }) => {
    if (!/^[\w.-]+$/.test(name ?? "")) throw new Error("name: letters, digits, . _ - only");
    const { data } = await state.session.send("Page.captureScreenshot", { format: "png" });
    const file = join(args.evidence, `${name}.png`);
    writeFileSync(file, Buffer.from(data, "base64"));
    return { file };
  },
  "POST /pair": async ({ uri }) => {
    await wallet.pair(uri);
    return { ok: true };
  },
  "POST /wc-uri": async () => ({ uris: await state.session.evaluate(FIND_WC_URI) }),
  "POST /close": async () => closeApp(),
  "POST /launch": async () => {
    if (!args.launch) throw new Error("attach-only mode (--no-launch): the harness does not start the app");
    if (state.pid) throw new Error("the app is still running; POST /close first");
    await launch();
    return { pid: state.pid };
  },
  "POST /quit": async () => {
    const r = args.launch ? await closeApp() : { closed: false, note: "attach-only: app left running" };
    setTimeout(async () => {
      await wallet.close();
      process.exit(0);
    }, 200);
    return r;
  },
};

// Routes that touch the app page need a guard that was live before the page loaded.
const NEEDS_GUARD = new Set(["POST /eval", "POST /shot", "POST /wc-uri"]);

// Control token: every request must carry it (x-harness-token). Browsers cannot
// add that header to a simple cross-site request, and requests with an Origin
// header or a non-JSON POST body are refused as well.
const controlToken = process.env.WC_HARNESS_TOKEN || randomBytes(24).toString("hex");
const tokenFile = join(args.evidence, "control.token");
writeFileSync(tokenFile, controlToken, { mode: 0o600 });

function authorized(req) {
  if (req.headers.origin) return false;
  if (req.method === "POST" && !String(req.headers["content-type"] ?? "").startsWith("application/json")) return false;
  const given = Buffer.from(String(req.headers["x-harness-token"] ?? ""));
  const want = Buffer.from(controlToken);
  return given.length === want.length && timingSafeEqual(given, want);
}

const server = createServer(async (req, res) => {
  const url = new URL(req.url, "http://127.0.0.1");
  const handler = routes[`${req.method} ${url.pathname}`];
  res.setHeader("content-type", "application/json");
  if (!authorized(req)) {
    res.statusCode = 403;
    res.end(JSON.stringify({ error: "forbidden" }));
    return;
  }
  if (!handler) {
    res.statusCode = 404;
    res.end(JSON.stringify({ error: "no such route" }));
    return;
  }
  try {
    if (NEEDS_GUARD.has(`${req.method} ${url.pathname}`) && (!state.guardLive || !state.session)) {
      throw new Error("no guarded app page (not running, or the guard attached too late)");
    }
    const body = req.method === "POST" ? await readBody(req) : {};
    res.end(JSON.stringify(await handler(body, url.searchParams)));
  } catch (err) {
    res.statusCode = 500;
    res.end(JSON.stringify({ error: String(err?.message ?? err) }));
  }
});
server.listen(args.controlPort, "127.0.0.1");
record({ type: "harness_ready", controlPort: args.controlPort, cdpPort: args.cdpPort, tokenFile });

if (args.launch) {
  try {
    await launch();
  } catch (err) {
    record({ type: "harness_error", message: String(err?.message ?? err) });
    await closeApp().catch(() => undefined);
    await wallet.close();
    process.exit(1);
  }
} else {
  await attachGuard();
}
