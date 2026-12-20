#!/usr/bin/env node
// Parity suite runner. Loads every route in ROUTES in one page and records, per
// route: document status (and redirects), title, visible text length, headings and
// landmarks, error boundary, console errors, page errors, failed network requests
// grouped by host, bridge errors and a full-page screenshot.
//
//   Desktop (6529 Desktop running with --remote-debugging-port, see docs/parity.md):
//     node tests/parity/run.mjs --target desktop --cdp-port 9344 --out <dir>
//   Website baseline (headless Chromium, signed out, polite single pass):
//     node tests/parity/run.mjs --target web --base https://6529.io --out <dir>
//
//   Desktop, signed in (an instance someone already signed in; the suite takes no
//   credentials and never signs anything, see docs/parity.md):
//     node tests/parity/run.mjs --target desktop --signed-in --cdp-port 9344 --out <dir>
//
// Options: --only <regex> (route filter), --no-screenshots, --settle-ms <n>,
// --delay-ms <n> (pause between routes; web default 2000), --browser <path>,
// --viewport <w>x<h> (web; default: the size recorded by the desktop run in --out),
// --layout fork|website (desktop: which web bundle the app runs; default fork,
// or PARITY_LAYOUT. With `website` the fork-only pages must answer 404).

import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { CdpSession, sleep, waitForPage } from "./cdp.mjs";
import { bridgeErrorsFrom, isAppAssetUrl, routeSlug } from "./classify.mjs";
import { BRIDGE_PROBE_SOURCE, COLLECT_SOURCE, SESSION_SOURCE } from "./probe.mjs";
import { routesFor } from "./routes.mjs";

const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(name);
  return i === -1 ? fallback : args[i + 1];
};
const flag = (name) => args.includes(name);

const target = opt("--target", "desktop");
const outDir = opt("--out", null);
if (!outDir || !["desktop", "web"].includes(target)) {
  console.error("usage: run.mjs --target desktop|web --out <dir> [--cdp-port 9344] [--base https://6529.io]");
  process.exit(2);
}
const only = opt("--only", null);
const signedIn = flag("--signed-in");
if (signedIn && target !== "desktop") {
  console.error("--signed-in needs --target desktop");
  process.exit(2);
}
const runName = signedIn ? "desktop-signed-in" : target;
const screenshots = !flag("--no-screenshots");
const settleMs = Number(opt("--settle-ms", "1500"));
const delayMs = Number(opt("--delay-ms", target === "web" ? "2000" : "0"));
const layout = opt("--layout", process.env.PARITY_LAYOUT || "fork");
const routes = routesFor(layout).filter((r) => (target === "web" ? r.web !== false : true)).filter(
  (r) => !only || new RegExp(only).test(r.path),
);

const MAX_SHOT_HEIGHT = 6000; // CSS px; long feeds are cut here
const shotDir = join(outDir, runName);
mkdirSync(shotDir, { recursive: true });

// ---------- attach ----------

let browserProc = null;
let cdpPort;
let profileDir = null;
let base;
let session;

if (target === "desktop") {
  cdpPort = Number(opt("--cdp-port", process.env.CDP_PORT || "9344"));
  const page = await waitForPage(cdpPort, "http://localhost:");
  base = new URL(page.url).origin;
  session = await CdpSession.connect(page.webSocketDebuggerUrl);
} else {
  base = opt("--base", "https://6529.io").replace(/\/$/, "");
  const browser = opt("--browser", process.env.PARITY_BROWSER || findChromium());
  if (!browser) throw new Error("no Chromium found; pass --browser <path>");
  const port = await freePort();
  cdpPort = port;
  profileDir = mkdtempSync(join(tmpdir(), "parity-chromium-"));
  const viewport = parseViewport(opt("--viewport", null)) ?? desktopViewport(outDir) ?? { width: 1264, height: 801 };
  browserProc = spawn(
    browser,
    [
      "--headless=new",
      `--remote-debugging-port=${port}`,
      `--user-data-dir=${profileDir}`,
      `--window-size=${viewport.width},${viewport.height}`,
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-extensions",
      "--mute-audio",
      "about:blank",
    ],
    { stdio: "ignore" },
  );
  const page = await waitForPage(port, "about:blank", 30_000);
  session = await CdpSession.connect(page.webSocketDebuggerUrl);
  await session.send("Emulation.setDeviceMetricsOverride", {
    width: viewport.width,
    height: viewport.height,
    deviceScaleFactor: 1,
    mobile: false,
  });
}

// ---------- event collection ----------

let rec = null; // the current route's record
const requests = new Map(); // requestId -> {url, type, start}
let mainFrameId = null;

function registerListeners(session) {
  session.on("Network.requestWillBeSent", (p) => {
    if (!rec) return;
    if (p.redirectResponse && p.type === "Document" && p.frameId === mainFrameId) {
      rec.redirects.push({ from: redactQuery(p.redirectResponse.url), status: p.redirectResponse.status, to: redactQuery(p.request.url) });
    }
    requests.set(p.requestId, { url: p.request.url, type: p.type, start: Date.now() });
    const u = safeUrl(p.request.url);
    if (u && u.origin === base) {
      const kind = localKind(u, p.type);
      rec.localRequests[kind] = (rec.localRequests[kind] ?? 0) + 1;
      if (kind === "route-handler") rec.routeHandlerCalls.add(u.pathname);
    }
  });
  session.on("Network.responseReceived", (p) => {
    if (!rec) return;
    const { response, type, frameId } = p;
    if (type === "Document" && frameId === mainFrameId && rec.documentStatus === null) {
      rec.documentStatus = response.status;
      rec.documentUrl = redactQuery(response.url);
      rec.documentHeaders = pickHeaders(response.headers);
    }
    if (response.status >= 400) addFailure(response.url, `HTTP ${response.status}`, type);
  });
  session.on("Network.loadingFinished", (p) => requests.delete(p.requestId));
  session.on("Network.loadingFailed", (p) => {
    const r = requests.get(p.requestId);
    requests.delete(p.requestId);
    if (!rec || !r) return;
    if (p.canceled) {
      rec.canceledRequests += 1;
      return;
    }
    let reason = p.errorText;
    if (p.blockedReason) reason = `blocked:${p.blockedReason}`;
    else if (p.corsErrorStatus) reason = `cors:${p.corsErrorStatus.corsError}`;
    addFailure(r.url, reason, r.type);
  });
  session.on("Runtime.consoleAPICalled", (p) => {
    if (!rec || (p.type !== "error" && p.type !== "assert")) return;
    const text = p.args.map((a) => a.value ?? a.description ?? a.type).join(" ");
    pushCapped(rec.consoleErrors, { source: "console", text: text.slice(0, 500) });
  });
  session.on("Log.entryAdded", ({ entry }) => {
    if (!rec || entry.level !== "error") return;
    const where = entry.url ? ` (${redactQuery(entry.url)})` : "";
    pushCapped(rec.consoleErrors, { source: entry.source, text: `${entry.text}${where}`.slice(0, 500) });
  });
  session.on("Runtime.exceptionThrown", ({ exceptionDetails: d }) => {
    if (!rec) return;
    const text = d.exception?.description ?? d.exception?.value ?? d.text;
    pushCapped(rec.pageErrors, { text: String(text).slice(0, 700) });
  });
}
registerListeners(session);

function addFailure(url, reason, type) {
  const u = safeUrl(url);
  let host = "(invalid)";
  if (u) host = u.origin === base ? "(app)" : u.host;
  const appAsset = !!u && u.origin === base && isAppAssetUrl(u);
  pushCapped(rec.failedRequests, { host, url: redactQuery(url), reason, type, appAsset }, 200);
}

async function enableDomains() {
  await session.send("Page.enable");
  await session.send("Runtime.enable");
  await session.send("Log.enable");
  await session.send("Network.enable");
  await session.send("Page.addScriptToEvaluateOnNewDocument", { source: BRIDGE_PROBE_SOURCE });
  if (signedIn) await enableReadOnlyGuard(session);
  const tree = await session.send("Page.getFrameTree");
  mainFrameId = tree.frameTree.frame.id;
}
await enableDomains();

// If the DevTools socket drops, attach again to the same page and go on.
async function reattach() {
  const targets = await (await fetch(`http://127.0.0.1:${cdpPort}/json/list`)).json();
  const page = targets.find((t) => t.type === "page" && t.url.startsWith(base));
  if (!page) throw new Error("page target gone");
  session = await CdpSession.connect(page.webSocketDebuggerUrl);
  registerListeners(session);
  await enableDomains();
}

// ---------- run ----------

const env = {
  target,
  base,
  layout: target === "desktop" ? layout : null,
  startedAt: new Date().toISOString(),
  userAgent: await session.evaluate("navigator.userAgent"),
};
const results = [];
if (signedIn) {
  env.signedIn = true;
  env.sessionAtStart = await session.evaluate(SESSION_SOURCE);
  if (!env.sessionAtStart.signedIn) {
    console.error(`--signed-in: the app is not signed in (${JSON.stringify(env.sessionAtStart)}). Sign in in the app first.`);
    process.exit(3);
  }
  if (env.sessionAtStart.refreshTokenInPage) console.error("WARNING: a refresh token is stored in page storage");
}
console.log(`parity ${runName}: ${routes.length} routes against ${base}`);

for (const route of routes) {
  const url = base + route.path;
  if (session.closed) {
    console.log("DevTools socket closed; attaching again");
    await reattach();
  }
  rec = {
    path: route.path,
    area: route.area,
    template: route.template ?? null,
    web: route.web,
    expectStatus: route.expectStatus ?? 200,
    absent: route.absent === true,
    documentStatus: null,
    documentUrl: null,
    documentHeaders: {},
    redirects: [],
    consoleErrors: [],
    pageErrors: [],
    failedRequests: [],
    canceledRequests: 0,
    localRequests: {},
    routeHandlerCalls: new Set(),
    loadMs: null,
    timedOut: false,
    blockedWrites: [],
  };
  requests.clear();
  const t0 = Date.now();
  try {
    const loaded = session.waitFor("Page.loadEventFired", () => true, 45_000).catch(() => {
      rec.timedOut = true;
    });
    const nav = await session.send("Page.navigate", { url });
    if (nav.errorText) rec.navigationError = nav.errorText;
    await loaded;
    rec.loadMs = Date.now() - t0;
    await networkQuiet(1500, 15_000);
    await sleep(settleMs);
    Object.assign(rec, await session.evaluate(COLLECT_SOURCE));
    if (signedIn) rec.session = await session.evaluate(SESSION_SOURCE);
    if (screenshots) rec.screenshot = await fullPageShot(join(shotDir, `${routeSlug(route.path)}.png`));
  } catch (err) {
    rec.runnerError = String(err.message ?? err);
  }
  rec.routeHandlerCalls = [...rec.routeHandlerCalls];
  rec.bridgeErrors = bridgeErrorsFrom(rec);
  rec.failedByHost = groupByHost(rec.failedRequests);
  results.push(rec);
  console.log(
    `${String(rec.documentStatus ?? "---").padEnd(4)} ${route.path.padEnd(52)} text=${String(rec.textLength ?? "-").padStart(6)} ` +
      `console=${rec.consoleErrors.length} page=${rec.pageErrors.length} failed=${rec.failedRequests.length} bridge=${rec.bridgeErrors.length}` +
      `${signedIn ? ` signedIn=${rec.session?.signedIn ?? "?"} blockedWrites=${rec.blockedWrites.length}` : ""}` +
      `${rec.errorBoundary ? " ERROR-BOUNDARY" : ""}${rec.runnerError ? ` RUNNER: ${rec.runnerError}` : ""}`,
  );
  rec = null;
  if (delayMs) await sleep(delayMs);
}

if (signedIn) env.sessionAtEnd = await session.evaluate(SESSION_SOURCE).catch(() => null);
writeFileSync(join(outDir, `${runName}.json`), JSON.stringify({ env, results }, null, 2));
console.log(`wrote ${join(outDir, `${runName}.json`)}`);

session.close();
if (browserProc) {
  browserProc.kill();
  await sleep(1000);
  try {
    rmSync(profileDir, { recursive: true, force: true });
  } catch {
    // Chromium may still hold files for a moment; the temp dir is harmless.
  }
}

// ---------- helpers ----------

// Signed-in runs are read-only: every page request to the 6529 backend that is not
// GET/HEAD/OPTIONS fails in the page before it is sent (pages such as /notifications
// mark items read on open). The native bridge's own calls are not page requests.
async function enableReadOnlyGuard(s) {
  s.on("Fetch.requestPaused", ({ requestId, request }) => {
    if (["GET", "HEAD", "OPTIONS"].includes(request.method)) {
      s.send("Fetch.continueRequest", { requestId }).catch(() => undefined);
      return;
    }
    const u = safeUrl(request.url);
    if (rec) pushCapped(rec.blockedWrites, `${request.method} ${u ? u.host + u.pathname : "?"}`);
    s.send("Fetch.failRequest", { requestId, errorReason: "BlockedByClient" }).catch(() => undefined);
  });
  await s.send("Fetch.enable", { patterns: [{ urlPattern: "*://*.6529.io/*" }, { urlPattern: "*://6529.io/*" }] });
}


async function networkQuiet(quietMs, maxMs) {
  const deadline = Date.now() + maxMs;
  let quietSince = Date.now();
  while (Date.now() < deadline) {
    const now = Date.now();
    // Long-lived requests (streams, long polls) do not hold the page open.
    const busy = [...requests.values()].some(
      (r) => now - r.start < 10_000 && r.type !== "WebSocket" && r.type !== "EventSource",
    );
    if (busy) quietSince = now;
    else if (now - quietSince >= quietMs) return;
    await sleep(200);
  }
}

async function fullPageShot(file) {
  const m = await session.send("Page.getLayoutMetrics");
  const size = m.cssContentSize ?? m.contentSize;
  const vp = m.cssLayoutViewport ?? m.layoutViewport;
  const width = Math.max(1, Math.ceil(Math.max(size.width, vp.clientWidth)));
  const height = Math.max(1, Math.min(Math.ceil(Math.max(size.height, vp.clientHeight)), MAX_SHOT_HEIGHT));
  // CSS-pixel sized images (scale 1/devicePixelRatio): a 1.5x display would
  // otherwise produce frames large enough to drop the DevTools socket.
  const dpr = (await session.evaluate("devicePixelRatio")) || 1;
  const shot = await session.send(
    "Page.captureScreenshot",
    { format: "png", captureBeyondViewport: true, clip: { x: 0, y: 0, width, height, scale: 1 / dpr } },
    60_000,
  );
  writeFileSync(file, Buffer.from(shot.data, "base64"));
  return { file: file.split(/[\\/]/).slice(-2).join("/"), width, height };
}

function localKind(u, type) {
  const p = u.pathname;
  if (type === "Document") return "document";
  if (p.startsWith("/_next/static/") || p.startsWith("/_next/image")) return "static";
  if (p.startsWith("/api/")) return "route-handler";
  if (u.searchParams.has("_rsc")) return "rsc";
  return /\.[a-z0-9]{2,5}$/i.test(p) ? "public-file" : "other";
}

function groupByHost(list) {
  const out = {};
  for (const f of list) {
    out[f.host] ??= { count: 0, reasons: {} };
    out[f.host].count += 1;
    out[f.host].reasons[f.reason] = (out[f.host].reasons[f.reason] ?? 0) + 1;
  }
  return out;
}

function pickHeaders(h) {
  const keep = ["content-type", "x-nextjs-cache", "x-nextjs-prerender", "x-nextjs-stale-time", "cache-control", "location", "x-cache"];
  const out = {};
  for (const [k, v] of Object.entries(h)) if (keep.includes(k.toLowerCase())) out[k.toLowerCase()] = v;
  return out;
}

function pushCapped(list, item, cap = 100) {
  if (list.length < cap) list.push(item);
}

function safeUrl(s) {
  try {
    return new URL(s);
  } catch {
    return null;
  }
}

// Query strings can carry addresses or tokens; keep only the path in results.
function redactQuery(s) {
  const u = safeUrl(s);
  if (!u) return String(s).slice(0, 200);
  return `${u.origin}${u.pathname}${u.search ? "?…" : ""}`.slice(0, 300);
}

function parseViewport(s) {
  const m = s && /^(\d+)x(\d+)$/.exec(s);
  return m ? { width: Number(m[1]), height: Number(m[2]) } : null;
}

function desktopViewport(dir) {
  const file = join(dir, "desktop.json");
  if (!existsSync(file)) return null;
  const first = JSON.parse(readFileSync(file, "utf8")).results.find((r) => r.viewport);
  return first?.viewport ?? null;
}

function findChromium() {
  const local = process.env.LOCALAPPDATA;
  if (local && existsSync(join(local, "ms-playwright"))) {
    const dirs = readdirSync(join(local, "ms-playwright"))
      .filter((d) => /^chromium-\d+$/.test(d))
      .sort((a, b) => Number(b.split("-")[1]) - Number(a.split("-")[1]));
    for (const d of dirs) {
      const exe = join(local, "ms-playwright", d, "chrome-win64", "chrome.exe");
      if (existsSync(exe)) return exe;
    }
  }
  for (const exe of [
    "C:/Program Files/Google/Chrome/Application/chrome.exe",
    "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  ]) {
    if (existsSync(exe)) return exe;
  }
  return null;
}

function freePort() {
  return new Promise((resolve, reject) => {
    const srv = createServer();
    srv.listen(0, "127.0.0.1", () => {
      const { port } = srv.address();
      srv.close(() => resolve(port));
    });
    srv.on("error", reject);
  });
}
