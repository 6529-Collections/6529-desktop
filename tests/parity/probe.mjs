// Page-side code: the bridge probe (installed before page scripts run) and the
// per-route collector (evaluated after the page settles).

export const BRIDGE_NAMES = [
  "api",
  "nativeAuth",
  "desktopWallet",
  "store",
  "notifications",
  "updater",
  "seedConnector",
  "walletPasswords",
  "localDb",
];

// Wraps each window.<bridge> object in a Proxy that records reads of members
// that do not exist, calls that throw and promises that reject. Objects whose
// window property cannot be replaced (window.nativeAuth is frozen and
// non-writable, like Electron's contextBridge) are reported as "sealed"; their
// failures still surface as page errors. Keys the page probes for feature
// detection (then, toJSON, Symbol keys, React internals) are ignored.
export const BRIDGE_PROBE_SOURCE = `(() => {
  if (window.__parityBridge) return;
  const NAMES = ${JSON.stringify(BRIDGE_NAMES)};
  const IGNORE = new Set(["then", "toJSON", "constructor", "$$typeof", "__esModule", "nodeType", "asymmetricMatch"]);
  const log = [];
  const push = (e) => { if (log.length < 500) log.push(e); };
  const state = {};
  Object.defineProperty(window, "__parityBridge", {
    value: { state, drain: () => log.splice(0, log.length) },
    configurable: true,
  });
  const msg = (err) => String((err && err.message) || err).slice(0, 300);
  const wrappers = new WeakMap();
  const wrap = (name, key, fn) => {
    if (wrappers.has(fn)) return wrappers.get(fn);
    const w = function (...args) {
      let r;
      try {
        r = fn.apply(this, args);
      } catch (err) {
        push({ kind: "threw", member: name + "." + key, message: msg(err) });
        throw err;
      }
      if (r && typeof r.then === "function") {
        r.then(undefined, (err) => push({ kind: "rejected", member: name + "." + key, message: msg(err) }));
      }
      return r;
    };
    wrappers.set(fn, w);
    return w;
  };
  for (const name of NAMES) {
    const obj = window[name];
    if (obj === undefined) { state[name] = "absent"; continue; }
    if (obj === null || typeof obj !== "object") { state[name] = typeof obj; continue; }
    const desc = Object.getOwnPropertyDescriptor(window, name);
    const frozen = Object.isFrozen(obj);
    const proxy = new Proxy(obj, {
      get(target, key, receiver) {
        const value = Reflect.get(target, key, receiver);
        if (typeof key !== "string" || IGNORE.has(key) || key.startsWith("@@")) return value;
        if (value === undefined && !(key in target)) push({ kind: "missing", member: name + "." + key });
        if (typeof value === "function" && !frozen) return wrap(name, key, value);
        return value;
      },
    });
    try {
      if (desc && desc.configurable) {
        Object.defineProperty(window, name, { value: proxy, writable: !!desc.writable, configurable: true, enumerable: !!desc.enumerable });
      } else if (desc && desc.writable) {
        window[name] = proxy;
      } else {
        state[name] = "sealed";
        continue;
      }
      state[name] = window[name] === proxy ? (frozen ? "missing-only" : "probed") : "sealed";
    } catch (err) {
      state[name] = "sealed";
    }
  }
})();`;

// Collected after the page settles. Returns plain JSON.
// Written as a real function (no escaping pitfalls) and sent as its source.
function collect() {
  const body = document.body;
  const text = body ? body.innerText || "" : "";
  const visible = text.replace(/\s+/g, " ").trim();
  const q = (sel) => document.querySelectorAll(sel);
  // Only headings a person can see: rendered, non-zero size, not clipped away.
  const seen = (e) => {
    const r = e.getBoundingClientRect();
    const visible = e.checkVisibility ? e.checkVisibility({ opacityProperty: true, visibilityProperty: true }) : true;
    return visible && r.width > 2 && r.height > 2;
  };
  const texts = (sel, n) => Array.from(q(sel)).filter(seen).map((e) => (e.innerText || e.textContent || "").replace(/\s+/g, " ").trim()).filter(Boolean).slice(0, n);
  // The not-found page reuses the error artwork; it is not an error boundary.
  const notFound = /^404\b/.test(document.title) || /404 - NOT FOUND/i.test(document.title);
  const errorBoundary =
    !notFound &&
    (document.title === "6529 Error" ||
      !!document.querySelector('img[alt="SummerGlasses"]') ||
      !!document.querySelector(".global-error") ||
      /Application error: a (client|server)-side exception has occurred/.test(text));
  const bridge = window.__parityBridge;
  return {
    finalUrl: location.href,
    title: document.title,
    textLength: visible.length,
    textSample: visible.slice(0, 240),
    h1: texts("h1", 5),
    h2Count: q("h2").length,
    headings: texts("h1, h2, h3", 8),
    landmarks: {
      main: q("main, [role=main]").length,
      nav: q("nav, [role=navigation]").length,
      header: q("header, [role=banner]").length,
      footer: q("footer, [role=contentinfo]").length,
    },
    images: q("img").length,
    brokenImages: Array.from(q("img")).filter((i) => i.complete && i.naturalWidth === 0 && i.currentSrc).map((i) => i.currentSrc).slice(0, 10),
    errorBoundary,
    notFound,
    // The desktop title bar strip (CSS module class names are hashed; the
    // inline --core-titlebar-height variable is stable).
    titleBar: !!document.querySelector('[style*="--core-titlebar-height"]'),
    profileRestoreError: text.includes("Your saved profiles could not be opened"),
    profileSaveError: text.includes("Could not save your profiles"),
    // Check at collection time. The sealed wallet object cannot be proxied
    // and may be installed after the initial probe.
    walletBridgeMissing: typeof window.desktopWallet?.status !== "function" ||
      typeof window.desktopWallet?.request !== "function",
    isElectron: typeof window.api === "object",
    viewport: { width: innerWidth, height: innerHeight },
    bridgeState: bridge ? bridge.state : null,
    bridgeEvents: bridge ? bridge.drain() : [],
  };
}

export const COLLECT_SOURCE = `(${collect.toString()})()`;

// Signed-in runs: whether the page holds a usable v2 desktop session. Reports
// booleans and counts only; never returns a token or an address.
function session() {
  let accounts = [];
  try {
    accounts = JSON.parse(localStorage.getItem("6529-wallet-accounts") || "[]");
  } catch {
    accounts = [];
  }
  if (!Array.isArray(accounts)) accounts = [];
  const active = (localStorage.getItem("6529-wallet-address") || "").toLowerCase();
  const account = accounts.find((a) => String(a?.address || "").toLowerCase() === active);
  let exp = null;
  try {
    const part = String(account?.jwt || "").split(".")[1].replace(/-/g, "+").replace(/_/g, "/");
    exp = JSON.parse(atob(part)).exp;
  } catch {
    exp = null;
  }
  const jwtUsable = typeof exp === "number" && exp * 1000 > Date.now();
  return {
    signedIn: !!account && account.authSessionVersion === "v2" && jwtUsable,
    accounts: accounts.length,
    sessionV2: account?.authSessionVersion === "v2",
    jwtUsable,
    refreshTokenInPage: accounts.some((a) => a && a.refreshToken),
  };
}

export const SESSION_SOURCE = `(${session.toString()})()`;
