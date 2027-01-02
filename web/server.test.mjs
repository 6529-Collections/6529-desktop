// Tests for web/server.js (the Node entry the host starts).
//
//   node --test web/server.test.mjs
//
// Unit tests always run. The integration tests run server.js against built
// web bundles on a spare port, in place (nothing is copied), once per bundle:
//
//   DESKTOP_TEST_WEB_DIST=<bundle>[<path delimiter><bundle>...] DESKTOP_TEST_NODE=<node binary> \
//     node --test web/server.test.mjs
//
// A bundle is either layout: the fork's web-dist/ (build-web.sh) or the
// website's web-dist-main/ (build-web-main.sh). The delimiter is `;` on
// Windows and `:` elsewhere. DESKTOP_TEST_NODE defaults to the node running
// the tests. Without DESKTOP_TEST_WEB_DIST the integration tests are skipped.

import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import { createRequire } from "node:module";
import path from "node:path";
import { test } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const serverJs = path.join(here, "server.js");
const require = createRequire(import.meta.url);
const server = require(serverJs);

const SITE = new Set(["https://6529.io", "https://www.6529.io"]);

test("redirects to the website's origin become local paths", () => {
  const { localizeLocation } = server;
  assert.equal(
    localizeLocation("https://6529.io/waves/05b14183-e153-4e47-bc66-42a0f49102d4", SITE),
    "/waves/05b14183-e153-4e47-bc66-42a0f49102d4",
  );
  assert.equal(localizeLocation("https://www.6529.io/a?b=1#c", SITE), "/a?b=1#c");
  assert.equal(localizeLocation("https://6529.io", SITE), "/");
  // Anything else is left alone.
  assert.equal(localizeLocation("https://api.6529.io/x", SITE), null);
  assert.equal(localizeLocation("http://6529.io/x", SITE), null);
  assert.equal(localizeLocation("https://6529.io.evil.example/x", SITE), null);
  assert.equal(localizeLocation("https://evil.example/https://6529.io/", SITE), null);
  assert.equal(localizeLocation("/already/local", SITE), null);
  assert.equal(localizeLocation("", SITE), null);
  assert.equal(localizeLocation(undefined, SITE), null);
});

test("localized redirects require a single leading slash after parsing", () => {
  const { localizeLocation } = server;
  assert.equal(localizeLocation("https://6529.io//waves", SITE), null);
  assert.equal(localizeLocation("https://www.6529.io/\\waves", SITE), null);
  assert.equal(localizeLocation("https://6529.io/waves/..//today", SITE), null);
  assert.equal(
    localizeLocation("https://6529.io/waves//today?tab=1#top", SITE),
    "/waves//today?tab=1#top",
  );
});

test("site origins come from BASE_ENDPOINT with a www twin", () => {
  const { siteOrigins } = server;
  // No config in this folder: the default.
  assert.deepEqual([...siteOrigins(here)].sort(), ["https://6529.io", "https://www.6529.io"]);
});

test("writeHead rewrites the Location of redirects only", () => {
  const { localizeRedirects } = server;
  const fake = (status, location, headersArg) => {
    const headers = new Map();
    if (location !== undefined) headers.set("location", location);
    let sent = null;
    const res = {
      getHeader: (k) => headers.get(k.toLowerCase()),
      setHeader: (k, v) => headers.set(k.toLowerCase(), v),
      writeHead(code, ...rest) {
        sent = { code, rest, location: headers.get("location") };
        return this;
      },
    };
    localizeRedirects(res, SITE);
    if (headersArg) res.writeHead(status, headersArg);
    else res.writeHead(status);
    return sent;
  };
  assert.equal(fake(301, "https://6529.io/waves/x").location, "/waves/x");
  assert.equal(fake(308, "https://www.6529.io/y").location, "/y");
  assert.equal(fake(200, "https://6529.io/waves/x").location, "https://6529.io/waves/x");
  assert.equal(fake(302, "https://github.com/").location, "https://github.com/");
  const viaArg = fake(307, undefined, { Location: "https://6529.io/z", "X-A": "1" });
  assert.deepEqual(viaArg.rest[0], { Location: "/z", "X-A": "1" });
  const unchanged = "https://6529.io//waves";
  assert.equal(fake(302, unchanged).location, unchanged);
  assert.equal(fake(307, undefined, { Location: unchanged }).rest[0].Location, unchanged);
});

test("favicon: served from the first icon file present, before Next", () => {
  const { loadFavicon, serveFavicon } = server;
  const dir = mkdtempSync(path.join(tmpdir(), "favicon-test-"));
  try {
    assert.equal(loadFavicon(dir), null);
    writeFileSync(path.join(dir, "favicon.svg"), "<svg/>");
    assert.equal(loadFavicon(dir).type, "image/svg+xml");
    writeFileSync(path.join(dir, "favicon.png"), Buffer.from([0x89, 0x50, 0x4e, 0x47]));
    assert.equal(loadFavicon(dir).type, "image/png");
    writeFileSync(path.join(dir, "favicon.ico"), Buffer.from([0, 0, 1, 0]));
    const icon = loadFavicon(dir);
    assert.deepEqual([icon.file, icon.type], ["favicon.ico", "image/x-icon"]);

    const answer = (method, url, fav = icon) => {
      const res = {
        writeHead(code, headers) {
          this.code = code;
          this.headers = headers;
        },
        end(body) {
          this.body = body;
        },
      };
      return serveFavicon({ method, url }, res, fav) ? res : null;
    };
    const get = answer("GET", "/favicon.ico?v=1");
    assert.equal(get.code, 200);
    assert.equal(get.headers["Content-Type"], "image/x-icon");
    assert.equal(get.headers["Content-Length"], "4");
    assert.match(get.headers["Cache-Control"], /max-age=\d+/);
    assert.deepEqual([...get.body], [0, 0, 1, 0]);
    const head = answer("HEAD", "/favicon.ico");
    assert.equal(head.code, 200);
    assert.equal(head.body, undefined);
    assert.equal(answer("GET", "/favicon.ico", null).code, 404);
    // Everything else goes on to Next.
    assert.equal(answer("POST", "/favicon.ico"), null);
    assert.equal(answer("GET", "/favicon.icon"), null);
    assert.equal(answer("GET", "/x/favicon.ico"), null);
    assert.equal(answer("GET", "/favicon.svg"), null);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("CSP: Tauri IPC origins are appended to connect-src once", () => {
  const { withTauriIpc } = server;
  const website =
    "default-src 'none'; script-src 'self'; connect-src 'self' blob: https: wss:; img-src 'self';";
  const fixed = withTauriIpc(website);
  assert.equal(
    fixed,
    "default-src 'none'; script-src 'self'; connect-src 'self' blob: https: wss: http://ipc.localhost ipc://localhost; img-src 'self';",
  );
  assert.equal(withTauriIpc(fixed), fixed, "idempotent");
  // The fork's wildcard policy gains them too (`*` does not cover ipc:).
  assert.equal(
    withTauriIpc("connect-src * 'self'; img-src *"),
    "connect-src * 'self' http://ipc.localhost ipc://localhost; img-src *",
  );
  // Only the missing one is added.
  assert.equal(
    withTauriIpc("connect-src 'self' http://ipc.localhost"),
    "connect-src 'self' http://ipc.localhost ipc://localhost",
  );
  // Last directive, upper case.
  assert.equal(
    withTauriIpc("img-src x; CONNECT-SRC 'self'"),
    "img-src x; CONNECT-SRC 'self' http://ipc.localhost ipc://localhost",
  );
  // No connect-src: unchanged (default-src governs and is never widened).
  assert.equal(withTauriIpc("default-src 'self'"), "default-src 'self'");
  assert.equal(withTauriIpc(undefined), undefined);
});

test("CSP: writeHead applies the IPC origins however the header was set", () => {
  const { addTauriIpcToCsp } = server;
  const fake = () => {
    const headers = new Map();
    const res = {
      getHeader: (k) => headers.get(k.toLowerCase()),
      setHeader: (k, v) => headers.set(k.toLowerCase(), v),
      writeHead(code, ...rest) {
        this.sent = { code, rest, csp: headers.get("content-security-policy") };
        return this;
      },
    };
    addTauriIpcToCsp(res);
    return res;
  };
  const viaSet = fake();
  viaSet.setHeader("Content-Security-Policy", "connect-src 'self'");
  viaSet.writeHead(200);
  assert.equal(viaSet.sent.csp, "connect-src 'self' http://ipc.localhost ipc://localhost");
  const viaObject = fake();
  viaObject.writeHead(200, { "Content-Security-Policy": "connect-src 'self'", "X-A": "1" });
  assert.deepEqual(viaObject.sent.rest[0], {
    "Content-Security-Policy": "connect-src 'self' http://ipc.localhost ipc://localhost",
    "X-A": "1",
  });
  const viaRaw = fake();
  viaRaw.writeHead(200, ["content-security-policy", "connect-src 'self'", "x-a", "1"]);
  assert.deepEqual(viaRaw.sent.rest[0], [
    "content-security-policy",
    "connect-src 'self' http://ipc.localhost ipc://localhost",
    "x-a",
    "1",
  ]);
  const none = fake();
  none.writeHead(200);
  assert.equal(none.sent.csp, undefined);
});

function frontRequest(url, hosts) {
  return {
    method: "GET",
    url,
    headers: {},
    headersDistinct: { host: hosts },
    socket: { localPort: 43127 },
  };
}

test("front requires one loopback Host on the listening port before serving any route", () => {
  const front = server.frontListener(() => assert.fail("unexpected call to Next"), {
    origins: SITE,
    favicon: null,
    keepCsp: true,
  });
  for (const hosts of [
    undefined,
    ["localhost"],
    ["localhost:6529"],
    ["example.org:43127"],
    ["localhost:43127", "localhost:43127"],
  ]) {
    for (const url of ["/", "/favicon.ico"]) {
      const res = {
        writeHead(code) { this.code = code; },
        end() { this.ended = true; },
      };
      front(frontRequest(url, hosts), res);
      assert.equal(res.code, 400);
      assert.equal(res.ended, true);
    }
  }
});

test("front accepts implicit HTTP port 80 only on that port", () => {
  const front = server.frontListener((_req, res) => { res.code = 200; }, {
    origins: new Set(), favicon: null, keepCsp: true,
  });
  function serve(hosts, port) {
    const req = frontRequest("/", hosts);
    req.socket.localPort = port;
    const res = { writeHead(code) { this.code = code; }, end() {} };
    front(req, res);
    return res.code;
  }
  for (const name of ["localhost", "127.0.0.1", "[::1]"]) {
    assert.equal(serve([name], 80), 200);
    assert.equal(serve([name + ":80"], 80), 200);
    assert.equal(serve([name + ":8080"], 80), 400);
    assert.equal(serve([name], 8080), 400);
    assert.equal(serve([name, name], 80), 400);
  }
  assert.equal(serve(["example.org"], 80), 400);
});

test("front: only exported API pages redirect to the rendered path", () => {
  const docsAliases = {
    "/tools/api/index.html": "/tools/api",
    "/tools/api/topics/keys.html": "/tools/api/topics/keys",
  };
  const front = server.frontListener((req, res) => { res.next = true; }, {
    origins: new Set(), favicon: null, keepCsp: true, docsAliases,
  });
  function serve(url, method = "GET") {
    const res = {
      writeHead(code, headers) { this.code = code; this.location = headers.Location; },
      end() { this.ended = true; },
    };
    front({ ...frontRequest(url, ["localhost:43127"]), method }, res);
    return res;
  }
  const index = serve("/tools/api/index.html?lang=fr");
  assert.equal(index.code, 307);
  assert.equal(index.location, "/tools/api?lang=fr");
  assert.ok(index.ended && !index.next);
  assert.equal(serve("/tools/api/topics/keys.html", "HEAD").location, "/tools/api/topics/keys");
  assert.ok(serve("/tools/api/topics/keys.html", "POST").next);
  for (const route of ["/tools/api", "/tools/api/other.html", "/tools/api/404.html", "/other.html"]) {
    assert.ok(serve(route).next);
  }
});

test("front: favicon first, then redirects and CSP on Next's response", () => {
  const { frontListener } = server;
  const calls = [];
  const next = (req, res) => {
    calls.push(req.url);
    res.setHeader("Content-Security-Policy", "connect-src 'self'");
    res.setHeader("location", "https://6529.io/waves/x");
    res.writeHead(301);
  };
  const make = () => {
    const headers = new Map();
    return {
      getHeader: (k) => headers.get(k.toLowerCase()),
      setHeader: (k, v) => headers.set(k.toLowerCase(), v),
      writeHead(code, h) {
        this.code = code;
        this.h = h;
        this.headers = headers;
        return this;
      },
      end() {},
    };
  };
  const icon = { body: Buffer.from([1]), type: "image/png", file: "favicon.png" };
  const front = frontListener(next, { origins: SITE, favicon: icon, keepCsp: false });
  const fav = make();
  front(frontRequest("/favicon.ico", ["Localhost:43127"]), fav);
  assert.equal(fav.code, 200);
  assert.deepEqual(calls, [], "the favicon never reaches Next");
  const res = make();
  front(frontRequest("/about/release-notes", ["127.0.0.1:43127"]), res);
  assert.equal(res.headers.get("location"), "/waves/x");
  assert.match(res.headers.get("content-security-policy"), /ipc:\/\/localhost/);
  const kept = make();
  frontListener(next, { origins: SITE, favicon: icon, keepCsp: true })(
    frontRequest("/x", ["[::1]:43127"]),
    kept,
  );
  assert.equal(kept.headers.get("content-security-policy"), "connect-src 'self'");
  assert.equal(kept.headers.get("location"), "/waves/x", "redirects still local with DESKTOP_KEEP_CSP");
});

const desktopCsp = require("./desktop-csp.cjs");
const siteWithoutFrames = "default-src 'none'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval' https://static.example; " +
  "connect-src 'self' https: wss: http://ipc.localhost ipc://localhost; img-src https:;";
const sitePolicy = siteWithoutFrames + " frame-src 'self';";
const samplePolicy = {
  site: sitePolicy,
  startup: [],
  routes: {},
  connect: ["'self'", ...server.TAURI_IPC_SOURCES],
};

// The website renders this inline script before hydration. Treat it only as text.
const memberScript = `(() => {
  try {
    if (globalThis.location.pathname !== "/") return;
    const read = key => globalThis.localStorage.getItem(key);
    const accounts = JSON.parse(read("6529-wallet-accounts") ?? "null");
    const hasAccount = Array.isArray(accounts)
      ? accounts.length > 0
      : Boolean(read("6529-wallet-address") && read("6529-wallet-refresh-token"));
    if (hasAccount) {
      document.documentElement.setAttribute("data-member-startup", "true");
    }
  } catch {
    // Unavailable or invalid storage means there is no session to restore.
  }
})();`;

function assembledPolicy(t, uploadOrigins, alterHeader) {
  const root = mkdtempSync(path.join(tmpdir(), "desktop-policy-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  for (const name of ["about", "index", "_not-found"]) writeFileSync(path.join(root, name + ".html"), name);
  const script = (value, id = "") => ({
    tagName: "script", attrs: [{ name: "id", value: id }], childNodes: [{ value }],
  });
  const header = [
    script("window.__6529LegacyBrowser=true;"),
    script("void class{static{window.__6529LegacyBrowser=false}};"),
    script("(function(){try{if(window.__6529LegacyBrowser!==true)return;}catch(e){}})();"),
    script("native()", "native-startup-bootstrap"),
    script("small()", "small-web-startup-bootstrap"),
    script("sidebar()", "sidebar-startup-bootstrap"),
    script(memberScript, "member-startup-bootstrap"),
    script('startup("6529:version-reload")'),
  ];
  alterHeader?.(header, script);
  const runtimeScript = script('(globalThis["TURBOPACK"] || (globalThis["TURBOPACK"] = [])).push(' +
    '{"otherChunks":["static/chunks/runtime.js"],"runtimeModuleIds":[1]});', "_R_");
  const parse = (name) => ({ childNodes: [
    { tagName: "head", childNodes: header },
    { tagName: "body", childNodes: [
      script("(self.__next_f=self.__next_f||[]).push([0])"),
      script('self.__next_f.push([1,"' + name + '"])'),
      runtimeScript,
      script("requestAnimationFrame(function(){$RT=performance.now()});"),
      script("article()"),
    ] },
  ] });
  const runtime = { API_ENDPOINT: "https://api.example/path", WS_ENDPOINT: "wss://socket.example" };
  const profile = desktopCsp.buildProfile(root, parse, runtime, sitePolicy, undefined, uploadOrigins);
  assert.throws(() => desktopCsp.buildProfile(root, parse, { WS_ENDPOINT: "ws://socket.example" }, sitePolicy), /origin/);
  const original = runtimeScript.childNodes[0].value;
  runtimeScript.childNodes[0].value = "article()";
  assert.throws(() => desktopCsp.buildProfile(root, parse, runtime, sitePolicy), /website runtime/);
  runtimeScript.childNodes[0].value = original;
  const changed = (name) => {
    const page = parse(name);
    if (name === "index") page.childNodes[1].childNodes[2] = script(original.replace("runtime.js", "other.js"), "_R_");
    return page;
  };
  assert.throws(() => desktopCsp.buildProfile(root, changed, runtime, sitePolicy), /Inconsistent website runtime/);
  const unknownHelper = (name) => {
    const page = parse(name);
    page.childNodes[1].childNodes.push(script("$RB=[];other()"));
    return page;
  };
  assert.throws(() => desktopCsp.buildProfile(root, unknownHelper, runtime, sitePolicy), /website streaming helpers/);
  const docs = mkdtempSync(path.join(tmpdir(), "desktop-docs-"));
  t.after(() => rmSync(docs, { recursive: true, force: true }));
  mkdirSync(path.join(docs, "topics"));
  for (const name of ["index", "topics/keys", "_not-found", "404"]) {
    writeFileSync(path.join(docs, name + ".html"), "docs/" + name);
  }
  const parseBoth = (name, extra) => name.startsWith("docs/") ? { childNodes: [
    script(original.replace("runtime.js", "docs.js"), "_R_"),
    script('self.__next_f.push([1,"' + name + '"])'),
    script('$RC("B:1","S:1")'),
    ...(extra ? [script(extra)] : []),
  ] } : parse(name);
  const combined = desktopCsp.buildProfile(root, parseBoth, runtime, sitePolicy, docs);
  const docsHome = combined.routes["/tools/api"];
  const keys = combined.routes["/tools/api/topics/keys"];
  assert.equal(docsHome.length, 3);
  assert.notEqual(docsHome.at(-1), combined.routes["/about"].at(-1));
  assert.deepEqual({ ...combined.docsAliases }, {
    "/tools/api/index.html": "/tools/api",
    "/tools/api/topics/keys.html": "/tools/api/topics/keys",
  });
  assert.equal(combined.routes["/tools/api/404.html"], undefined);
  assert.equal(combined.routes["/tools/api/_not-found"], undefined);
  const policy = desktopCsp.forRequest({ url: "/tools/api/?lang=fr", headers: {} }, combined)(sitePolicy, 200);
  assert.ok(docsHome.every((token) => policy.includes(token)));
  assert.ok(!policy.includes(keys[0]));
  assert.throws(() => desktopCsp.buildProfile(root, (name) => parseBoth(name, "other()"),
    runtime, sitePolicy, docs), /documentation inline scripts/);
  header.pop();
  assert.throws(() => desktopCsp.buildProfile(root, parse, runtime, sitePolicy), /startup scripts/);
  return JSON.parse(JSON.stringify(profile));
}

test("standalone Wave pages allow the peer view and relay at their exact paths", (t) => {
  const profile = assembledPolicy(t);
  const makePolicy = () => desktopCsp.forRequest({ url: "/waves/example", headers: {} }, profile);
  const expected = ["https://wave-peer.6529.io/v1/view", "wss://wave-peer.6529.io/v1/relay"];
  for (const original of [sitePolicy, undefined]) {
    const sources = connectSrc(makePolicy()(original, 200));
    assert.deepEqual(sources.filter((item) => item.includes("wave-peer.6529.io")), expected);
    for (const source of ["https:", "wss:", "*", "https://*.6529.io", "wss://*.6529.io"]) {
      assert.ok(!sources.includes(source), source);
    }
  }
  const restricted = "connect-src 'none'";
  const policies = makePolicy()(restricted, 200);
  assert.equal(policies[0], restricted);
  assert.ok(expected.every((source) => connectSrc(policies[1]).includes(source)));
});

test("standalone CSP refuses missing, extra, reordered or changed startup scripts", (t) => {
  const build = (alter) => assembledPolicy(t, undefined, alter);
  assert.throws(() => build((head) => head.splice(6, 1)), /Desktop startup scripts/);
  assert.throws(() => build((head) => head.push(head[6])), /Desktop startup scripts/);
  assert.throws(() => build((head) => head.splice(5, 2, head[6], head[5])), /Desktop startup scripts/);
  assert.throws(() => build((head, script) => {
    head[6] = script(memberScript, "another-bootstrap");
  }), /Desktop startup scripts/);
  assert.throws(() => build((head, script) => {
    head[6] = script(memberScript + " ", "member-startup-bootstrap");
  }), /member startup script/);
  assert.throws(() => build((head, script) => {
    head[7] = script("other()");
  }), /Desktop startup scripts/);
});

test("standalone CSP uses eight startup hashes and each page's own static data", (t) => {
  const profile = assembledPolicy(t);
  assert.equal(profile.startup.length, 8);
  assert.equal(profile.startup[6], "'sha256-8xy7VEvRHcVJpgA9I6+tD0o2pAXAnYfY/jy/+/5VpDc='");
  assert.equal(profile.routes["/about"].length, 4);
  const article = createHash("sha256").update("article()").digest("base64");
  assert.ok(!profile.routes["/about"].includes("'sha256-" + article + "'"));
  const digest = createHash("sha256").update('self.__next_f.push([1,"about"])').digest("base64");
  assert.equal(profile.routes["/about"][1], "'sha256-" + digest + "'");
  const request = { url: "/about/?from=site", headers: {} };
  const policy = desktopCsp.forRequest(request, profile)(sitePolicy, 200);
  assert.match(policy, /^script-src 'self' 'nonce-/);
  assert.match(policy, /script-src-attr 'none'/);
  assert.ok(policy.includes(request.headers["content-security-policy"]));
  for (const token of [...profile.startup, ...profile.routes["/about"]]) {
    assert.match(token, /^'sha256-[A-Za-z0-9+/]{43}='$/);
    assert.ok(policy.includes(token));
  }
  assert.ok(!policy.includes(profile.routes["/"][1]));
  assert.doesNotMatch(policy, /unsafe-inline|static\.example/);
  assert.match(policy, /'wasm-unsafe-eval'/);
  assert.match(policy, /img-src https:/);
  for (const allowed of ["https://api.example", "wss://socket.example", "https://rpc.walletconnect.org",
    "wss://relay.walletconnect.org", ...server.TAURI_IPC_SOURCES]) {
    assert.ok(connectSrc(policy).includes(allowed));
  }
  for (const broad of ["https:", "wss:", "*"]) assert.ok(!connectSrc(policy).includes(broad));
  const missing = desktopCsp.forRequest({ url: "/missing", headers: {} }, profile)(sitePolicy, 404);
  assert.ok(missing.includes(profile.routes["/_not-found"][1]));
});

test("standalone CSP limits browser uploads to the configured storage paths", (t) => {
  const origins = Object.fromEntries(["media", "ingest", "attachments", "artwork"].map((name) =>
    [name, "https://example-" + name + ".s3.eu-west-1.amazonaws.com"]));
  const profile = assembledPolicy(t, origins);
  const request = { url: "/waves", headers: {} };
  const allowed = connectSrc(desktopCsp.forRequest(request, profile)(sitePolicy, 200));
  assert.deepEqual(allowed.filter((s) => s.includes("amazonaws.com")), [
    origins.media + "/drops/",
    origins.media + "/waves/",
    origins.media + "/distribution/production/",
    origins.ingest + "/prod/drop-media-ingest/drops/",
    origins.ingest + "/prod/wave-media-ingest/waves/",
    origins.attachments + "/production/attachments/incoming/",
    origins.artwork + "/originals/",
  ]);
  assert.ok(!allowed.includes("https:"));
  assert.ok(!assembledPolicy(t).connect.some((s) => s.includes("amazonaws.com")));
  for (const media of ["https://*.s3.eu-west-1.amazonaws.com", "https://example.org",
    origins.media + "/waves/", origins.media + "?partNumber=1", null]) {
    assert.throws(() => assembledPolicy(t, { ...origins, media }), /upload origin/);
  }
  assert.throws(() => assembledPolicy(t, { media: origins.media }), /upload origins/);
});

test("assembly requires an explicit frame policy instead of inheriting other sources", (t) => {
  const root = mkdtempSync(path.join(tmpdir(), "desktop-frame-policy-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  for (const fallback of ["child-src https://media.example", "default-src https://images.example"]) {
    const site = "script-src 'self'; " + fallback;
    assert.throws(() => desktopCsp.buildProfile(root, null, {}, site), /frame-src/);
    const policy = desktopCsp.forRequest({ url: "/", headers: {} }, { ...samplePolicy, site });
    assert.match(policy(site, 200), /; frame-src 'none';/);
  }
});

test("standalone frames use only HTTPS providers from the site policy", () => {
  const site = siteWithoutFrames + " frame-src 'self' https://media.example https://*.art.example http://localhost:6529 blob: data:;";
  const policy = desktopCsp.forRequest({ url: "/", headers: {} }, { ...samplePolicy, site });
  for (const value of [site, [site], undefined]) {
    const result = policy(value, 200);
    const frames = result.split(";").map((part) => part.trim()).filter((part) => part.startsWith("frame-src"));
    assert.deepEqual(frames, ["frame-src https://media.example https://*.art.example"]);
  }
  const narrower = "frame-src 'none'; sandbox";
  assert.deepEqual(policy(narrower, 200), [narrower, policy(undefined, 200)]);
});

test("standalone frames stay disabled without an HTTPS provider", () => {
  for (const extra of ["", " FRAME-SRC 'self';", " frame-src 'none';"]) {
    const site = siteWithoutFrames + extra;
    const policy = desktopCsp.forRequest({ url: "/", headers: {} }, { ...samplePolicy, site });
    assert.match(policy(site, 404), /; frame-src 'none';/);
    assert.match(policy(undefined, 500), /; frame-src 'none';/);
  }
});

test("standalone CSP pairs a fresh nonce with Next and keeps stricter route directives", () => {
  const req = { url: "/waves", headers: {} };
  const first = desktopCsp.forRequest(req, samplePolicy);
  const firstHeader = req.headers["content-security-policy"];
  assert.ok(first(sitePolicy, 200).includes(firstHeader));
  const second = desktopCsp.forRequest(req, samplePolicy);
  assert.notEqual(req.headers["content-security-policy"], firstHeader);
  assert.ok(second(undefined, 200).includes(req.headers["content-security-policy"]));
  const stricter = "default-src 'none'; sandbox";
  assert.deepEqual(second(stricter, 200), [stricter, second(undefined, 200)]);
});

test("standalone CSP reaches both writeHead forms, including repeated headers", () => {
  const run = (headers) => {
    const req = frontRequest("/", ["localhost:43127"]);
    const res = {
      getHeader() {},
      writeHead(status, sent) { return sent; },
    };
    const listener = server.frontListener((_, response) => response.writeHead(200, headers), {
      origins: SITE, keepCsp: true, desktopPolicy: (request) => desktopCsp.forRequest(request, samplePolicy),
    });
    return listener(req, res);
  };
  const name = "Content-Security-Policy";
  assert.match(run({ [name]: sitePolicy })[name], /^script-src 'self' 'nonce-/);
  const raw = run([name, sitePolicy, name, "sandbox", "Other", "ok"]);
  assert.match(raw[1], /^script-src 'self' 'nonce-/);
  assert.equal(raw[3], "sandbox");
  assert.match(raw[5], /^script-src 'self' 'nonce-/);
  assert.deepEqual(raw.slice(-2), ["Other", "ok"]);
});

test("CSP: only the fork bundle needs the IPC compatibility rewrite", () => {
  const { rewritesCsp } = server;
  assert.equal(rewritesCsp("fork", {}), true);
  assert.equal(rewritesCsp("fork", { DESKTOP_KEEP_CSP: "1" }), false);
  // The standalone policy sets the IPC sources directly.
  assert.equal(rewritesCsp("standalone", {}), false);
  assert.equal(rewritesCsp("standalone", { DESKTOP_KEEP_CSP: "1" }), false);
  assert.equal(rewritesCsp(null, {}), false);
});

test("layout detection, public folder and runtime config per layout", () => {
  const { bundleLayout, publicDirOf, siteOrigins } = server;
  const dir = mkdtempSync(path.join(tmpdir(), "layout-test-"));
  try {
    assert.equal(bundleLayout(dir), null);
    mkdirSync(path.join(dir, "renderer", "out"), { recursive: true });
    assert.equal(bundleLayout(dir), "fork");
    assert.equal(publicDirOf(dir, "fork"), path.join(dir, "renderer", "public"));
    mkdirSync(path.join(dir, ".next"), { recursive: true });
    writeFileSync(path.join(dir, ".next", "required-server-files.json"), "{}");
    assert.equal(bundleLayout(dir), "standalone", "the website layout wins");
    assert.equal(publicDirOf(dir, "standalone"), path.join(dir, "public"));
    // The website layout keeps its runtime config in .next/.
    writeFileSync(
      path.join(dir, ".next", "PUBLIC_RUNTIME.json"),
      JSON.stringify({ BASE_ENDPOINT: "https://staging.6529.io" }),
    );
    assert.deepEqual([...siteOrigins(dir)].sort(), [
      "https://staging.6529.io",
      "https://www.staging.6529.io",
    ]);
    // main/config/__PUBLIC_RUNTIME.json (both layouts write it) comes first.
    mkdirSync(path.join(dir, "main", "config"), { recursive: true });
    writeFileSync(
      path.join(dir, "main", "config", "__PUBLIC_RUNTIME.json"),
      JSON.stringify({ BASE_ENDPOINT: "https://6529.io" }),
    );
    assert.deepEqual([...siteOrigins(dir)].sort(), ["https://6529.io", "https://www.6529.io"]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a folder with no bundle fails with ERROR STARTUP and status 1", { timeout: 60_000 }, async () => {
  const dir = mkdtempSync(path.join(tmpdir(), "empty-bundle-"));
  try {
    const child = spawn(process.execPath, [serverJs], {
      env: { ...process.env, DESKTOP_WEB_BUNDLE_DIR: dir, PORT: "0" },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stderr = "";
    child.stderr.on("data", (d) => (stderr += d));
    const code = await new Promise((resolve) => child.on("exit", resolve));
    assert.equal(code, 1);
    assert.match(stderr, /^ERROR STARTUP .*no web bundle/m);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

const webDists = (process.env.DESKTOP_TEST_WEB_DIST || "")
  .split(path.delimiter)
  .map((entry) => entry.trim())
  .filter(Boolean);
const nodeBin = process.env.DESKTOP_TEST_NODE || process.execPath;

if (webDists.length === 0) {
  test("bundle integration tests", { skip: "set DESKTOP_TEST_WEB_DIST" }, () => {});
}

function spawnServer(webDist, env = {}, args = [serverJs]) {
  return spawn(nodeBin, args, {
    env: {
      ...process.env,
      DESKTOP_WEB_BUNDLE_DIR: webDist,
      PORT: "0",
      HOSTNAME: "127.0.0.1",
      DESKTOP_STDIN_LIFELINE: "1",
      ...env,
    },
    stdio: ["pipe", "pipe", "pipe"],
  });
}

function waitReady(child, stderrRef) {
  return new Promise((resolve, reject) => {
    let out = "";
    const timer = setTimeout(() => reject(new Error(`no READY in 90 s\n${stderrRef.text}`)), 90_000);
    child.stdout.on("data", (d) => {
      out += d;
      const m = /^(?:READY4? http:\/\/localhost:|fake web listening on http:\/\/127\.0\.0\.1:)(\d+)\r?\n/m.exec(out);
      if (m) {
        clearTimeout(timer);
        resolve({ port: m[1], out });
      }
    });
    child.on("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`server exited ${code}\n${stderrRef.text}`));
    });
  });
}

async function startServer(t, webDist, env) {
  const child = spawnServer(webDist, env);
  t.after(() => {
    child.stdin.end();
    child.kill();
  });
  const stderr = { text: "" };
  child.stderr.on("data", (d) => (stderr.text += d));
  const { port, out } = await waitReady(child, stderr);
  assert.equal((out.match(/^READY4? /gm) || []).length, 1, "exactly one READY line");
  assert.notEqual(port, "0", "PORT=0 resolves to a real port");
  return `http://127.0.0.1:${port}`;
}

function exitOf(child) {
  return new Promise((resolve) => child.on("exit", (code, signal) => resolve({ code, signal })));
}

// Exercise the actual entry point and TCP sockets without a built website.
// Standalone Next creates and binds its own HTTP server. The fork gives the
// entry point a handler. Both adapters count requests in one handler.
function nextAdapter(dir, layout) {
  const root = layout === "standalone" ? dir : path.join(dir, "renderer", "out");
  const next = path.join(root, "node_modules", "next");
  mkdirSync(next, { recursive: true });
  writeFileSync(path.join(next, "package.json"), '{"name":"next","main":"index.js"}');
  writeFileSync(path.join(next, "index.js"), `
    module.exports = () => {
      let count = 0;
      return {
        prepare: async () => {},
        getRequestHandler: () => (req, res) => res.end(++count + " " + req.url),
      };
    };
  `);
  if (layout === "standalone") {
    mkdirSync(path.join(dir, ".next"));
    writeFileSync(path.join(dir, ".next", "required-server-files.json"), '{"config":{}}');
    writeFileSync(path.join(dir, "desktop-csp.json"), JSON.stringify(samplePolicy));
    const lib = path.join(next, "dist", "server", "lib");
    mkdirSync(lib, { recursive: true });
    writeFileSync(path.join(lib, "start-server.js"), `
      const http = require("node:http");
      exports.startServer = ({ hostname, port }) => new Promise((resolve) => {
        const server = http.createServer(require("next")().getRequestHandler());
        server.on("error", () => process.exit(1));
        server.listen(port, hostname, resolve);
      });
    `);
  }
}

function loopbackFixture(t, layout, env, fault) {
  const dir = mkdtempSync(path.join(tmpdir(), "desktop-loopback-"));
  if (layout !== "fake") nextAdapter(dir, layout);
  const args = [layout === "fake" ? path.resolve(here, "../dev/fake-web/server.js") : serverJs];
  if (fault) {
    // Only the test child sees the simulated ::1 error. IPv4 binds, HTTP
    // and shutdown still use real sockets. Neither server has a test switch.
    const preload = path.join(dir, "bind-error.cjs");
    writeFileSync(preload, `
      const net = require("node:net");
      const listen = net.Server.prototype.listen;
      const fault = ${JSON.stringify(fault)};
      net.Server.prototype.listen = function (...args) {
        const host = typeof args[0] === "object" ? args[0].host : args[1];
        if (host !== "::1") return listen.apply(this, args);
        const error = Object.assign(new Error("simulated IPv6 bind failure"), fault);
        if (fault.sync) throw error;
        process.nextTick(() => this.emit("error", error));
        return this;
      };
    `);
    args.unshift("--require", preload);
  }
  const child = spawnServer(dir, env, args);
  const closed = once(child, "close");
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) child.kill();
    await closed;
    rmSync(dir, { recursive: true, force: true });
  });
  const log = { text: "", stdout: "" };
  child.stderr.on("data", (d) => (log.text += d));
  child.stdout.on("data", (d) => (log.stdout += d));
  return { child, closed, log };
}

async function bindProbe(host, port) {
  const socket = net.createServer();
  socket.listen({ host, port, exclusive: true });
  await once(socket, "listening");
  return socket;
}

async function bindAndRelease(host, port) {
  const socket = await bindProbe(host, port);
  await new Promise((resolve) => socket.close(resolve));
}

const loopbacks = ["127.0.0.1", "::1"];
for (const layout of ["standalone", "fork", "fake"]) {
  test(`${layout}: READY holds both localhost addresses until shutdown`, { timeout: 20_000 }, async (t) => {
    const { child, closed, log } = loopbackFixture(t, layout);
    const { port } = await waitReady(child, log);
    assert.notEqual(port, "0");
    for (const host of loopbacks) {
      await assert.rejects(bindAndRelease(host, Number(port)), { code: "EADDRINUSE" });
    }
    for (const [i, host] of ["127.0.0.1", "[::1]"].entries()) {
      const res = await fetch(`http://${host}:${port}/hello`, {
        headers: { connection: "close" },
        signal: AbortSignal.timeout(5000),
      });
      if (layout === "fake") assert.match(await res.text(), /6529 Desktop fake web/);
      else assert.equal(await res.text(), `${i + 1} /hello`);
      if (layout === "standalone") {
        const policy = res.headers.get("content-security-policy");
        assert.match(policy, /script-src 'self' 'nonce-/);
        assert.match(policy, /; frame-src 'none';/);
      }
    }
    child.stdin.end();
    assert.equal((await closed)[0], 0, log.text);
    const marker = layout === "fake" ? /^fake web listening on /gm : /^READY /gm;
    assert.equal((log.stdout.match(marker) || []).length, 1);
    assert.doesNotMatch(log.stdout, /^READY4 /m);
    for (const host of loopbacks) await bindAndRelease(host, Number(port));
  });

  for (const host of loopbacks) {
    test(`${layout}: busy ${host} refuses startup and frees the other address`, { timeout: 20_000 }, async (t) => {
      const blocker = await bindProbe(host, 0);
      t.after(() => blocker.close());
      const { port } = blocker.address();
      const { closed, log } = loopbackFixture(t, layout, { PORT: String(port) });
      assert.equal((await closed)[0], 2, log.text);
      assert.match(log.text, /^ERROR EADDRINUSE /m);
      assert.doesNotMatch(log.stdout, /READY|fake web listening on/);
      await bindAndRelease(host === "::1" ? "127.0.0.1" : "::1", port);
    });
  }

  test(`${layout}: absent IPv6 reports READY4 only after IPv4 binds`, { timeout: 30_000 }, async (t) => {
    for (const fault of [
      { code: "EADDRNOTAVAIL" }, { code: "EAFNOSUPPORT" }, { code: "EPROTONOSUPPORT", sync: true },
      { code: "WSAEADDRNOTAVAIL" }, { code: "WSAEAFNOSUPPORT" }, { code: "WSAEPROTONOSUPPORT" },
      { errno: 10049 }, { errno: 10047 }, { errno: 10043 },
    ]) {
      const { child, closed, log } = loopbackFixture(t, layout, { HOSTNAME: "::1" }, fault);
      const { port } = await waitReady(child, log);
      assert.notEqual(port, "0");
      await assert.rejects(bindAndRelease("127.0.0.1", Number(port)), { code: "EADDRINUSE" });
      const res = await fetch(`http://127.0.0.1:${port}/hello`, {
        headers: { connection: "close" },
        signal: AbortSignal.timeout(5000),
      });
      assert.equal(res.status, 200);
      await res.text();
      child.stdin.end();
      assert.equal((await closed)[0], 0, log.text);
      assert.deepEqual(log.stdout.split(/\r?\n/).filter((line) => /^(READY|fake web listening on)/.test(line)),
        [`READY4 http://localhost:${port}`]);
      await bindAndRelease("127.0.0.1", Number(port));
    }
  });

  test(`${layout}: no fallback for busy, permission or unknown errors`, { timeout: 30_000 }, async (t) => {
    for (const code of ["EADDRINUSE", "EACCES", "EPERM", "EINVAL", "EIO", "WSAEACCES"]) {
      const { child, closed, log } = loopbackFixture(t, layout, {}, { code });
      child.stdout.on("data", () => {
        if (/READY|fake web listening on/.test(log.stdout)) child.stdin.end();
      });
      assert.equal((await closed)[0], 2, log.text);
      assert.match(log.text, new RegExp("^ERROR " + code + " ", "m"));
      assert.doesNotMatch(log.stdout, /READY|fake web listening on/);
    }
  });

  test(`${layout}: absent IPv6 never excuses a busy IPv4 port`, { timeout: 20_000 }, async (t) => {
    const blocker = await bindProbe("127.0.0.1", 0);
    t.after(() => blocker.close());
    const { closed, log } = loopbackFixture(t, layout, { PORT: String(blocker.address().port) },
      { code: "EADDRNOTAVAIL" });
    assert.equal((await closed)[0], 2, log.text);
    assert.match(log.text, /^ERROR EADDRINUSE /m);
    assert.doesNotMatch(log.stdout, /READY|fake web listening on/);
  });
}

const connectSrc = (csp) =>
  ((/(?:^|;)\s*connect-src([^;]*)/i.exec(csp || "") || [])[1] || "").trim().split(/\s+/);

for (const webDist of webDists) {
  const layout = server.bundleLayout(webDist) ?? "unknown";
  const name = `bundle (${layout}, ${path.basename(webDist)})`;

  test(`${name}: /about/release-notes redirects to the in-app wave`, { timeout: 180_000 }, async (t) => {
    const origin = await startServer(t, webDist);
    for (const method of ["GET", "HEAD"]) {
      const res = await fetch(`${origin}/about/release-notes`, { method, redirect: "manual" });
      assert.equal(res.status, 301, method);
      assert.equal(
        res.headers.get("location"),
        "/waves/05b14183-e153-4e47-bc66-42a0f49102d4",
        method,
      );
    }
    // The target renders here.
    const page = await fetch(`${origin}/waves/05b14183-e153-4e47-bc66-42a0f49102d4`, { redirect: "manual" });
    assert.equal(page.status, 200);
    assert.match(page.headers.get("content-type") || "", /text\/html/);
    // Local redirects are untouched (next.config: /delegation/* -> /safe-collecting/*).
    const local = await fetch(`${origin}/delegation/delegation-center`, { redirect: "manual" });
    assert.equal(local.status, 308);
    assert.match(local.headers.get("location") || "", /^\/safe-collecting/);
  });

  test(`${name}: /favicon.ico is the bundle's icon, not a profile page`, { timeout: 180_000 }, async (t) => {
    const origin = await startServer(t, webDist);
    const publicDir = server.publicDirOf(webDist, layout);
    const expected = server.loadFavicon(publicDir);
    assert.ok(expected, "the bundle has an icon file");
    const res = await fetch(`${origin}/favicon.ico`, { redirect: "manual" });
    assert.equal(res.status, 200);
    assert.equal(res.headers.get("content-type"), expected.type);
    assert.match(res.headers.get("cache-control") || "", /max-age=86400/);
    const body = Buffer.from(await res.arrayBuffer());
    assert.ok(body.equals(readFileSync(path.join(publicDir, expected.file))));
    const head = await fetch(`${origin}/favicon.ico`, { method: "HEAD" });
    assert.equal(head.status, 200);
    assert.equal(head.headers.get("content-length"), String(body.length));
    // Other public files still come from Next.
    const svg = await fetch(`${origin}/favicon.svg`, { method: "HEAD" });
    assert.equal(svg.status, 200);
    assert.match(svg.headers.get("content-type") || "", /svg/);
  });

  test(`${name}: CSP connect-src allows Tauri IPC (${layout === "standalone" ? "Desktop policy" : "added by server.js; DESKTOP_KEEP_CSP=1 keeps the built policy"})`, { timeout: 180_000 }, async (t) => {
    const origin = await startServer(t, webDist);
    const home = await fetch(`${origin}/`);
    const homeCsp = home.headers.get("content-security-policy");
    assert.ok(homeCsp, "the home page has a CSP");
    for (const route of ["/", "/waves", "/about/release-notes", "/route-that-does-not-exist"]) {
      const res = await fetch(`${origin}${route}`, { redirect: "manual" });
      const csp = res.headers.get("content-security-policy");
      if (csp === null) continue; // a response without a policy is left alone
      for (const source of server.TAURI_IPC_SOURCES) {
        assert.ok(connectSrc(csp).includes(source), `${route}: ${source} in connect-src`);
      }
    }
    const kept = await startServer(t, webDist, { DESKTOP_KEEP_CSP: "1" });
    const keptCsp = (await fetch(`${kept}/`)).headers.get("content-security-policy");
    assert.ok(keptCsp);
    if (layout === "standalone") {
      const withoutNonce = (policy) => policy.replace(/'nonce-[^']+'/g, "'nonce'");
      assert.equal(withoutNonce(keptCsp), withoutNonce(homeCsp), "DESKTOP_KEEP_CSP only affects the fork");
      assert.notEqual(keptCsp, homeCsp);
      assert.match(homeCsp, /script-src 'self' 'nonce-[^']+' 'sha256-/);
      assert.doesNotMatch(homeCsp, /script-src [^;]*('unsafe-inline'|https:)/);
      assert.ok(!connectSrc(homeCsp).some((source) => ["https:", "wss:", "*"].includes(source)));
      assert.equal(server.withTauriIpc(homeCsp), homeCsp, "already complete");
    } else {
      assert.ok(!connectSrc(keptCsp).includes("ipc://localhost"), "policy as built");
      assert.equal(server.withTauriIpc(keptCsp), homeCsp, "only connect-src differs");
    }
  });

  test(`${name}: busy port gives ERROR EADDRINUSE and status 2`, { timeout: 120_000 }, async (t) => {
    const blocker = net.createServer();
    await new Promise((resolve) => blocker.listen(0, "127.0.0.1", resolve));
    t.after(() => blocker.close());
    const child = spawnServer(webDist, { PORT: String(blocker.address().port) });
    let stderr = "";
    let stdout = "";
    child.stderr.on("data", (d) => (stderr += d));
    child.stdout.on("data", (d) => (stdout += d));
    const { code } = await exitOf(child);
    assert.equal(code, 2, stderr);
    assert.match(stderr, /^ERROR EADDRINUSE /m);
    assert.doesNotMatch(stdout, /READY/);
  });

  test(`${name}: invalid PORT gives ERROR EINVAL and status 2`, { timeout: 60_000 }, async () => {
    const child = spawnServer(webDist, { PORT: "70000" });
    let stderr = "";
    child.stderr.on("data", (d) => (stderr += d));
    const { code } = await exitOf(child);
    assert.equal(code, 2);
    assert.match(stderr, /^ERROR EINVAL /m);
  });

  test(`${name}: non-loopback HOSTNAME is ignored; the stdin lifeline exits 0`, { timeout: 180_000 }, async () => {
    const child = spawnServer(webDist, { HOSTNAME: "0.0.0.0" });
    const stderr = { text: "" };
    child.stderr.on("data", (d) => (stderr.text += d));
    const { port } = await waitReady(child, stderr);
    assert.match(stderr.text, /ignoring non-loopback HOSTNAME "0\.0\.0\.0"/);
    const res = await fetch(`http://127.0.0.1:${port}/favicon.ico`, { method: "HEAD" });
    assert.equal(res.status, 200);
    const exited = exitOf(child);
    child.stdin.end();
    const { code } = await exited;
    assert.equal(code, 0, stderr.text);
    assert.match(stderr.text, /stopping \(stdin (closed|error)\)/);
  });
}

for (const webDist of webDists.filter((dir) => server.bundleLayout(dir) === "standalone")) {
  test("standalone pages authorize the inline data Next sends for hydration", { timeout: 180_000 }, async (t) => {
    const origin = await startServer(t, webDist);
    const index = await fetch(origin + "/tools/api/index.html?test=1", { redirect: "manual" });
    assert.equal(index.status, 307);
    assert.equal(index.headers.get("location"), "/tools/api?test=1");
    const docs = ["/tools/api", "/tools/api/authentication"];
    const prerendered = ["/about", "/browser-connector", "/network", "/capital", ...docs];
    for (const route of [...prerendered, "/waves/05b14183-e153-4e47-bc66-42a0f49102d4"]) {
      const response = await fetch(origin + route, { redirect: "manual" });
      assert.equal(response.status, 200);
      const policy = response.headers.get("content-security-policy");
      const html = await response.text();
      let checked = 0;
      let bootstrapped = false;
      for (const [, attrs, content] of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)) {
        const bootstrap = /\bid="_R_"/.test(attrs);
        const streamed = content.startsWith("requestAnimationFrame(function(){$RT=") || content.startsWith("$RB=[];");
        const docsInline = docs.includes(route) && content && !/\b(?:type|src)=/.test(attrs);
        if (!docsInline && !bootstrap && !streamed && !content.includes("self.__next_f.push(")) continue;
        bootstrapped ||= bootstrap;
        const nonce = /\bnonce="([^"]+)"/.exec(attrs)?.[1];
        const digest = createHash("sha256").update(content.replace(/\r\n?/g, "\n")).digest("base64");
        if (prerendered.includes(route)) assert.ok(policy.includes("'sha256-" + digest + "'"));
        else assert.ok(nonce && policy.includes("'nonce-" + nonce + "'"));
        checked++;
      }
      if (prerendered.includes(route)) assert.ok(bootstrapped, "expected the website runtime on " + route);
      assert.ok(checked > 0, "expected Next hydration data on " + route);
    }
  });

  test(`bundle (standalone, ${path.basename(webDist)}): regenerated pages stay in memory, not under .next/server/route-cache`, { timeout: 180_000 }, async (t) => {
    const routeCache = path.join(webDist, ".next", "server", "route-cache");
    rmSync(routeCache, { recursive: true, force: true });
    const origin = await startServer(t, webDist);
    for (const route of ["/", "/about/tech/wallet-authentication", "/tools/api", "/museum/genesis/fidenza"]) {
      const res = await fetch(`${origin}${route}`);
      assert.equal(res.status, 200, route);
      await res.arrayBuffer();
    }
    await new Promise((resolve) => setTimeout(resolve, 1500));
    assert.equal(existsSync(routeCache), false, "nothing written under .next/server/route-cache");
  });
}
