#!/usr/bin/env node
// 6529 Desktop web server entry.
//
// Runs a built 6529 website as a Next.js production server on loopback. Two
// bundle layouts are supported; the one present in the bundle folder is used:
//
// 1. Website standalone bundle (web/build-web-main.sh, from the website's own
//    repository, `output: "standalone"`):
//      next-server.js        the server.js Next generates (kept for reference;
//                            this file starts the same server itself)
//      .next/**              server build, required-server-files.json,
//                            BUILD_ID, PUBLIC_RUNTIME.json, static/
//      node_modules/**       only the traced runtime dependencies
//      public/**             static files
//      main/config/__PUBLIC_RUNTIME.json  endpoints copied from
//                            .next/PUBLIC_RUNTIME.json for the host
//
// 2. 6529-core fork bundle (web/build-web.sh, the Electron app's fork):
//      package.json, next.config.mjs, main/config/__PUBLIC_RUNTIME.json,
//      renderer/config/env.schema.runtime.cjs, renderer/out/** (next build
//      output + node_modules), renderer/public/**,
//      renderer/content/public-reviews/**
//
// Environment contract with the host:
//   PORT       port to listen on (default 6529; 0 = any free port)
//   HOSTNAME   loopback only. The primary is always 127.0.0.1.
//   DESKTOP_STDIN_LIFELINE=1 (or the older DESKTOP_EXIT_ON_STDIN_CLOSE=1)
//              exit when stdin closes (docs/child-lifeline.md; orphan guard for
//              hosts that keep a pipe to the child).
//   DESKTOP_KEEP_CSP=1  fork bundle only: serve its Content-Security-Policy
//              unchanged (see "Tauri IPC" below).
//   DESKTOP_WEB_BUNDLE_DIR  tests only: run against a bundle folder other
//              than this file's own (the host never sets it).
// Output: exactly one line `READY http://localhost:<port>` on stdout once both
// sockets are listening and Next is prepared. Only when IPv6 is unavailable
// the marker is `READY4` and just IPv4 listens. On a bind failure it prints
// `ERROR <code> <message>` to stderr and exits with status 2. Other startup
// failures print `ERROR STARTUP ...` and exit 1.
// SIGTERM, SIGINT, SIGBREAK and SIGHUP close the server and exit 0.
//
// What this file adds in front of Next, for both layouts (see docs/parity.md):
//   - Redirects to the website's own origin (BASE_ENDPOINT, e.g.
//     https://6529.io/waves/<id> from /about/release-notes) become redirects
//     to the same path here, so the page opens in the app instead of the
//     host sending it to the system browser.
//   - `/favicon.ico` is answered from the bundle's own icon file
//     (public/favicon.ico, else favicon.png, else favicon.svg). Neither
//     bundle has a favicon.ico, so the path used to fall through to the
//     `[user]` route and server-render a profile (with backend calls) for the
//     handle "favicon.ico" every time WebView2 asked for it.
//   - Tauri IPC (fork bundle only): the bridge talks to the host through
//     `http://ipc.localhost/<command>` (Windows) or `ipc://localhost/<command>`
//     (macOS, Linux). The fork's CSP connect-src allows neither, so Tauri
//     falls back to postMessage after a blocked fetch, and every bridge call
//     logs two CSP violations. Both origins are added to connect-src; nothing
//     else in the policy changes. DESKTOP_KEEP_CSP=1 turns this off.
//     The standalone website bundle uses a Desktop policy for scripts and
//     connections. It retains both IPC origins regardless of DESKTOP_KEEP_CSP.

"use strict";

const fs = require("node:fs");
const http = require("node:http");
const net = require("node:net");
const Module = require("node:module");
const path = require("node:path");

process.env.NODE_ENV = "production";

const webDir = process.env.DESKTOP_WEB_BUNDLE_DIR
  ? path.resolve(process.env.DESKTOP_WEB_BUNDLE_DIR)
  : __dirname;
const rendererDir = path.join(webDir, "renderer");

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "::1", "localhost"]);
const DEFAULT_HOST = "127.0.0.1";
const DEFAULT_PORT = 6529;

/** "standalone" (website bundle), "fork" (6529-core bundle) or null. */
function bundleLayout(bundleDir) {
  if (fs.existsSync(path.join(bundleDir, ".next", "required-server-files.json"))) {
    return "standalone";
  }
  if (fs.existsSync(path.join(bundleDir, "renderer", "out"))) {
    return "fork";
  }
  return null;
}

/** The folder Next serves public files from, per layout. */
function publicDirOf(bundleDir, layout) {
  return layout === "standalone"
    ? path.join(bundleDir, "public")
    : path.join(bundleDir, "renderer", "public");
}

function resolveHost() {
  const requested = (process.env.HOSTNAME || "").trim();
  if (requested.length === 0) {
    return DEFAULT_HOST;
  }
  if (LOOPBACK_HOSTS.has(requested.toLowerCase())) {
    // Neither DNS nor HOSTNAME may move the primary away from IPv4.
    return DEFAULT_HOST;
  }
  console.error(
    `[web-server] ignoring non-loopback HOSTNAME "${requested}"; binding ${DEFAULT_HOST}`,
  );
  return DEFAULT_HOST;
}

function resolvePort() {
  const raw = (process.env.PORT || "").trim();
  if (raw.length === 0) {
    return DEFAULT_PORT;
  }
  const port = Number(raw);
  if (!Number.isInteger(port) || port < 0 || port > 65535) {
    console.error(`ERROR EINVAL invalid PORT "${raw}"`);
    process.exit(2);
  }
  return port;
}

// ─── Redirects to the website's own origin ─────────────────────────────────

const DEFAULT_SITE_ORIGIN = "https://6529.io";
const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);
// Where each layout keeps its baked public runtime config.
const RUNTIME_CONFIG_FILES = [
  ["main", "config", "__PUBLIC_RUNTIME.json"],
  [".next", "PUBLIC_RUNTIME.json"],
];

// The origins of the website this bundle is built from: BASE_ENDPOINT from
// the baked public runtime config, plus its www. twin.
function siteOrigins(bundleDir) {
  let base = DEFAULT_SITE_ORIGIN;
  for (const parts of RUNTIME_CONFIG_FILES) {
    try {
      const config = JSON.parse(
        fs.readFileSync(path.join(bundleDir, ...parts), "utf8"),
      );
      if (typeof config.BASE_ENDPOINT === "string" && config.BASE_ENDPOINT) {
        base = config.BASE_ENDPOINT;
        break;
      }
    } catch {
      // No config here: try the next file, else keep the default.
    }
  }
  const origins = new Set();
  try {
    const url = new URL(base);
    if (url.protocol === "https:" || url.protocol === "http:") {
      origins.add(url.origin);
      const twin = new URL(url.origin);
      twin.hostname = url.hostname.startsWith("www.")
        ? url.hostname.slice(4)
        : `www.${url.hostname}`;
      origins.add(twin.origin);
    }
  } catch {
    // Not a URL: no origins, nothing is rewritten.
  }
  return origins;
}

// A redirect target on the website's own origin, as a path on this server
// (`/waves/<id>?x#y`); null for anything else, which stays as it is.
function localizeLocation(location, origins) {
  if (typeof location !== "string" || location.length === 0) {
    return null;
  }
  let url;
  try {
    url = new URL(location);
  } catch {
    return null; // relative: already local
  }
  if (!origins.has(url.origin)) {
    return null;
  }
  // The parsed path must start with exactly one separator to stay local.
  if (
    !url.pathname.startsWith("/") ||
    url.pathname[1] === "/" ||
    url.pathname[1] === "\\"
  ) {
    return null;
  }
  return `${url.pathname}${url.search}${url.hash}`;
}

// Rewrites the Location header of a redirect to the website's origin just
// before the head is sent. Every response head goes through writeHead (also
// the implicit one on the first write), so wrapping it covers every way
// Next sets headers.
function localizeRedirects(res, origins) {
  const writeHead = res.writeHead;
  res.writeHead = function patchedWriteHead(statusCode, ...rest) {
    if (REDIRECT_STATUSES.has(statusCode)) {
      let headers = rest[rest.length - 1];
      if (headers && typeof headers === "object" && !Array.isArray(headers)) {
        for (const key of Object.keys(headers)) {
          if (key.toLowerCase() === "location") {
            const local = localizeLocation(String(headers[key]), origins);
            if (local !== null) {
              headers = { ...headers, [key]: local };
              rest[rest.length - 1] = headers;
            }
          }
        }
      }
      const current = res.getHeader("location");
      const local = localizeLocation(
        Array.isArray(current) ? current[0] : current,
        origins,
      );
      if (local !== null) {
        res.setHeader("location", local);
      }
    }
    return writeHead.call(this, statusCode, ...rest);
  };
}

// ─── Tauri IPC in the CSP ───────────────────────────────────────────────────

const TAURI_IPC_SOURCES = ["http://ipc.localhost", "ipc://localhost"];
const CSP_HEADER = "content-security-policy";

// The policy with Tauri's IPC origins appended to connect-src (once). A
// policy without connect-src is returned unchanged: default-src then governs
// connections, and widening it would allow more than IPC.
function withTauriIpc(value) {
  if (typeof value !== "string") {
    return value;
  }
  return value.replace(
    /(^|;)(\s*connect-src)([^;]*)/i,
    (match, start, name, list) => {
      const present = new Set(list.trim().split(/\s+/));
      const missing = TAURI_IPC_SOURCES.filter((source) => !present.has(source));
      return missing.length === 0
        ? match
        : `${start}${name}${list.replace(/\s*$/, "")} ${missing.join(" ")}`;
    },
  );
}

function fixCspValue(value) {
  return Array.isArray(value) ? value.map(withTauriIpc) : withTauriIpc(value);
}

// Next can set the header through setHeader or writeHead.
function addTauriIpcToCsp(res) {
  rewriteCsp(res, fixCspValue);
}

function rewriteCsp(res, transform) {
  const writeHead = res.writeHead;
  res.writeHead = function patchedWriteHead(statusCode, ...rest) {
    const headers = rest[rest.length - 1];
    let explicit = false;
    if (headers && typeof headers === "object" && !Array.isArray(headers)) {
      for (const key of Object.keys(headers)) {
        if (key.toLowerCase() === CSP_HEADER) {
          explicit = true;
          rest[rest.length - 1] = { ...rest[rest.length - 1], [key]: transform(headers[key], statusCode) };
        }
      }
    } else if (Array.isArray(headers)) {
      // Raw [name, value, name, value, ...] form.
      const rewritten = [];
      for (let i = 0; i + 1 < headers.length; i += 2) {
        if (String(headers[i]).toLowerCase() === CSP_HEADER) {
          explicit = true;
          const values = transform(headers[i + 1], statusCode);
          for (const value of [values].flat()) rewritten.push(headers[i], value);
        } else {
          rewritten.push(headers[i], headers[i + 1]);
        }
      }
      if (explicit) rest[rest.length - 1] = rewritten;
    }
    if (!explicit) {
      const value = transform(res.getHeader(CSP_HEADER), statusCode);
      if (value !== undefined) res.setHeader(CSP_HEADER, value);
    }
    return writeHead.call(this, statusCode, ...rest);
  };
}

// ─── /favicon.ico ───────────────────────────────────────────────────────────

const FAVICON_PATH = "/favicon.ico";
const FAVICON_CANDIDATES = [
  ["favicon.ico", "image/x-icon"],
  ["favicon.png", "image/png"],
  ["favicon.svg", "image/svg+xml"],
];
// A day; the icon only changes with a new bundle.
const FAVICON_CACHE_CONTROL = "public, max-age=86400";

// The bundle's own icon, read once: { body, type, file } or null.
function loadFavicon(publicDir) {
  for (const [file, type] of FAVICON_CANDIDATES) {
    try {
      const body = fs.readFileSync(path.join(publicDir, file));
      if (body.length > 0) {
        return { body, type, file };
      }
    } catch {
      // Try the next one.
    }
  }
  return null;
}

// Answers GET/HEAD /favicon.ico (any query) before it reaches Next. Returns
// true when it answered.
function serveFavicon(req, res, favicon) {
  const method = req.method || "GET";
  if (method !== "GET" && method !== "HEAD") {
    return false;
  }
  const pathname = (req.url || "").split(/[?#]/, 1)[0];
  if (pathname !== FAVICON_PATH) {
    return false;
  }
  if (!favicon) {
    res.writeHead(404, {
      "Content-Length": "0",
      "Cache-Control": FAVICON_CACHE_CONTROL,
    });
    res.end();
    return true;
  }
  res.writeHead(200, {
    "Content-Type": favicon.type,
    "Content-Length": String(favicon.body.length),
    "Cache-Control": FAVICON_CACHE_CONTROL,
    "X-Content-Type-Options": "nosniff",
  });
  res.end(method === "HEAD" ? undefined : favicon.body);
  return true;
}

// ─── Shared request front ───────────────────────────────────────────────────

function hasAppHost(req) {
  // Node can combine or drop duplicate headers in req.headers. Require one
  // Host and use the port the socket actually bound, including for PORT=0.
  const hosts = req.headersDistinct.host;
  const port = req.socket.localPort;
  if (hosts?.length !== 1 || !Number.isInteger(port) || port < 1 || port > 65535) {
    return false;
  }
  const host = hosts[0].toLowerCase();
  // Browsers omit the default HTTP port in the Host header.
  return ["localhost", "127.0.0.1", "[::1]"].some(
    (name) => host === `${name}:${port}` || (port === 80 && host === name),
  );
}

// Wraps Next's request listener with the additions above. Same for both
// layouts.
function frontListener(listener, { origins, favicon, keepCsp, desktopPolicy, docsAliases }) {
  return function desktopFront(req, res) {
    if (!hasAppHost(req)) {
      res.writeHead(400, { "Content-Length": "0", Connection: "close" });
      res.end();
      return undefined;
    }
    if (serveFavicon(req, res, favicon)) {
      return undefined;
    }
    // The static API site renders its navigation for extensionless page
    // URLs. Visiting the raw HTML path makes React redraw that navigation.
    if (docsAliases && (req.method === "GET" || req.method === "HEAD")) {
      const file = req.url.split("?", 1)[0];
      if (Object.hasOwn(docsAliases, file)) {
        const location = docsAliases[file] + req.url.slice(file.length);
        res.writeHead(307, { Location: location, "Content-Length": "0" });
        res.end();
        return undefined;
      }
    }
    localizeRedirects(res, origins);
    if (desktopPolicy) {
      rewriteCsp(res, desktopPolicy(req));
    } else if (!keepCsp) {
      addTauriIpcToCsp(res);
    }
    return listener(req, res);
  };
}

// Only the fork needs the IPC-only rewrite. The standalone policy includes
// both IPC origins and always applies to the website bundle.
function rewritesCsp(layout, env = process.env) {
  return layout === "fork" && env.DESKTOP_KEEP_CSP !== "1";
}

function frontOptions(layout) {
  let desktopPolicy;
  let docsAliases;
  if (layout === "standalone") {
    const { forRequest } = require("./desktop-csp.cjs");
    const profile = JSON.parse(fs.readFileSync(path.join(webDir, "desktop-csp.json"), "utf8"));
    desktopPolicy = (req) => forRequest(req, profile);
    docsAliases = profile.docsAliases;
  }
  return {
    desktopPolicy,
    docsAliases,
    origins: siteOrigins(webDir),
    favicon: loadFavicon(publicDirOf(webDir, layout)),
    keepCsp: !rewritesCsp(layout),
  };
}

function installLifeline(shutdown) {
  if (
    process.env.DESKTOP_STDIN_LIFELINE === "1" ||
    process.env.DESKTOP_EXIT_ON_STDIN_CLOSE === "1"
  ) {
    process.stdin.on("end", () => shutdown("stdin closed"));
    process.stdin.on("close", () => shutdown("stdin closed"));
    process.stdin.on("error", () => shutdown("stdin error"));
    process.stdin.resume();
  }
}

// localhost may resolve to either family for the whole life of the window.
// Bind ::1 first, retaining the socket even for PORT=0. Hand
// its connections to the same HTTP server, including Next's upgrade handler.
function bindLoopbacks(host, requestedPort) {
  return new Promise((resolve) => {
    let primary;
    let ready = false;
    const second = net.createServer({ allowHalfOpen: true }, (socket) => {
      if (!ready) {
        socket.destroy();
        return;
      }
      primary.emit("connection", socket);
    });
    const close = () => {
      ready = false;
      if (second.listening) second.close();
    };
    const failed = (error) => {
      close();
      if (primary?.listening) primary.close();
      console.error(`ERROR ${error.code || "UNKNOWN"} ${error.message}`);
      process.exit(2);
    };
    const bound = (ipv6) => {
      const port = ipv6 ? second.address().port : requestedPort;
      resolve({
        port,
        attach(server) {
          primary = server;
          // Register before Next's own bind-error handler exits with code 1.
          server.on("error", failed);
          server.once("close", close);
          return server;
        },
        ready() {
          const address = primary?.address();
          if ((ipv6 && !second.listening) || address?.address !== host || (port && address.port !== port)) {
            failed(new Error("required localhost listener is missing"));
            return;
          }
          ready = true;
          process.stdout.write(`${ipv6 ? "READY" : "READY4"} http://localhost:${address.port}\n`);
        },
        close,
      });
    };
    const bindError = (error) => {
      // Only a missing IPv6 address or unsupported family/protocol permits
      // IPv4 alone. A busy, reserved or inaccessible port must stop startup.
      const code = error.code ?? error.errno;
      if ([
        "EADDRNOTAVAIL", "EAFNOSUPPORT", "EPROTONOSUPPORT",
        "WSAEADDRNOTAVAIL", "WSAEAFNOSUPPORT", "WSAEPROTONOSUPPORT",
        10049, 10047, 10043,
      ].includes(code)) {
        bound(false);
      } else {
        failed(error);
      }
    };
    second.once("error", bindError);
    try {
      second.listen({ port: requestedPort, host: "::1", exclusive: true }, () => {
        second.off("error", bindError);
        second.on("error", failed);
        bound(true);
      });
    } catch (error) {
      bindError(error);
    }
  });
}

// ─── Website standalone bundle ──────────────────────────────────────────────

async function startStandalone() {
  const host = resolveHost();
  const requestedPort = resolvePort();
  const front = frontOptions("standalone");

  // As the generated standalone server.js does: Next resolves its manifests
  // against the working directory.
  process.chdir(webDir);
  // The website's own code never reads DESKTOP_RENDERER_DIR; drop the host's
  // value so it cannot point at the wrong folder.
  delete process.env.DESKTOP_RENDERER_DIR;

  const required = JSON.parse(
    fs.readFileSync(path.join(webDir, ".next", "required-server-files.json"), "utf8"),
  );
  const nextConfig = required.config;
  if (!nextConfig || typeof nextConfig !== "object") {
    throw new Error(".next/required-server-files.json has no config");
  }
  if (nextConfig.assetPrefix) {
    // The window loads everything from this server; a CDN asset prefix would
    // fetch the page's scripts from the network instead.
    console.error(
      `[web-server] warning: bundle was built with assetPrefix ${nextConfig.assetPrefix}`,
    );
  }
  // Keep regenerated pages in memory instead of writing them under
  // .next/server/route-cache: those paths repeat the route (up to ~200
  // characters), and the bundle folder is the install folder, whose paths the
  // installer and uninstaller must keep under Windows' 260-character limit.
  //
  // Load each route's server code when the route is first asked for, not all
  // ~380 routes at start (Next's experimental.preloadEntriesOnStart, on by
  // default). The preload runs synchronously right after the server starts
  // listening, so the first request (the host's readiness probe, then the home
  // page) waited behind it: measured on Windows, home page answered 1.6 s ->
  // 0.7 s after start, and the server's memory after a page mix and a minute
  // idle 190 -> 148 MiB. A route's first visit loads its code then (tens of
  // milliseconds); see the Next.js memory-usage guide.
  nextConfig.experimental = {
    ...nextConfig.experimental,
    isrFlushToDisk: false,
    preloadEntriesOnStart: false,
  };
  process.env.__NEXT_PRIVATE_STANDALONE_CONFIG = JSON.stringify(nextConfig);

  const pair = await bindLoopbacks(host, requestedPort);
  const { port } = pair;
  process.env.PORT = String(port);
  process.env.HOSTNAME = host;

  const requireFromWeb = Module.createRequire(path.join(webDir, "server.js"));
  requireFromWeb("next");
  const { startServer } = requireFromWeb("next/dist/server/lib/start-server");

  // startServer creates its own HTTP server; put the desktop front on the
  // listener of the first one it creates (the only one in production).
  const createServer = http.createServer;
  http.createServer = function desktopCreateServer(...args) {
    http.createServer = createServer;
    const index = args.findIndex((arg) => typeof arg === "function");
    if (index !== -1) {
      args[index] = frontListener(args[index], front);
    }
    return pair.attach(createServer.apply(this, args));
  };

  let keepAliveTimeout = Number.parseInt(process.env.KEEP_ALIVE_TIMEOUT, 10);
  if (!Number.isFinite(keepAliveTimeout) || keepAliveTimeout < 0) {
    keepAliveTimeout = undefined;
  }

  let shuttingDown = false;
  const shutdown = (reason) => {
    if (shuttingDown) {
      return;
    }
    shuttingDown = true;
    console.error(`[web-server] stopping (${reason})`);
    pair.close();
    process.exit(0);
  };
  // startServer adds its own SIGINT/SIGTERM cleanup (exit 130/143); these
  // listeners run first and exit 0, as the fork bundle does.
  for (const signal of ["SIGTERM", "SIGINT", "SIGBREAK", "SIGHUP"]) {
    process.on(signal, () => shutdown(signal));
  }
  installLifeline(shutdown);

  // Resolves once the socket is listening and the request handlers are ready.
  await startServer({
    dir: webDir,
    isDev: false,
    config: nextConfig,
    hostname: host,
    port,
    allowRetry: false,
    keepAliveTimeout,
  });
  pair.ready();
}

// ─── 6529-core fork bundle ──────────────────────────────────────────────────

// Make the materialised runtime node_modules visible to every module,
// including next.config.mjs, which lives above renderer/.
function bootstrapNodePath(nodeModulesDirs) {
  const current = (process.env.NODE_PATH || "")
    .split(path.delimiter)
    .filter((entry) => entry.length > 0);
  const merged = [
    ...nodeModulesDirs.filter((dir) => !current.includes(dir)),
    ...current,
  ];
  process.env.NODE_PATH = merged.join(path.delimiter);
  Module._initPaths();
}

function loadNext(nodeModulesDir) {
  const nextPackageJson = path.join(nodeModulesDir, "next", "package.json");
  if (!fs.existsSync(nextPackageJson)) {
    throw new Error(`Next.js runtime not found at ${nextPackageJson}`);
  }
  const loaded = Module.createRequire(nextPackageJson)("next");
  const factory = typeof loaded === "function" ? loaded : loaded.default;
  if (typeof factory !== "function") {
    throw new Error("Failed to resolve the Next.js factory");
  }
  return factory;
}

async function startFork() {
  // The frontend reads public/ and content/ from DESKTOP_RENDERER_DIR because
  // the server does not run from the frontend folder.
  process.env.DESKTOP_RENDERER_DIR = rendererDir;
  // Next's compiled server resolves its manifests against process.cwd(); a cwd
  // on another drive (Windows) or folder produces broken paths and HTTP 500s.
  // `next start` runs from the project folder, so do the same.
  process.chdir(rendererDir);

  const host = resolveHost();
  const port = resolvePort();
  const front = frontOptions("fork");

  const nodeModulesDir = path.join(rendererDir, "out", "node_modules");
  bootstrapNodePath([nodeModulesDir]);

  const next = loadNext(nodeModulesDir);
  const nextApp = next({ dir: rendererDir, dev: false });
  const handle = nextApp.getRequestHandler();
  await nextApp.prepare();

  const pair = await bindLoopbacks(host, port);
  const server = pair.attach(http.createServer(frontListener((req, res) => handle(req, res), front)));

  let shuttingDown = false;
  const shutdown = (reason) => {
    if (shuttingDown) {
      return;
    }
    shuttingDown = true;
    console.error(`[web-server] stopping (${reason})`);
    const force = setTimeout(() => process.exit(0), 3000);
    force.unref();
    pair.close();
    server.close(() => process.exit(0));
    if (typeof server.closeAllConnections === "function") {
      server.closeAllConnections();
    }
  };
  for (const signal of ["SIGTERM", "SIGINT", "SIGBREAK", "SIGHUP"]) {
    process.on(signal, () => shutdown(signal));
  }
  installLifeline(shutdown);

  server.listen({ port: pair.port, host, exclusive: true }, pair.ready);
}

function main() {
  const layout = bundleLayout(webDir);
  if (layout === "standalone") {
    return startStandalone();
  }
  if (layout === "fork") {
    return startFork();
  }
  return Promise.reject(
    new Error(`no web bundle in ${webDir} (neither .next/required-server-files.json nor renderer/out)`),
  );
}

if (require.main === module) {
  main().catch((error) => {
    console.error(`ERROR STARTUP ${error && error.stack ? error.stack : error}`);
    process.exit(1);
  });
}

module.exports = {
  TAURI_IPC_SOURCES,
  addTauriIpcToCsp,
  bundleLayout,
  frontListener,
  loadFavicon,
  localizeLocation,
  localizeRedirects,
  publicDirOf,
  rewritesCsp,
  serveFavicon,
  siteOrigins,
  withTauriIpc,
};
