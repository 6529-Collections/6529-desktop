// Pure helpers: bridge error extraction and the three-way classification of a
// desktop route against the website baseline. Unit-tested in classify.test.mjs.

const BRIDGE_RE =
  /\bwindow\.(api|nativeAuth|desktopWallet|store|notifications|updater|seedConnector|walletPasswords|localDb)\b|\b(api|nativeAuth|desktopWallet|seedConnector|walletPasswords|localDb|updater)\.[A-Za-z]+ is not a function|__TAURI_INTERNALS__|\bnot allowed\b.*\bcommand\b|Command \S+ not found/;

/** Bridge problems seen on a route: probe events plus page/console errors that name a bridge member. */
export function bridgeErrorsFrom(rec) {
  const out = [];
  for (const e of rec.bridgeEvents ?? []) out.push({ ...e, source: "probe" });
  for (const e of rec.pageErrors ?? []) if (BRIDGE_RE.test(e.text)) out.push({ kind: "page-error", message: e.text.slice(0, 300), source: "page" });
  for (const e of rec.consoleErrors ?? []) if (BRIDGE_RE.test(e.text)) out.push({ kind: "console", message: e.text.slice(0, 300), source: "console" });
  return out;
}

/** True for files the app itself serves: Next build output and public/ files. Route handlers are not assets. */
export function isAppAssetUrl(u) {
  const p = u.pathname;
  if (p.startsWith("/api/")) return false;
  if (p.startsWith("/_next/")) return true;
  return /\.(js|mjs|css|woff2?|ttf|otf|png|jpe?g|gif|webp|avif|svg|ico|mp4|webm|json|txt|wasm)$/i.test(p);
}

export function routeSlug(path) {
  if (path === "/") return "home";
  return path
    .replace(/^\//, "")
    .replace(/[^a-zA-Z0-9-]+/g, "_")
    .slice(0, 80);
}

// Errors that also happen on the website are not desktop problems; these
// patterns are noise in both (analytics, ad blockers, aborted beacons).
const NOISE_RE = /google-analytics|googletagmanager|doubleclick|sentry\.io|ERR_BLOCKED_BY_CLIENT/i;

export function normaliseError(text) {
  // The first line only: a stack differs between builds, and the website run
  // reports uncaught errors with an "Uncaught " prefix the desktop run lacks.
  return String(text)
    .split("\n", 1)[0]
    .replace(/^Uncaught (?=\w*Error\b)/, "")
    .replace(/https?:\/\/localhost:\d+/g, "<origin>")
    .replace(/https?:\/\/(www\.)?6529\.io/g, "<origin>")
    .replace(/\/_next\/static\/[^\s)]+/g, "<chunk>")
    .replace(/:\d+:\d+/g, "")
    .replace(/\b[0-9a-f]{8}-[0-9a-f-]{27}\b/g, "<uuid>")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, 160);
}

const TEXT_TOLERANCE = 0.5; // visible text may differ by 50% before it counts as drift
const BLANK_TEXT = 40; // fewer visible characters than this = blank page

/**
 * Classifies one route. `d` is the desktop record, `w` the website record (or
 * null when the route is desktop-only or the website run skipped it).
 * Returns { status: PASS|EXPECTED|DRIFT|BROKEN, reasons: [{level, text}] }.
 */
export function classifyRoute(d, w) {
  const reasons = [];
  const add = (level, text) => reasons.push({ level, text });

  // ---- BROKEN: desktop-side failures, judged on the desktop record alone ----
  if (d.timedOut) add("BROKEN", "page load timed out");
  if (d.profileSaveError) add("BROKEN", "profile save failed");
  if (d.runnerError) add("BROKEN", `runner: ${d.runnerError}`);
  if (d.navigationError) add("BROKEN", `navigation: ${d.navigationError}`);
  const expect = d.expectStatus ?? 200;
  if (expect === 200 && d.isElectron && d.walletBridgeMissing) add("BROKEN", "wallet bridge missing");
  if (d.documentStatus !== null && d.documentStatus !== expect && !(expect === 200 && d.documentStatus < 400)) {
    const webSame = w && w.documentStatus === d.documentStatus;
    // The older renderer shows its not-found page with a 200 where the website
    // now answers 404: same page, older server behaviour.
    const olderNotFound = d.notFound && expect === 404 && d.documentStatus === 200;
    add(webSame || olderNotFound ? "DRIFT" : "BROKEN", `document status ${d.documentStatus} (expected ${expect}${w ? `, website ${w.documentStatus}` : ""})`);
  }
  if (d.errorBoundary) add("BROKEN", "error boundary shown");
  if (!d.runnerError && (d.textLength ?? 0) < BLANK_TEXT) add("BROKEN", `blank page (${d.textLength ?? 0} visible characters)`);
  const assetFailures = (d.failedRequests ?? []).filter((f) => f.appAsset);
  if (assetFailures.length) add("BROKEN", `${assetFailures.length} app asset request(s) failed: ${assetFailures.slice(0, 3).map((f) => `${f.url} ${f.reason}`).join("; ")}`);
  // The page's own calls to the local Next route handlers (/api/*) failing.
  const handlerFailures = (d.failedRequests ?? []).filter((f) => f.host === "(app)" && !f.appAsset && /\/api\//.test(f.url) && /^HTTP [45]/.test(f.reason));
  if (handlerFailures.length) add("BROKEN", `${handlerFailures.length} local route handler call(s) failed: ${uniq(handlerFailures.map((f) => `${f.url.replace(/^https?:\/\/[^/]+/, "")} ${f.reason}`)).slice(0, 3).join("; ")}`);
  const bridgeHard = (d.bridgeErrors ?? []).filter((b) => b.kind !== "rejected" || /^(desktopWallet\.|nativeAuth\.(saveProfiles|restoreProfiles)$)/.test(b.member));
  if (bridgeHard.length) add("BROKEN", `bridge: ${uniq(bridgeHard.map((b) => b.member ?? b.message)).slice(0, 4).join("; ")}`);
  if (d.profileRestoreError) add("BROKEN", "profile restore failed banner shown");

  // Page errors that the website does not have are desktop problems.
  const webErrors = new Set((w?.pageErrors ?? []).map((e) => normaliseError(e.text)));
  const ownPageErrors = uniq((d.pageErrors ?? []).map((e) => normaliseError(e.text))).filter((t) => !webErrors.has(t) && !NOISE_RE.test(t));
  if (ownPageErrors.length) add(w ? "BROKEN" : "BROKEN", `page errors not on the website: ${ownPageErrors.slice(0, 3).join(" | ")}`);

  // CSP violations on the desktop origin are shell/header problems.
  const csp = uniq((d.consoleErrors ?? []).filter((e) => /Content Security Policy|Refused to (connect|load|frame|execute)/i.test(e.text)).map((e) => normaliseError(e.text)));
  const webCsp = new Set((w?.consoleErrors ?? []).filter((e) => /Content Security Policy/i.test(e.text)).map((e) => normaliseError(e.text)));
  const ownCsp = csp.filter((t) => !webCsp.has(t));
  if (ownCsp.length) add("BROKEN", `CSP violations not on the website: ${ownCsp.slice(0, 2).join(" | ")}`);

  // ---- EXPECTED / DRIFT: differences against the website ----
  if (d.absent) {
    // A fork-only page with the website bundle: answering 404 is the pass.
    if (d.documentStatus === 404) add("EXPECTED", "fork-only route, absent from the website build");
  } else if (!w) {
    add("EXPECTED", d.web === false ? "desktop-only route" : "no website record");
  } else {
    if (w.errorBoundary) add("DRIFT", "website shows an error boundary here");
    if (stripSuffix(d.title) !== stripSuffix(w.title)) add("DRIFT", `title "${d.title}" vs website "${w.title}"`);
    const dl = d.textLength ?? 0;
    const wl = w.textLength ?? 0;
    if (wl > 0 && Math.abs(dl - wl) / Math.max(dl, wl) > TEXT_TOLERANCE) add("DRIFT", `visible text ${dl} vs website ${wl}`);
    if ((d.h1?.[0] ?? "") !== (w.h1?.[0] ?? "")) add("DRIFT", `h1 "${d.h1?.[0] ?? ""}" vs website "${w.h1?.[0] ?? ""}"`);
    for (const k of ["main", "nav"]) {
      if (!!d.landmarks?.[k] !== !!w.landmarks?.[k]) add("DRIFT", `<${k}> ${d.landmarks?.[k] ? "present" : "missing"} on desktop, ${w.landmarks?.[k] ? "present" : "missing"} on website`);
    }
  }
  if (d.titleBar) add("EXPECTED", "desktop title bar");

  const order = ["BROKEN", "DRIFT", "EXPECTED"];
  const top = order.find((lvl) => reasons.some((r) => r.level === lvl));
  let status = top ?? "PASS";
  // A route whose only "difference" is the title bar is a pass.
  if (status === "EXPECTED" && reasons.every((r) => r.text === "desktop title bar")) status = "PASS";
  return { status, reasons };
}

/**
 * Classifies one route of a signed-in desktop run (`run.mjs --signed-in`). There is
 * no signed-in website baseline, so only desktop-side failures count: the BROKEN
 * checks of classifyRoute, plus the session being lost on the route. Writes the
 * read-only guard blocked and backend request failures are listed as NOTE.
 * Returns { status: PASS|EXPECTED|BROKEN, reasons }.
 */
export function classifySignedInRoute(d) {
  const reasons = classifyRoute(d, null).reasons.filter((r) => r.level === "BROKEN");
  const add = (level, text) => reasons.push({ level, text });
  if (d.session && !d.session.signedIn) add("BROKEN", "signed out on this route");
  if (d.session?.refreshTokenInPage) add("BROKEN", "refresh token stored in page storage");
  if (d.blockedWrites?.length) add("NOTE", `read-only guard blocked: ${uniq(d.blockedWrites).slice(0, 3).join("; ")}`);
  const backend = (d.failedRequests ?? []).filter((f) => f.host !== "(app)" && !NOISE_RE.test(`${f.host} ${f.reason}`) && f.reason !== "blocked:inspector");
  if (backend.length) add("NOTE", `backend requests failed: ${uniq(backend.map((f) => `${f.url.replace(/^https?:\/\//, "")} ${f.reason}`)).slice(0, 3).join("; ")}`);
  let status = "PASS";
  if (reasons.some((r) => r.level === "BROKEN")) status = "BROKEN";
  else if (d.web === false) status = "EXPECTED";
  return { status, reasons };
}

function stripSuffix(title) {
  return String(title ?? "")
    .replace(/\s*[|·-]\s*(6529(\.io)?|Brain|6529 Desktop)\s*$/i, "")
    .trim()
    .toLowerCase();
}

function uniq(list) {
  return [...new Set(list)];
}

/** Members of each object Electron's preload exposes with contextBridge.exposeInMainWorld. */
export function preloadSurface(source) {
  const objects = {};
  const exposed = [...source.matchAll(/exposeInMainWorld\("(\w+)",\s*(\w+)\)/g)];
  for (const [, name, variable] of exposed) {
    const start = source.search(new RegExp(`(?:export )?const ${variable}\\b[^=]*= \\{`));
    if (start === -1) continue;
    const rest = source.slice(start);
    const end = rest.search(/\n\};/);
    const block = rest.slice(0, end === -1 ? undefined : end);
    objects[name] = [...block.matchAll(/^ {2}(?:async )?([A-Za-z_]\w*)\s*(?:[:(,]|$)/gm)].map((m) => m[1]);
  }
  return objects;
}
