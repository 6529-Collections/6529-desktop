"use strict";

const { createHash, randomBytes } = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");

const hash = (text) => "'sha256-" + createHash("sha256").update(text).digest("base64") + "'";

// Match app/layout.tsx in the pinned website. The member script comes from
// components/layout/memberStartup.ts and runs between the sidebar and reload scripts.
const startupIds = [
  "", "", "", "native-startup-bootstrap", "small-web-startup-bootstrap",
  "sidebar-startup-bootstrap", "member-startup-bootstrap", "",
];
const memberHash = "'sha256-8xy7VEvRHcVJpgA9I6+tD0o2pAXAnYfY/jy/+/5VpDc='";

function isStartupProfile(hashes) {
  return Array.isArray(hashes) && hashes.length === startupIds.length && hashes[6] === memberHash;
}

// Read the scripts once from the trusted, prerendered About page.
function startupScripts(head) {
  if (head.length !== startupIds.length || head.some(({ id }, i) => id !== startupIds[i]) ||
      head[0].text !== "window.__6529LegacyBrowser=true;" ||
      head[1].text !== "void class{static{window.__6529LegacyBrowser=false}};" ||
      !head[2].text.startsWith("(function(){try{if(window.__6529LegacyBrowser!==true)return;") ||
      !head[7].text.includes('"6529:version-reload"')) {
    throw new Error("Review the Desktop startup scripts after the website layout change");
  }
  const hashes = head.map(({ text }) => hash(text));
  if (!isStartupProfile(hashes)) throw new Error("Review the website member startup script");
  return hashes;
}

// Only allow Next's static bootstrap and serialized data pushes. Other
// scripts in an article or a compatibility page are outside this list.
function isFlightData(text) {
  const first = "(self.__next_f=self.__next_f||[]).push([0])";
  let source = text.trim().replace(/;$/, "");
  if (source === first) return true;
  if (source.startsWith(first + ";")) source = source.slice(first.length + 1);
  const prefix = "self.__next_f.push(";
  if (!source.startsWith(prefix) || !source.endsWith(")")) return false;
  try {
    const data = JSON.parse(source.slice(prefix.length, -1));
    return Array.isArray(data) && [0, 1, 2, 3].includes(data[0]);
  } catch {
    return false;
  }
}

// Turbopack's bootstrap names change with the website build. Accept the
// single, fixed shape emitted for every prerendered route in that build.
function runtimeHash(text) {
  const prefix = '(globalThis["TURBOPACK"] || (globalThis["TURBOPACK"] = [])).push(';
  const error = new Error("Review the website runtime before Desktop assembly");
  if (!text.startsWith(prefix) || !text.endsWith(");")) throw error;
  const payload = JSON.parse(text.slice(prefix.length, -2));
  const { otherChunks, runtimeModuleIds } = payload;
  if (!Array.isArray(otherChunks) || !otherChunks.length ||
      !otherChunks.every((name) => typeof name === "string" && /^static\/chunks\/[\w-]+\.js$/.test(name)) ||
      !Array.isArray(runtimeModuleIds) || runtimeModuleIds.length !== 1 ||
      !Number.isSafeInteger(runtimeModuleIds[0]) || runtimeModuleIds[0] < 0 ||
      prefix + JSON.stringify({ otherChunks, runtimeModuleIds }) + ");" !== text) throw error;
  return hash(text);
}

// React's timing and streaming helpers in this release. Check the exact
// source at assembly and include a hash only on pages that use that helper.
const streamHelpers = new Set([
  "'sha256-7mu4H06fwDCjmnxxr/xNHyuQC6pLTHr4M2E4jXw5WZs='",
  "'sha256-QAlSewaQLi/NPCznjAZSyvQ72heD0VdxmNDDkZeCxgc='",
]);

// The separately built API site sets its theme before hydration. Some of
// its streamed pages also contain a second React completion marker.
const docsTheme = "'sha256-fiCnvjFGO51pH+NX+M8ZPHehgAdeQMUG14r1uhqUwyk='";
const docsCompletion = "'sha256-p7GE78bbMHDrE4IWzpiMSttAsTpUu7wwi5/wvnH54Os='";

function scripts(document, docs = false) {
  const head = [];
  const flight = new Set();
  let runtime;
  function visit(node, inHead) {
    if (node.tagName === "script") {
      const attrs = Object.fromEntries(node.attrs.map(({ name, value }) => [name, value]));
      if (Object.hasOwn(attrs, "src") || attrs.type) return;
      const text = node.childNodes.map((child) => child.value).join("");
      if (attrs.id === "_R_") {
        if (runtime) throw new Error("Duplicate website runtime");
        runtime = runtimeHash(text);
      } else if (text.startsWith("requestAnimationFrame(function(){$RT=") || text.startsWith("$RB=[];")) {
        const digest = hash(text);
        if (!streamHelpers.has(digest)) throw new Error("Review the website streaming helpers");
        flight.add(digest);
      } else if (isFlightData(text)) flight.add(hash(text));
      else if (docs && text) {
        const digest = hash(text);
        if (digest !== docsTheme && digest !== docsCompletion) {
          throw new Error("Review the API documentation inline scripts");
        }
        flight.add(digest);
      } else if (inHead && text) head.push({ id: attrs.id || "", text });
      return;
    }
    for (const child of node.childNodes || []) visit(child, inHead || node.tagName === "head");
  }
  visit(document, false);
  return { head, runtime, flight: [...flight] };
}

function addDocsRoutes(routes, docsAliases, apiDir, parse) {
  let bootstrap;
  for (const file of fs.readdirSync(apiDir, { recursive: true })) {
    const segments = file.split(path.sep);
    if (!file.endsWith(".html") || segments.at(-1) === "404.html" ||
        segments.some((name) => name.startsWith("_"))) continue;
    const page = scripts(parse(fs.readFileSync(path.join(apiDir, file), "utf8")), true);
    bootstrap ??= page.runtime;
    if (!page.runtime || bootstrap !== page.runtime || !page.flight.length) {
      throw new Error("Review the API documentation runtime");
    }
    const name = segments.join("/");
    const route = name === "index.html" ? "/tools/api" : "/tools/api/" + name.slice(0, -5);
    routes[route] = [...page.flight, page.runtime];
    docsAliases["/tools/api/" + name] = route;
  }
  if (!routes["/tools/api"]) throw new Error("Missing API documentation index");
}

// Presigned uploads go directly from the webview to object storage. Pin
// the API's destinations at assembly time. The signed PUT authorizes one
// object. The browser policy restricts the origin and path independently.
const uploadPrefixes = {
  media: ["/drops/", "/waves/", "/distribution/production/"],
  ingest: ["/prod/drop-media-ingest/drops/", "/prod/wave-media-ingest/waves/"],
  attachments: ["/production/attachments/incoming/"],
  artwork: ["/originals/"],
};

function uploadSources(origins) {
  if (origins === undefined) return [];
  if (!origins || typeof origins !== "object" || Array.isArray(origins) ||
      Object.keys(origins).length !== Object.keys(uploadPrefixes).length) {
    throw new Error("Expected the four Desktop upload origins");
  }
  const bucketOrigin = /^https:\/\/[a-z0-9][a-z0-9-]{1,61}[a-z0-9]\.s3\.[a-z]{2}-[a-z]+-\d\.amazonaws\.com$/;
  return Object.entries(uploadPrefixes).flatMap(([name, paths]) => {
    const origin = origins[name];
    if (!Object.hasOwn(origins, name) || typeof origin !== "string" || !bucketOrigin.test(origin)) {
      throw new Error("Invalid Desktop upload origin for " + name);
    }
    return paths.map((prefix) => origin + prefix);
  });
}

function connectionSources(runtime, uploadOrigins) {
  const sources = new Set([
    "'self'", "blob:", "http://ipc.localhost", "ipc://localhost",
    "https://d3lqz0a4bldqgf.cloudfront.net", "https://rpc.walletconnect.com",
    "https://rpc.walletconnect.org", "wss://relay.walletconnect.org",
    "wss://relay.walletconnect.com", "https://cloudflare-eth.com",
    "https://wave-peer.6529.io/v1/view", "wss://wave-peer.6529.io/v1/relay",
    ...uploadSources(uploadOrigins),
  ]);
  for (const name of [
    "API_ENDPOINT", "BASE_ENDPOINT", "WS_ENDPOINT", "ALLOWLIST_API_ENDPOINT",
    "NEXT_PUBLIC_CHAIN_GATEWAY_URL", "MEDIA_RESOLVER_ENDPOINT", "IPFS_GATEWAY_ENDPOINT",
    "NEXT_PUBLIC_CLOUDFRONT_DOMAIN", "ANNOUNCED_VERSION_ENDPOINT",
  ]) {
    if (!runtime[name]) continue;
    const url = new URL(runtime[name]);
    if (url.protocol !== (name === "WS_ENDPOINT" ? "wss:" : "https:") ||
        url.username || url.password || url.hostname.includes("*")) {
      throw new Error("Invalid Desktop connection origin for " + name);
    }
    sources.add(url.origin);
  }
  return [...sources];
}

// Assembly only. The website provides parse5. No script text from a live
// response, request or public upload enters the manifest.
function buildProfile(appDir, parse, runtime, site, apiDir, uploadOrigins) {
  if (!frameDirective(site)) {
    throw new Error("Review the website frame-src directive before Desktop assembly");
  }
  const routes = Object.create(null);
  let startup;
  let bootstrap;
  for (const file of fs.readdirSync(appDir, { recursive: true })) {
    if (!file.endsWith(".html")) continue;
    const route = "/" + file.slice(0, -5).split(path.sep).join("/");
    const page = scripts(parse(fs.readFileSync(path.join(appDir, file), "utf8")));
    if (route === "/about") startup = startupScripts(page.head);
    if (page.flight.length) {
      bootstrap ??= page.runtime;
      if (!page.runtime || bootstrap !== page.runtime) throw new Error("Inconsistent website runtime");
      routes[route === "/index" ? "/" : route] = [...page.flight, page.runtime];
    }
  }
  if (!startup || !routes["/about"]) throw new Error("Missing Desktop startup or prerendered page data");
  const docsAliases = Object.create(null);
  if (apiDir && fs.existsSync(apiDir)) addDocsRoutes(routes, docsAliases, apiDir, parse);
  if (!/(?:^|;)\s*script-src\s/i.test(site) || /(?:^|;)\s*script-src-(?:elem|attr)\s/i.test(site)) {
    throw new Error("Review the website script directives before Desktop assembly");
  }
  return { site, startup, routes, docsAliases, connect: connectionSources(runtime, uploadOrigins) };
}

function frameDirective(site) {
  return site.split(";").find((part) => /^\s*frame-src(?:\s|$)/i.test(part));
}

// Only the bundled site's explicit HTTPS providers can serve framed pages.
// The local HTTP origin also has native commands, so omit the site's 'self'.
function frameSources(site) {
  const allowed = (frameDirective(site) || "").trim().split(/\s+/).slice(1)
    .filter((source) => /^https:\/\//i.test(source));
  return allowed.length ? allowed.join(" ") : "'none'";
}

function forRequest(req, profile) {
  const nonce = "'nonce-" + randomBytes(18).toString("base64") + "'";
  // Next reads this request header when it generates dynamic framework scripts.
  req.headers["content-security-policy"] = "script-src 'self' " + nonce;
  const route = req.url.split("?", 1)[0].replace(/\/$/, "") || "/";
  return (value, status) => {
    const page = status === 404 ? "/_not-found" : status >= 500 ? "/_global-error" : route;
    const hashes = Object.hasOwn(profile.routes, page) ? profile.routes[page] : [];
    const sources = ["'self'", nonce, ...profile.startup, ...hashes];
    if (profile.site.includes("'wasm-unsafe-eval'")) sources.push("'wasm-unsafe-eval'");
    const policy = "script-src " + sources.join(" ") + "; script-src-attr 'none'; connect-src " +
      profile.connect.join(" ") + "; frame-src " + frameSources(profile.site) + ";";
    if (value === profile.site || (Array.isArray(value) && value.length === 1 && value[0] === profile.site)) {
      const rest = profile.site.split(";").filter((part) => !/^\s*(?:script-src|connect-src|frame-src)(?:\s|$)/i.test(part));
      return policy + " " + rest.join(";");
    }
    // Keep stricter route policies (including sandbox) in force alongside ours.
    return value === undefined ? policy : [value, policy].flat();
  };
}

module.exports = { buildProfile, forRequest, isStartupProfile };
