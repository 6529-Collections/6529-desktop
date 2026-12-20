#!/usr/bin/env node
// Signed-out checks that need no wallet and no account:
//   A. start-up: the page is not stuck behind DesktopProfileStorageGate (it
//      renders nothing until window.nativeAuth.restoreProfiles settles);
//   B. window.nativeAuth answers profilesReady / restoreProfiles / isAvailable
//      with Electron's shapes;
//   C. the connect flow up to the point a wallet is needed: the Connect button,
//      the wallet modal, and the browser-connector link the Chrome option builds
//      (must use the app's real port and the dev scheme). The system browser is
//      NOT opened: window.api.openExternal* are replaced with recorders first.
//
//   node tests/parity/connect-flow.mjs --cdp-port 9344 --out <dir> [--scheme localcore6529] [--layout fork|website]
//
// --layout (default fork, or PARITY_LAYOUT) is the web bundle the app runs.
// With the website bundle (web/build-web-main.sh) the checks follow the
// website's desktop code: the desktop is recognised through the bridge, not
// the user agent; the
// connect choice is the website's desktop dialog (mobile wallet or browser
// wallet: the browser-connector link must use the app's real port and the dev
// scheme), and Ctrl+F opens the website's own search exactly once.
//
// Exit code 1 if a check fails. Writes <dir>/connect-flow.json and screenshots.

import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { CdpSession, sleep, waitForPage } from "./cdp.mjs";

const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(name);
  return i === -1 ? fallback : args[i + 1];
};
const cdpPort = Number(opt("--cdp-port", "9344"));
const outDir = opt("--out", null);
const expectedScheme = opt("--scheme", "localcore6529");
const layout = opt("--layout", process.env.PARITY_LAYOUT || "fork");
if (!["fork", "website"].includes(layout)) {
  console.error(`--layout must be fork or website (got ${layout})`);
  process.exit(2);
}
if (!outDir) {
  console.error("usage: connect-flow.mjs --cdp-port 9344 --out <dir> [--scheme localcore6529]");
  process.exit(2);
}
mkdirSync(outDir, { recursive: true });

const page = await waitForPage(cdpPort, "http://localhost:");
const base = new URL(page.url).origin;
const s = await CdpSession.connect(page.webSocketDebuggerUrl);
await s.send("Page.enable");
await s.send("Runtime.enable");
const pageErrors = [];
s.on("Runtime.exceptionThrown", ({ exceptionDetails: d }) => pageErrors.push(String(d.exception?.description ?? d.text).slice(0, 300)));

const checks = [];
const skipped = [];
const skip = (name, why) => {
  skipped.push({ name, why });
  console.log(`SKIP ${name}: ${why}`);
};
const check = (name, pass, detail) => {
  checks.push({ name, pass: !!pass, detail });
  console.log(`${pass ? "PASS" : "FAIL"} ${name}${detail !== undefined ? `: ${JSON.stringify(detail)}` : ""}`);
};

async function goto(path) {
  const loaded = s.waitFor("Page.loadEventFired", () => true, 45_000).catch(() => null);
  await s.send("Page.navigate", { url: base + path });
  await loaded;
}

async function shot(name) {
  const r = await s.send("Page.captureScreenshot", { format: "png" });
  writeFileSync(join(outDir, `${name}.png`), Buffer.from(r.data, "base64"));
}

// ---------- A. start-up gate ----------
{
  const t0 = Date.now();
  await s.send("Page.navigate", { url: `${base}/about` });
  let gateMs = null;
  while (Date.now() - t0 < 30_000) {
    const len = await s.evaluate("document.body ? document.body.innerText.trim().length : 0").catch(() => 0);
    if (len > 40) {
      gateMs = Date.now() - t0;
      break;
    }
    await sleep(100);
  }
  check("page renders after start-up (profile gate opens)", gateMs !== null && gateMs < 10_000, { gateMs });
  await sleep(1500);
  const banner = await s.evaluate(`({
    restoreError: document.body.innerText.includes("Your saved profiles could not be opened"),
    saveError: document.body.innerText.includes("Could not save your profiles"),
  })`);
  check("no profile restore/save banner", !banner.restoreError && !banner.saveError, banner);
}

// ---------- B. nativeAuth contract ----------
{
  const r = await s.evaluate(`(async () => {
    const na = window.nativeAuth;
    const out = { type: typeof na, methods: na ? Object.keys(na).sort() : [] };
    if (!na) return out;
    out.isAvailable = await na.isAvailable();
    let t = performance.now();
    out.profilesReady = await na.profilesReady();
    out.profilesReadyMs = Math.round(performance.now() - t);
    t = performance.now();
    const empty = { version: 1, accounts: [], activeAddress: null };
    out.restored = await na.restoreProfiles(empty);
    out.restoreMs = Math.round(performance.now() - t);
    try { await na.restoreProfiles({ version: 2 }); out.invalidRejected = false; }
    catch (e) { out.invalidRejected = e instanceof Error ? e.message : String(e); }
    try { await na.restartProfileRestore(); out.restartRefused = false; }
    catch (e) { out.restartRefused = e instanceof Error ? e.message : String(e); }
    out.replaceable = (() => { try { window.nativeAuth = {}; return window.nativeAuth !== na; } catch { return false; } })();
    return out;
  })()`);
  const electron12 = [
    "createConnectionShare", "createLegacyDesktopConnectionShare", "isAvailable", "profilesReady",
    "redeemConnectionShare", "removeRefreshToken", "restartProfileRestore", "restoreProfiles",
    "saveProfiles", "sessionLogin", "sessionLogout", "sessionRefresh",
  ];
  check("nativeAuth has Electron's 12 methods", JSON.stringify(r.methods) === JSON.stringify(electron12), r.methods);
  check("nativeAuth.isAvailable() is a boolean", typeof r.isAvailable === "boolean", r.isAvailable);
  check("nativeAuth.profilesReady() resolves undefined promptly", r.profilesReady === undefined && r.profilesReadyMs < 2000, { ms: r.profilesReadyMs });
  check(
    "nativeAuth.restoreProfiles(empty) returns an empty v1 state promptly",
    r.restored && r.restored.version === 1 && Array.isArray(r.restored.accounts) && r.restored.accounts.length === 0 && r.restored.activeAddress === null && r.restoreMs < 5000,
    { restored: r.restored, ms: r.restoreMs },
  );
  check("nativeAuth.restoreProfiles(invalid) rejects with an Error", typeof r.invalidRejected === "string", r.invalidRejected);
  check("nativeAuth.restartProfileRestore() refused when nothing failed", typeof r.restartRefused === "string", r.restartRefused);
  check("window.nativeAuth cannot be replaced by the page", r.replaceable === false);
}

// ---------- C. connect flow ----------
{
  // A signed-out page whose only action is the wallet Connect button.
  await goto("/notifications");
  await sleep(4000);
  const info = await s.evaluate("window.api.getInfo()");
  check("getInfo().port is the page's port", String(info.port) === new URL(base).port, { port: info.port, origin: base });
  check(`getInfo().scheme is ${expectedScheme}`, info.scheme === expectedScheme, info.scheme);
  // The renderer sniffs navigator.userAgent for "Electron" in several places
  // (wallet stack preload, E2EE platform, Alchemy proxy); see
  // src-tauri/bridge-js/05-electron-ua-compat.js.
  const ua = await s.evaluate("navigator.userAgent");
  if (layout === "fork") {
    check("page user agent carries the Electron token the renderer sniffs", ua.includes("Electron"), ua);
  } else {
    // helpers/desktop-shell.ts isDesktopShell() in the website, verbatim logic.
    const shell = await s.evaluate(`(() => {
      const fn = (o, m) => typeof o === "object" && o !== null && !Array.isArray(o) && typeof o[m] === "function";
      return fn(window.api, "openExternal") && fn(window.nativeAuth, "sessionLogin");
    })()`);
    check("the website's isDesktopShell() is true (bridge, not user agent)", shell === true, { userAgentHasElectron: ua.includes("Electron") });
  }

  // Record instead of opening the system browser.
  await s.evaluate(`(() => {
    window.__parityOpened = [];
    for (const fn of ["openExternal", "openExternalChrome", "openExternalFirefox", "openExternalBrave"]) {
      window.api[fn] = (url) => { window.__parityOpened.push({ fn, url: String(url) }); };
    }
    return true;
  })()`);

  const clicked = await s.evaluate(`(() => {
    const seen = (e) => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
    const cands = Array.from(document.querySelectorAll("button, a, [role=button]")).filter(seen);
    const label = (e) => (e.innerText || e.getAttribute("aria-label") || "").replace(/\\s+/g, " ").trim();
    const el = cands.find((e) => /^(connect( wallet)?|sign in|log in)$/i.test(label(e)));
    if (!el) return { found: false, labels: cands.map(label).filter(Boolean).slice(0, 40) };
    el.click();
    return { found: true, label: label(el) };
  })()`);
  check("Connect button present and clickable", clicked.found, clicked.found ? clicked.label : clicked.labels);

  // Deep search (AppKit renders in nested shadow roots) for a wallet option.
  const DEEP = `(text) => {
    const stack = [document];
    while (stack.length) {
      const root = stack.pop();
      for (const el of root.querySelectorAll("*")) {
        if (el.shadowRoot) stack.push(el.shadowRoot);
        const own = Array.from(el.childNodes).filter((n) => n.nodeType === 3).map((n) => n.textContent).join("").trim();
        if (own === text) {
          const r = el.getBoundingClientRect();
          if (r.width > 0 && r.height > 0) return el;
        }
      }
    }
    return null;
  }`;
  if (layout === "website") {
    // The website's desktop connect choice (PR #4905): a mobile wallet
    // (WalletConnect) or a browser wallet (browser connector, PR #4904); no
    // seed wallets. Every Connect entry must open it; the first clicked above
    // is the sidebar's account button. The flow below continues from the home
    // page's own Connect button.
    const OPENED = `(() => {
      const find = ${DEEP};
      const d = Array.from(document.querySelectorAll("[role=dialog]")).some((e) => /Connect a wallet/.test(e.innerText || ""));
      return d ? "desktop dialog" : find("WalletConnect") ? "AppKit modal" : "nothing";
    })()`;
    let firstEntry = "nothing";
    for (let i = 0; i < 20 && clicked.found && firstEntry === "nothing"; i++) {
      await sleep(250);
      firstEntry = await s.evaluate(OPENED);
    }
    check(`the first Connect entry (${clicked.label}) opens the desktop connect dialog`, firstEntry === "desktop dialog", firstEntry);
    await shot("connect-first-entry");
    await goto("/");
    await sleep(2000);
    const pageButton = await s.evaluate(`(() => {
      const seen = (e) => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
      const el = Array.from(document.querySelectorAll("main button, main a")).filter(seen).find((e) => /^connect wallet$/i.test((e.innerText || "").trim()));
      if (!el) return false;
      el.click();
      return true;
    })()`);
    check("home page Connect wallet button present", pageButton);
    // The reload dropped the recorders: install them again.
    await s.evaluate(`(() => {
      window.__parityOpened = [];
      for (const fn of ["openExternal", "openExternalChrome", "openExternalFirefox", "openExternalBrave"]) {
        window.api[fn] = (url) => { window.__parityOpened.push({ fn, url: String(url) }); };
      }
      return true;
    })()`);
    let dialog = null;
    for (let i = 0; i < 40 && pageButton; i++) {
      dialog = await s.evaluate(`(() => {
        const find = ${DEEP};
        const d = Array.from(document.querySelectorAll("[role=dialog]")).find((e) => /Connect a wallet/.test(e.innerText || ""));
        return { open: !!d, options: ["Scan with a phone wallet", "Scan with a mobile wallet", "Use a browser wallet", "Seed Wallet"].filter((t) => find(t)).map((t) => t.replace("mobile", "phone")),
          dialogs: Array.from(document.querySelectorAll("[role=dialog]")).map((e) => (e.innerText || "").slice(0, 40)), appkitOpen: !!find("WalletConnect") };
      })()`);
      if (dialog.open && dialog.options.length >= 2) break;
      await sleep(250);
    }
    check("desktop connect dialog offers a mobile wallet and a browser wallet, no seed wallet",
      dialog?.open && dialog.options.includes("Scan with a phone wallet") && dialog.options.includes("Use a browser wallet") && !dialog.options.includes("Seed Wallet"), dialog);
    await shot("connect-dialog");
    const before = Date.now();
    await s.evaluate(`(() => { const el = (${DEEP})("Use a browser wallet"); if (el) (el.closest("button") || el).click(); return !!el; })()`);
    let opened = [];
    for (let i = 0; i < 40; i++) {
      opened = await s.evaluate("window.__parityOpened || []");
      if (opened.length) break;
      await sleep(250);
    }
    const first = opened[0];
    check("browser wallet asks the host to open a browser-connector link", !!first && first.fn === "openExternal", first?.fn);
    if (first) {
      const u = new URL(first.url);
      const params = Object.fromEntries(u.searchParams);
      const expires = Number(params.expires);
      check("link uses the app's real origin", u.origin === base, u.origin);
      check("link path is /browser-connector", u.pathname === "/browser-connector", u.pathname);
      check(`link scheme param is ${expectedScheme}`, params.scheme === expectedScheme, params.scheme);
      check("link carries a request id and a near expiry", /^[A-Za-z0-9_-]{22,64}$/.test(params.request || "") && expires > before && expires <= before + 240_000, {
        requestIdLength: (params.request || "").length,
        expiresInS: Math.round((expires - before) / 1000),
      });
      const res = await fetch(first.url);
      check("browser-connector page is served by the local server", res.status === 200, res.status);
    }
    await shot("connect-waiting");
    const waiting = await s.evaluate(`(() => { const d = Array.from(document.querySelectorAll("[role=dialog]")).find((e) => /Connect a wallet/.test(e.innerText || "")); return d ? d.innerText.split(String.fromCharCode(10)).join(" ").slice(0, 300) : null; })()`);
    const cancelled = await s.evaluate(`(() => { const el = (${DEEP})("Cancel"); if (!el) return false; (el.closest("button") || el).click(); return true; })()`);
    check("dialog shows the waiting state and can cancel", !!waiting && cancelled, waiting);
    await sleep(500);
    // The mobile wallet option: Reown AppKit with WalletConnect only.
    await s.evaluate(`(() => { const el = (${DEEP})("Scan with a phone wallet") || (${DEEP})("Scan with a mobile wallet"); if (el) (el.closest("button") || el).click(); return !!el; })()`);
    let appkit = null;
    for (let i = 0; i < 60; i++) {
      appkit = await s.evaluate(`(() => {
        const find = ${DEEP};
        const m = document.querySelector("w3m-modal, appkit-modal");
        return { modal: !!m, walletConnect: !!find("WalletConnect") || !!find("Scan this QR Code with your phone") || !!document.querySelector("w3m-modal wui-qr-code, wui-qr-code"),
          // Browser-extension and wallet-list entries must be absent;
          // WalletConnect's recommended mobile wallets (QR) may show.
          others: ["Search Wallet", "All Wallets", "Coinbase Wallet", "Browser Wallet", "Installed"].filter((t) => find(t)),
          recommended: ["MetaMask", "Trust Wallet", "My Wallet", "Binance Wallet", "Rainbow"].filter((t) => find(t)) };
      })()`);
      if (appkit.modal && appkit.walletConnect) break;
      await sleep(250);
    }
    check("mobile wallet opens AppKit with WalletConnect only (no injected or wallet list)", appkit?.modal && appkit.walletConnect && appkit.others.length === 0, appkit);
    await shot("connect-modal");
  }
  // The desktop "Choose Connector" dialog groups options (Seed Wallet,
  // Browser, Third-Party); Chrome/Firefox/Brave appear under "Browser".
  let modal = null;
  let expanded = false;
  for (let i = 0; i < 60 && clicked.found && layout === "fork"; i++) {
    modal = await s.evaluate(`(() => {
      const find = ${DEEP};
      const groups = ["Seed Wallet", "Browser", "Third-Party"].filter((t) => find(t));
      const opts = ["Chrome", "Firefox", "Brave"].filter((t) => find(t));
      return { open: groups.length > 0 || opts.length > 0, groups, options: opts };
    })()`);
    if (modal.options.includes("Chrome")) break;
    if (modal.groups.includes("Browser") && !expanded) {
      await s.evaluate(`(() => { const el = (${DEEP})("Browser"); (el.closest("button") || el).click(); return true; })()`);
      expanded = true;
    }
    await sleep(250);
  }
  if (layout === "fork") {
    check("wallet modal opens with browser-wallet options", modal?.options.includes("Chrome"), modal);
    await shot("connect-modal");
  }

  if (modal?.options.includes("Chrome")) {
    await s.evaluate(`(() => {
      const el = (${DEEP})("Chrome");
      let target = el;
      for (let n = el; n; n = n.parentNode || n.host) {
        if (n.tagName && /^(BUTTON|WUI-LIST-WALLET|WUI-LIST-ITEM|W3M-LIST-WALLET)$/.test(n.tagName)) { target = n; break; }
        if (n === document) break;
      }
      target.click();
      return target.tagName;
    })()`);
    let opened = [];
    for (let i = 0; i < 40; i++) {
      opened = await s.evaluate("window.__parityOpened || []");
      if (opened.length) break;
      await sleep(250);
    }
    await shot("connect-after-chrome");
    const first = opened[0];
    check("Chrome option asks the host to open a browser-connector link", !!first && first.fn === "openExternalChrome", first?.fn);
    if (first) {
      const u = new URL(first.url);
      const params = Object.fromEntries(u.searchParams);
      check("link uses the app's real origin", u.origin === base, u.origin);
      check("link path is /browser-connector", u.pathname === "/browser-connector", u.pathname);
      check(`link scheme param is ${expectedScheme}`, params.scheme === expectedScheme, params.scheme);
      check("link asks for a desktop session connect", params.task === "connect" && !!params.requestId && !!params.authMode, {
        task: params.task,
        authMode: params.authMode,
        chainId: params.chainId,
      });
      const res = await fetch(`${base}/browser-connector?task=connect&scheme=${params.scheme}`);
      check("browser-connector page is served by the local server", res.status === 200, res.status);
    }
  }
  await s.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 }).catch(() => null);
  await goto("/");
}

// ---------- D. search (Ctrl+F opens the desktop search) ----------
if (layout === "website") {
  // PR #4908: Ctrl+F -> window.api.onOpenSearch -> the site search, exactly one.
  await s.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 }).catch(() => null);
  await goto("/");
  await sleep(3000);
  const COUNT = `(() => {
    const seen = (e) => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
    const inputs = Array.from(document.querySelectorAll("input")).filter((i) => seen(i) && /search/i.test((i.placeholder || "") + (i.type || "") + (i.getAttribute("aria-label") || "")));
    const dialogs = Array.from(document.querySelectorAll("[role=dialog]")).filter((d) => seen(d) && d.querySelector("input"));
    const a = document.activeElement;
    return { searchInputs: inputs.length, searchDialogs: dialogs.length, focusedSearch: !!a && inputs.includes(a) };
  })()`;
  const before = await s.evaluate(COUNT);
  const ctrlF = async () => {
    for (const type of ["keyDown", "keyUp"]) {
      await s.send("Input.dispatchKeyEvent", { type, key: "f", code: "KeyF", windowsVirtualKeyCode: 70, modifiers: 2 });
    }
    await sleep(1500);
  };
  await ctrlF();
  const once = await s.evaluate(COUNT);
  await ctrlF();
  const twice = await s.evaluate(COUNT);
  check("Ctrl+F opens the site search exactly once (and again does not add another)",
    once.searchDialogs === 1 && once.focusedSearch && twice.searchDialogs === 1, { before, once, twice });
  await shot("search");
  await s.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 }).catch(() => null);
} else {
  await sleep(3000);
  const before = await s.evaluate(`document.querySelectorAll('input[type="search"], input[placeholder*="earch" i]').length`);
  for (const type of ["keyDown", "keyUp"]) {
    await s.send("Input.dispatchKeyEvent", { type, key: "f", code: "KeyF", windowsVirtualKeyCode: 70, modifiers: 2 });
  }
  await sleep(1500);
  const r = await s.evaluate(`(() => {
    const inputs = Array.from(document.querySelectorAll('input')).filter((i) => {
      const b = i.getBoundingClientRect(); return b.width > 0 && b.height > 0 && /search/i.test((i.placeholder || "") + (i.type || "") + (i.getAttribute("aria-label") || ""));
    });
    const a = document.activeElement;
    const ab = a && a.getBoundingClientRect();
    return {
      visibleSearchInputs: inputs.length,
      focusedInput: !!a && a.tagName === "INPUT" && ab.width > 0 && ab.height > 0,
      focusedPlaceholder: a && a.tagName === "INPUT" ? a.placeholder || a.getAttribute("aria-label") || "" : null,
    };
  })()`);
  check("Ctrl+F opens and focuses a search box", r.visibleSearchInputs > 0 || r.focusedInput, { before, ...r });
  await shot("search");
  await s.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27 }).catch(() => null);
}

check("no uncaught page errors during these checks", pageErrors.length === 0, pageErrors.slice(0, 5));
writeFileSync(join(outDir, "connect-flow.json"), JSON.stringify({ base, layout, checks, skipped, pageErrors }, null, 2));
s.close();
const failed = checks.filter((c) => !c.pass).length;
console.log(`${checks.length - failed}/${checks.length} checks passed`);
process.exitCode = failed ? 1 : 0;
