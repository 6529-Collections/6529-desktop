// node --test tests/parity/
import assert from "node:assert/strict";
import { test } from "node:test";
import { bridgeErrorsFrom, classifyRoute, classifySignedInRoute, isAppAssetUrl, normaliseError, preloadSurface, routeSlug } from "./classify.mjs";

const ok = (over = {}) => ({
  path: "/x",
  web: true,
  expectStatus: 200,
  documentStatus: 200,
  title: "Waves | Brain",
  textLength: 2000,
  h1: ["Waves"],
  landmarks: { main: 1, nav: 1 },
  errorBoundary: false,
  failedRequests: [],
  pageErrors: [],
  consoleErrors: [],
  bridgeErrors: [],
  titleBar: true,
  ...over,
});

test("identical routes pass; the title bar alone is not a difference", () => {
  const r = classifyRoute(ok(), ok({ titleBar: false }));
  assert.equal(r.status, "PASS");
});

test("error boundary, blank page and failed app assets are BROKEN", () => {
  assert.equal(classifyRoute(ok({ errorBoundary: true }), ok()).status, "BROKEN");
  assert.equal(classifyRoute(ok({ textLength: 3 }), ok()).status, "BROKEN");
  const asset = { host: "(app)", url: "http://localhost:1/_next/static/a.js", reason: "HTTP 404", appAsset: true };
  assert.equal(classifyRoute(ok({ failedRequests: [asset] }), ok()).status, "BROKEN");
});

test("failing local route handler calls are BROKEN", () => {
  const f = { host: "(app)", url: "http://localhost:1/api/alchemy/contract?…", reason: "HTTP 400", type: "Fetch", appAsset: false };
  assert.equal(classifyRoute(ok({ failedRequests: [f] }), ok()).status, "BROKEN");
  const remote = { host: "api.6529.io", url: "https://api.6529.io/api/x", reason: "HTTP 404", type: "Fetch", appAsset: false };
  assert.equal(classifyRoute(ok({ failedRequests: [remote] }), ok()).status, "PASS");
});

test("a bridge exception is BROKEN, an expected stub rejection is not", () => {
  assert.equal(classifyRoute(ok({ bridgeErrors: [{ kind: "missing", member: "api.foo" }] }), ok()).status, "BROKEN");
  assert.equal(classifyRoute(ok({ bridgeErrors: [{ kind: "rejected", member: "api.invoke" }] }), ok()).status, "PASS");
});

test("page errors the website also has are not desktop problems", () => {
  const e = [{ text: "TypeError: x is undefined\n    at http://localhost:5555/_next/static/chunks/a.js:1:2" }];
  const w = [{ text: "TypeError: x is undefined\n    at https://6529.io/_next/static/chunks/b.js:9:9" }];
  assert.equal(classifyRoute(ok({ pageErrors: e }), ok({ pageErrors: w })).status, "PASS");
  assert.equal(classifyRoute(ok({ pageErrors: e }), ok()).status, "BROKEN");
});

test("content differences against the website are DRIFT", () => {
  assert.equal(classifyRoute(ok({ title: "Old | Brain" }), ok()).status, "DRIFT");
  assert.equal(classifyRoute(ok({ textLength: 500 }), ok()).status, "DRIFT");
  assert.equal(classifyRoute(ok({ textLength: 1500 }), ok()).status, "PASS");
  assert.equal(classifyRoute(ok({ h1: ["Other"] }), ok()).status, "DRIFT");
});

test("the same non-200 status on both sides is DRIFT, a desktop-only one is BROKEN", () => {
  assert.equal(classifyRoute(ok({ documentStatus: 404 }), ok({ documentStatus: 404 })).status, "DRIFT");
  assert.equal(classifyRoute(ok({ documentStatus: 500 }), ok()).status, "BROKEN");
  assert.equal(classifyRoute(ok({ documentStatus: 404, expectStatus: 404 }), ok({ documentStatus: 404 })).status, "PASS");
  const nf = { documentStatus: 200, expectStatus: 404, notFound: true, title: "404 | PAGE NOT FOUND" };
  assert.equal(classifyRoute(ok(nf), ok({ documentStatus: 404, title: "404 | PAGE NOT FOUND" })).status, "DRIFT");
});

test("desktop-only routes are EXPECTED when they render", () => {
  assert.equal(classifyRoute(ok({ web: false }), null).status, "EXPECTED");
});

test("CSP violations only on the desktop origin are BROKEN", () => {
  const csp = [{ text: "Refused to connect to 'https://x.example/' because it violates the following Content Security Policy directive" }];
  assert.equal(classifyRoute(ok({ consoleErrors: csp }), ok()).status, "BROKEN");
  assert.equal(classifyRoute(ok({ consoleErrors: csp }), ok({ consoleErrors: csp })).status, "PASS");
});

test("bridge errors come from the probe and from errors that name a bridge member", () => {
  const errs = bridgeErrorsFrom({
    bridgeEvents: [{ kind: "missing", member: "api.getFoo" }],
    pageErrors: [{ text: "TypeError: window.api.getFoo is not a function" }, { text: "TypeError: other" }],
    consoleErrors: [{ text: "nativeAuth.sessionLogin is not a function" }],
  });
  assert.deepEqual(errs.map((e) => e.source), ["probe", "page", "console"]);
});

test("app assets exclude route handlers", () => {
  assert.ok(isAppAssetUrl(new URL("http://localhost:1/_next/static/chunks/a.js")));
  assert.ok(isAppAssetUrl(new URL("http://localhost:1/favicon.ico")));
  assert.ok(!isAppAssetUrl(new URL("http://localhost:1/api/version")));
  assert.ok(!isAppAssetUrl(new URL("http://localhost:1/waves")));
});

test("helpers", () => {
  assert.equal(routeSlug("/"), "home");
  assert.equal(routeSlug("/waves/abc/decisions"), "waves_abc_decisions");
  assert.equal(normaliseError("at http://localhost:7721/_next/static/x.js:1:2"), normaliseError("at https://6529.io/_next/static/y.js:3:4"));
  const src = `const api = {\n  goBack: () => x,\n  getInfo() { return 1; },\n  async load(a) {},\n  nested: {\n    deep: 1,\n  },\n};\ncontextBridge.exposeInMainWorld("api", api);\n`;
  assert.deepEqual(preloadSurface(src), { api: ["goBack", "getInfo", "load", "nested"] });
});

test("signed-in runs: a clean route passes, desktop-only routes are EXPECTED", () => {
  const session = { signedIn: true, refreshTokenInPage: false };
  assert.equal(classifySignedInRoute(ok({ session })).status, "PASS");
  assert.equal(classifySignedInRoute(ok({ session, web: false })).status, "EXPECTED");
});

test("signed-in runs: losing the session or a refresh token in the page is BROKEN", () => {
  assert.equal(classifySignedInRoute(ok({ session: { signedIn: false } })).status, "BROKEN");
  assert.equal(classifySignedInRoute(ok({ session: { signedIn: true, refreshTokenInPage: true } })).status, "BROKEN");
  assert.equal(classifySignedInRoute(ok({ session: { signedIn: true }, errorBoundary: true })).status, "BROKEN");
});

test("signed-in runs: blocked writes and backend failures are notes, not failures", () => {
  const blocked = { host: "api.6529.io", url: "https://api.6529.io/api/notifications/read", reason: "blocked:inspector", appAsset: false };
  const cors = { host: "api.6529.io", url: "https://api.6529.io/api/x", reason: "net::ERR_FAILED", appAsset: false };
  const r = classifySignedInRoute(
    ok({ session: { signedIn: true }, blockedWrites: ["POST api.6529.io/api/notifications/read"], failedRequests: [blocked, cors] }),
  );
  assert.equal(r.status, "PASS");
  assert.deepEqual(r.reasons.map((x) => x.level), ["NOTE", "NOTE"]);
  assert.match(r.reasons[1].text, /api\.6529\.io\/api\/x net::ERR_FAILED/);
  assert.doesNotMatch(r.reasons[1].text, /notifications/);
});

test("the same page error with and without the Uncaught prefix or a stack is one error", () => {
  const web = { text: "Uncaught Error: Minified React error #418; visit https://react.dev/errors/418?args[]=HTML&args[]= for the full message" };
  const desk = {
    text: "Error: Minified React error #418; visit https://react.dev/errors/418?args[]=HTML&args[]= for the full message\n    at r1 (http://localhost:5519/_next/static/chunks/0gv.js:46:52364)",
  };
  assert.equal(normaliseError(web.text), normaliseError(desk.text));
  assert.equal(classifyRoute(ok({ pageErrors: [desk] }), ok({ pageErrors: [web] })).status, "PASS");
  // A different error still counts.
  assert.equal(classifyRoute(ok({ pageErrors: [{ text: "TypeError: x is undefined" }] }), ok({ pageErrors: [web] })).status, "BROKEN");
});

test("website layout: fork-only routes must be absent (404)", async () => {
  const { routesFor, ROUTES } = await import("./routes.mjs");
  assert.equal(routesFor("fork"), ROUTES);
  const website = routesFor("website");
  const forkOnly = website.filter((r) => r.absent);
  assert.deepEqual(
    forkOnly.map((r) => r.path),
    ROUTES.filter((r) => r.forkOnly).map((r) => r.path),
  );
  assert.ok(forkOnly.length >= 5 && forkOnly.every((r) => r.expectStatus === 404 && r.web === false));
  // The browser connector is in the website too: it must render, not 404.
  const connector = website.find((r) => r.path === "/browser-connector");
  assert.ok(connector && !connector.absent && connector.expectStatus !== 404);
  assert.throws(() => routesFor("electron"), /unknown layout/);
  const absent = { web: false, absent: true, expectStatus: 404, title: "404 | PAGE NOT FOUND", h1: ["404"] };
  const r = classifyRoute(ok({ ...absent, documentStatus: 404 }), null);
  assert.equal(r.status, "EXPECTED");
  assert.match(r.reasons.map((x) => x.text).join(), /absent from the website build/);
  // Still served: the website build should not have it.
  assert.equal(classifyRoute(ok({ ...absent, documentStatus: 200 }), null).status, "BROKEN");
});

test("a timeout, failed save or wallet error breaks parity", () => {
  for (const problem of [{timedOut:true}, {profileSaveError:true},
    {isElectron:true, walletBridgeMissing:true},
    {bridgeErrors:bridgeErrorsFrom({consoleErrors:[{text:"window.desktopWallet.status is not a function"}]})},
    {bridgeErrors:[{kind:"rejected",member:"nativeAuth.saveProfiles"}]},
    {bridgeErrors:[{kind:"rejected",member:"desktopWallet.status"}]}]) {
    assert.equal(classifyRoute(ok(problem),ok()).status,"BROKEN");
  }
});
