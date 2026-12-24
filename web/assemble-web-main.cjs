#!/usr/bin/env node
// Assembles web-dist-main/ from a built website checkout (`next build` with the
// website's own next.config.ts, `output: "standalone"`): the same files the
// website's production deployment ships (.next/standalone + .next/static +
// public/, see its production-build-artifact workflow), with every symlink
// replaced by real files so the folder can be packaged into an installer, plus
// this repo's server.js.
//
// Usage: node assemble-web-main.cjs --web <website checkout> --out <dir>
//          [--ref <ref>] [--commit <sha>] [--merge-heads <sha,sha>]

"use strict";

const fs = require("node:fs");
const path = require("node:path");
const { requiredEnv } = require("./production-env.cjs");
const { builtTableHashes } = require("./wallet-tables.cjs");

function argValue(name, { optional = false } = {}) {
  const index = process.argv.indexOf(name);
  if (index === -1 || index + 1 >= process.argv.length) {
    if (optional) return null;
    throw new Error(`Missing ${name} <value>`);
  }
  return process.argv[index + 1];
}

const webSrc = path.resolve(argValue("--web"));
const output = path.resolve(argValue("--out"));
const buildSource = require("./build-source.cjs");
const ref = argValue("--ref", { optional: true });
let commit = argValue("--commit", { optional: true });
const mergeHeads = argValue("--merge-heads", { optional: true });
const webDir = __dirname;

// The longest path a shipped file may have inside the bundle. The installer
// keeps every installed path within 240 characters (installer-hooks.nsh):
// 240 - 1 - len("web\\") - 150 leaves 85 characters for the install folder.
const MAX_BUNDLE_PATH = Number(argValue("--max-path", { optional: true }) || 150);

// The website's serverExternalPackages that the server never loads: the
// wallet SDK (Reown AppKit) is imported only by client code that runs in
// effects; the server bundle reaches it only through lazily loaded chunks.
// They and every package only they depend on are left out of the bundle;
// checkExcludedExternalsAreLazy is the build-time guard, docs/web-main.md
// has the run-time proof.
const SERVER_EXTERNALS_NOT_LOADED = (argValue("--exclude-externals", { optional: true }) ??
  "@reown/appkit,@reown/appkit-adapter-wagmi")
  .split(",")
  .map((name) => name.trim())
  .filter(Boolean);

const nextDir = path.join(webSrc, ".next");
const standaloneDir = path.join(nextDir, "standalone");

function fail(message) {
  console.error(`[assemble-web-main] ${message}`);
  process.exit(1);
}

if (!fs.existsSync(path.join(standaloneDir, "server.js"))) {
  fail(`${standaloneDir}/server.js not found: run the website's next build first`);
}

// The website's 6529 Network table as the build recorded it
// (build-web-main.sh), which the release builds compare with the host's copy
// (wallet-tables.cjs). Refused when the build has no record, or the record
// belongs to another build or the checkout's table changed since: BUILD.json
// must name the table the bundle was built with. Checked before the output
// folder is touched, so a refused reassembly leaves an earlier bundle as it is.
let walletTables;
try {
  if (mergeHeads) fail("Commit the merged website before assembly");
  walletTables = builtTableHashes(webSrc);
  commit = buildSource.verify(webSrc, commit).website_commit;
} catch (error) {
  fail(error.message);
}

// Files the running server never reads: build traces, source maps, Next's
// incremental cache, and any env file (never shipped; the build must not
// have one, but a copy in the standalone tree would be a leak).
function isExcluded(relativePath, isDirectory) {
  const normalized = relativePath.split(path.sep).join("/");
  const base = path.basename(normalized);
  if (isDirectory) {
    return normalized === ".next/cache" || normalized === ".next/diagnostics";
  }
  return (
    base.endsWith(".map") ||
    base.endsWith(".nft.json") ||
    base === "trace" ||
    base === "trace-build" ||
    /^\.env(\..*)?$/.test(base)
  );
}

let copiedFiles = 0;
let copiedBytes = 0;
const skippedEnv = [];

// Copies a real file tree. Symlinks inside it are followed (dangling ones
// skipped); pnpm's links between packages are handled by placeNodeModules.
function copyTree(source, target, relativePath) {
  let stats;
  try {
    stats = fs.statSync(source);
  } catch (error) {
    if (error.code === "ENOENT") return; // dangling link, as CI's `find -xtype l -delete`
    throw error;
  }
  if (stats.isDirectory()) {
    if (isExcluded(relativePath, true)) return;
    fs.mkdirSync(target, { recursive: true });
    for (const entry of fs.readdirSync(source)) {
      copyTree(path.join(source, entry), path.join(target, entry), path.join(relativePath, entry));
    }
    return;
  }
  if (isExcluded(relativePath, false)) {
    if (/^\.env(\..*)?$/.test(path.basename(relativePath))) {
      skippedEnv.push(relativePath);
    }
    return;
  }
  fs.mkdirSync(path.dirname(target), { recursive: true });
  fs.copyFileSync(source, target);
  copiedFiles += 1;
  copiedBytes += stats.size;
}

// ─── node_modules without symlinks ──────────────────────────────────────────
//
// The standalone node_modules keeps pnpm's layout: real packages under
// node_modules/.pnpm/<id>/node_modules/<name>, joined by symlinks (top-level
// links, each package's dependency links next to it, the hoisted fallback
// links in .pnpm/node_modules, and Turbopack's external aliases in
// .next/node_modules/<name>-<hash>). An installer cannot carry symlinks, and
// copying every link target in place would duplicate packages and break
// resolution (Node resolves a copy from where it sits, not where it came
// from). So the packages are laid out again the way npm hoists them: one
// copy per place Node will look, nested only where two versions conflict.

const standaloneModules = path.join(standaloneDir, "node_modules");
const pnpmDir = path.join(standaloneModules, ".pnpm");

/** Real package directory for a path (following links), or null if dangling. */
function realPackageDir(linkPath) {
  try {
    return fs.realpathSync(linkPath);
  } catch (error) {
    if (error.code === "ENOENT") return null;
    throw error;
  }
}

/** Entries of a node_modules folder as [name, absolute path], scopes expanded. */
function moduleEntries(dir) {
  if (!fs.existsSync(dir)) return [];
  const result = [];
  for (const entry of fs.readdirSync(dir)) {
    if (entry === ".pnpm" || entry === ".bin" || entry.startsWith(".modules")) continue;
    const full = path.join(dir, entry);
    if (entry.startsWith("@") && !fs.lstatSync(full).isSymbolicLink()) {
      for (const scoped of fs.readdirSync(full)) {
        result.push([`${entry}/${scoped}`, path.join(full, scoped)]);
      }
    } else {
      result.push([entry, full]);
    }
  }
  return result;
}

/** pnpm instance (real dir) -> its own name and dependency links. */
const instanceCache = new Map();
function instanceOf(realDir) {
  if (instanceCache.has(realDir)) return instanceCache.get(realDir);
  const rel = path.relative(pnpmDir, realDir);
  const parts = rel.split(path.sep);
  const deps = new Map();
  let name = null;
  if (!rel.startsWith("..") && parts.length >= 3 && parts[1] === "node_modules") {
    name = parts.slice(2).join("/");
    const siblings = path.join(pnpmDir, parts[0], "node_modules");
    for (const [depName, depPath] of moduleEntries(siblings)) {
      if (depName === name) continue;
      const target = realPackageDir(depPath);
      if (target) deps.set(depName, target);
    }
  }
  const instance = { realDir, name, deps };
  instanceCache.set(realDir, instance);
  return instance;
}

// Placement: output node_modules path (relative to outDir) -> real dir.
const placements = new Map();
const queue = [];
let nestedPlacements = 0;
const wholeNativePackages = [];

function place(locRel, realDir) {
  placements.set(locRel, realDir);
  queue.push(locRel);
}

/** Ancestor node_modules folders Node searches from a package at locRel. */
// Node's own rule (Module._nodeModulePaths), on bundle-relative paths: every
// ancestor folder not itself named node_modules, nearest first, up to the
// bundle root.
function searchDirs(locRel) {
  const dirs = [];
  let current = path.normalize(locRel);
  for (;;) {
    if (path.basename(current) !== "node_modules") {
      dirs.push(path.join(current, "node_modules"));
    }
    if (current === "." || current === "") break;
    const parent = path.dirname(current);
    current = parent === current ? "." : parent;
  }
  return dirs;
}

// Where each placed package's dependencies resolve: location -> Map(name ->
// location of the package Node will load).
const resolutions = new Map();

function recordResolution(locRel, depName, depLoc) {
  if (!resolutions.has(locRel)) resolutions.set(locRel, new Map());
  resolutions.get(locRel).set(depName, depLoc);
}

// True when putting `depReal` at `dir/<depName>` changes nothing a package
// already placed resolves: no package that searches `dir` before the folder
// it now loads `depName` from may get a different version.
function isSafePlacement(dir, depName, depReal) {
  for (const [loc, deps] of resolutions) {
    const resolved = deps.get(depName);
    if (resolved === undefined || placements.get(resolved) === depReal) continue;
    const dirs = searchDirs(loc);
    const at = dirs.indexOf(dir);
    if (at === -1) continue; // outside this folder's scope
    // The folder it loads depName from: `<that folder>/<depName>`.
    const from = resolved.slice(0, resolved.length - path.join(...depName.split("/")).length - 1);
    if (dirs.indexOf(from) > at) return false;
  }
  return true;
}

function resolveDependency(locRel, depName, depReal) {
  const dirs = searchDirs(locRel); // nearest first
  let limit = dirs.length;
  for (let i = 0; i < dirs.length; i += 1) {
    const candidate = path.join(dirs[i], ...depName.split("/"));
    const existing = placements.get(candidate);
    if (existing === undefined) continue;
    if (existing === depReal) {
      recordResolution(locRel, depName, candidate); // already reachable
      return;
    }
    limit = i; // a different version sits here: place nearer than it
    break;
  }
  // The shallowest folder (fewest nesting levels, shortest paths) that the
  // dependent searches before any conflicting version and where the new copy
  // shadows nothing other packages already rely on. The dependent's own
  // node_modules is the last resort.
  let chosen = dirs[0];
  for (let i = limit - 1; i >= 0; i -= 1) {
    // Node also searches `<scope>/node_modules` (`node_modules/@s/node_modules`);
    // legal, but never put packages there.
    if (path.basename(path.dirname(dirs[i])).startsWith("@")) continue;
    if (isSafePlacement(dirs[i], depName, depReal)) {
      chosen = dirs[i];
      break;
    }
  }
  if (chosen !== "node_modules") nestedPlacements += 1;
  const target = path.join(chosen, ...depName.split("/"));
  place(target, depReal);
  recordResolution(locRel, depName, target);
}

/** Turbopack's alias for an external: `<package name>-<16 hex>`. */
const aliasPackageName = (alias) => alias.replace(/-[0-9a-f]{16}$/, "");
const isExcludedExternal = (name) => SERVER_EXTERNALS_NOT_LOADED.includes(name);
const excludedAliases = [];
const excludedPackages = new Set(); // real dirs left out

/** Every pnpm instance reachable from `roots` (real dirs) by declared deps. */
function closure(roots) {
  const seen = new Set();
  const stack = [...roots];
  while (stack.length > 0) {
    const real = stack.pop();
    if (seen.has(real)) continue;
    seen.add(real);
    for (const dep of instanceOf(real).deps.values()) stack.push(dep);
  }
  return seen;
}

function placeNodeModules() {
  const aliasDir = path.join(standaloneDir, ".next", "node_modules");
  const topLevel = moduleEntries(standaloneModules)
    .map(([name, full]) => ({ name, real: realPackageDir(full) }))
    .filter((e) => e.real);
  const aliases = moduleEntries(aliasDir)
    .map(([alias, full]) => ({ alias, real: realPackageDir(full) }))
    .filter((e) => e.real);
  // Left out: the never-loaded externals and what only they depend on.
  const isExcludedAlias = (e) => isExcludedExternal(aliasPackageName(e.alias));
  const keptRoots = [
    ...topLevel.filter((e) => !isExcludedExternal(e.name)).map((e) => e.real),
    ...aliases.filter((e) => !isExcludedAlias(e)).map((e) => e.real),
  ];
  const excludedRoots = [
    ...topLevel.filter((e) => isExcludedExternal(e.name)).map((e) => e.real),
    ...aliases.filter(isExcludedAlias).map((e) => e.real),
  ];
  const kept = closure(keptRoots);
  for (const real of closure(excludedRoots)) if (!kept.has(real)) excludedPackages.add(real);
  for (const e of aliases) if (isExcludedAlias(e)) excludedAliases.push(e.alias);

  // Roots: top-level links (declared dependencies), then Turbopack's
  // external aliases.
  // The app's own code (.next/server) resolves the top-level names from the
  // top-level node_modules; record that so no placement shadows them.
  const appCode = path.join(".next", "server");
  for (const { name, real } of topLevel) {
    if (isExcludedExternal(name) || excludedPackages.has(real)) continue;
    const loc = path.join("node_modules", ...name.split("/"));
    place(loc, real);
    recordResolution(appCode, name, loc);
  }
  for (const e of aliases) {
    if (isExcludedAlias(e)) continue;
    const loc = path.join(".next", "node_modules", ...e.alias.split("/"));
    place(loc, e.real);
    recordResolution(appCode, e.alias, loc);
  }
  const drain = () => {
    while (queue.length > 0) {
      const locRel = queue.shift();
      const instance = instanceOf(placements.get(locRel));
      for (const [depName, depReal] of instance.deps) {
        if (depReal === instance.realDir) continue;
        resolveDependency(locRel, depName, depReal);
      }
    }
  };
  drain();
  // pnpm's hoisted fallback (.pnpm/node_modules) serves undeclared imports;
  // give each name a top-level copy unless a version is already there.
  for (const [name, full] of moduleEntries(path.join(pnpmDir, "node_modules"))) {
    const locRel = path.join("node_modules", ...name.split("/"));
    if (placements.has(locRel)) continue;
    const real = realPackageDir(full);
    if (real && !excludedPackages.has(real)) place(locRel, real);
  }
  drain();
  verifyResolution();
  // Copy each placement's own files (its nested node_modules come from the
  // placements under it, never from the source).
  for (const [locRel, realDir] of placements) {
    copyPackage(realDir, path.join(outDir, locRel), locRel);
  }
}

// Replays Node's lookup on the final layout: every placed package must load
// each declared dependency from a copy of the same pnpm instance it was
// linked to, and the app code its top-level packages.
function verifyResolution() {
  const lookup = (loc, name) => {
    for (const dir of searchDirs(loc)) {
      const candidate = path.join(dir, ...name.split("/"));
      if (placements.has(candidate)) return placements.get(candidate);
    }
    return null;
  };
  const problems = [];
  for (const [loc, real] of placements) {
    const instance = instanceOf(real);
    for (const [depName, depReal] of instance.deps) {
      if (depReal === instance.realDir) continue;
      const got = lookup(loc, depName);
      if (got !== depReal) problems.push(`${loc} -> ${depName}: ${got ? path.relative(pnpmDir, got) : "missing"}`);
    }
  }
  for (const [name, loc] of resolutions.get(path.join(".next", "server")) || []) {
    if (lookup(path.join(".next", "server"), name) !== placements.get(loc)) problems.push(`app -> ${name}`);
  }
  if (problems.length > 0) {
    fail(`node_modules layout resolves ${problems.length} dependencies wrongly:\n  ${problems.slice(0, 20).join("\n  ")}`);
  }
}

function hasNativeAddon(dir) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === "node_modules") continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory() && hasNativeAddon(full)) return true;
    if (entry.isFile() && entry.name.endsWith(".node")) return true;
  }
  return false;
}

// Native addons the bundle may carry: sharp's platform package (Next's image
// optimiser and /api/og-metadata/image). packaging/sharp-platform.sh swaps it
// for another platform's and then refuses any other `.node` file.
const isSharpPlatformPackage = (relativePath) =>
  /(^|[\\/])node_modules[\\/]@img[\\/]sharp-[^\\/]+$/.test(relativePath);
// Optional native speed-ups whose callers fall back to JavaScript when the
// require fails (ws: `try { require('bufferutil') } catch {}`). They carry
// prebuilt addons for every platform, so they are left out.
const OPTIONAL_NATIVE_PACKAGES = new Set(["bufferutil", "utf-8-validate"]);
const omittedNativePackages = [];

function copyPackage(tracedSource, target, relativePath) {
  let source = tracedSource;
  if (hasNativeAddon(tracedSource)) {
    const name = relativePath.split(/[\\/]node_modules[\\/]|^node_modules[\\/]|^\.next[\\/]node_modules[\\/]/).pop();
    if (!isSharpPlatformPackage(relativePath)) {
      if (!OPTIONAL_NATIVE_PACKAGES.has(name.split(/[\\/]/).join("/"))) {
        fail(`${relativePath} contains a native addon; decide whether the bundle needs it (assemble-web-main.cjs)`);
      }
      omittedNativePackages.push(relativePath);
      return;
    }
    // The trace keeps the addon's `.node` file but not the libraries it loads
    // at run time (sharp's libvips DLLs sit next to it on Windows; the
    // website traces only the Linux/macOS libvips packages). Ship it whole,
    // from the installed copy.
    const installed = path.join(webSrc, "node_modules", ".pnpm", path.relative(pnpmDir, tracedSource));
    if (!path.relative(pnpmDir, tracedSource).startsWith("..") && fs.existsSync(installed)) {
      source = installed;
      wholeNativePackages.push(relativePath);
    }
  }
  fs.mkdirSync(target, { recursive: true });
  for (const entry of fs.readdirSync(source)) {
    if (entry === "node_modules") continue;
    copyTree(path.join(source, entry), path.join(target, entry), path.join(relativePath, entry));
  }
}

fs.mkdirSync(path.dirname(output), { recursive: true });
const outDir = fs.mkdtempSync(output + ".building-");
process.on("exit", () => {
  if (fs.existsSync(outDir)) fs.rmSync(outDir, {recursive: true, force: true});
});

// 1. The standalone server tree (.next/server, package.json, ...), then
//    node_modules laid out without symlinks.
for (const entry of fs.readdirSync(standaloneDir)) {
  if (entry === "node_modules") continue;
  if (entry === ".next") {
    for (const sub of fs.readdirSync(path.join(standaloneDir, ".next"))) {
      if (sub === "node_modules") continue;
      copyTree(path.join(standaloneDir, ".next", sub), path.join(outDir, ".next", sub), path.join(".next", sub));
    }
    continue;
  }
  copyTree(path.join(standaloneDir, entry), path.join(outDir, entry), entry);
}
placeNodeModules();
// Keep Next's generated entry for reference; server.js below replaces it.
fs.renameSync(path.join(outDir, "server.js"), path.join(outDir, "next-server.js"));

// 2. Browser assets and public files: the standalone server serves them from
//    these folders when they exist (production puts them on the CDN instead).
copyTree(path.join(nextDir, "static"), path.join(outDir, ".next", "static"), ".next/static");
copyTree(path.join(webSrc, "public"), path.join(outDir, "public"), "public");

// 3. Baked runtime files the website copies next to the standalone build.
for (const file of ["BUILD_ID", "PUBLIC_RUNTIME.json", "ASSETS_FROM_S3"]) {
  const source = path.join(nextDir, file);
  const target = path.join(outDir, ".next", file);
  if (fs.existsSync(source) && !fs.existsSync(target)) {
    fs.copyFileSync(source, target);
  }
}

// 4. Checks: the left-out externals are never loaded eagerly; no shipped path
//    is longer than MAX_BUNDLE_PATH (over-long optional segment-prefetch
//    files are dropped first); local assets, production backend, no secrets.

// Every route entry (.next/server/app/**/{page,route}.js, pages/*.js, the
// instrumentation and middleware entries) lists the chunks it loads eagerly
// with R.c("server/chunks/..."). A chunk that names a left-out external may
// only be loaded lazily (through a dynamic import), never by an entry.
function checkExcludedExternalsAreLazy() {
  if (excludedAliases.length === 0) return { referencing: [], entries: 0 };
  const serverDir = path.join(outDir, ".next", "server");
  const eager = new Set();
  let entries = 0;
  const jsFiles = [];
  const walk = (dir) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (entry.name.endsWith(".js")) jsFiles.push(full);
    }
  };
  walk(serverDir);
  const chunkRe = /R\.c\("server\/(chunks\/[^"]+)"\)/g;
  for (const file of jsFiles) {
    const rel = path.relative(serverDir, file).split(path.sep).join("/");
    if (rel.startsWith("chunks/")) continue;
    const text = fs.readFileSync(file, "utf8");
    let any = false;
    for (const m of text.matchAll(chunkRe)) {
      eager.add(m[1]);
      any = true;
    }
    if (any) entries += 1;
  }
  const referencing = [];
  for (const file of jsFiles) {
    const rel = path.relative(serverDir, file).split(path.sep).join("/");
    const text = fs.readFileSync(file, "utf8");
    if (!excludedAliases.some((alias) => text.includes(alias))) continue;
    referencing.push(rel);
    if (!rel.startsWith("chunks/") || eager.has(rel)) {
      fail(`${rel} loads a left-out server external (${excludedAliases.join(", ")}) eagerly; the server would need it`);
    }
  }
  if (entries === 0) fail("found no route entries in .next/server (R.c lists): the lazy-load guard cannot work");
  return { referencing, entries };
}
const lazyGuard = checkExcludedExternalsAreLazy();

// Next reads a prerendered page's segment-prefetch files
// (<route>.segments/<segment>.segment.rsc) best-effort: a missing one is
// treated as a segment without a prefetch (next/dist/server/lib/
// incremental-cache/file-system-cache.js). Their paths repeat the route, so
// long Museum slugs make them the longest files; only those over the limit
// are dropped. Anything else over the limit fails the build.
const droppedSegments = [];
const overLimit = [];
(function enforcePathLimit() {
  const walk = (dir, rel) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const childRel = rel ? `${rel}/${entry.name}` : entry.name;
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        walk(full, childRel);
        continue;
      }
      if (childRel.length <= MAX_BUNDLE_PATH) continue;
      if (/^\.next\/server\/app\/.*\.segments\/.*\.segment\.rsc$/.test(childRel)) {
        fs.rmSync(full);
        droppedSegments.push(childRel);
      } else {
        overLimit.push(childRel);
      }
    }
  };
  walk(outDir, "");
})();
if (overLimit.length > 0) {
  fail(
    `${overLimit.length} file(s) exceed the ${MAX_BUNDLE_PATH}-character bundle path limit:\n  ${overLimit
      .slice(0, 20)
      .map((p) => `${p.length} ${p}`)
      .join("\n  ")}`,
  );
}

const required = JSON.parse(
  fs.readFileSync(path.join(outDir, ".next", "required-server-files.json"), "utf8"),
);
if (required.config && required.config.assetPrefix) {
  fail(`assetPrefix is "${required.config.assetPrefix}": build with ASSETS_FROM_S3=false`);
}
const runtime = JSON.parse(
  fs.readFileSync(path.join(outDir, ".next", "PUBLIC_RUNTIME.json"), "utf8"),
);
for (const key of [
  "GIPHY_API_KEY",
  "SENTRY_DSN",
  "AWS_RUM_APP_ID",
  "NEXT_PUBLIC_MIXPANEL_TOKEN",
  "DEV_MODE_AUTH_JWT",
  "PORT",
]) {
  if (runtime[key]) fail(`PUBLIC_RUNTIME.json carries ${key}: rebuild without it`);
}
if (runtime.ASSETS_FROM_S3 === "true") fail("PUBLIC_RUNTIME.json has ASSETS_FROM_S3=true");
// The identity/waves move schedule and the 6529 Network chain settings
// (production-env.cjs REQUIRED_KEYS): without them the website stays in move
// phase "none" and calls 6529.io's closed routes. BUILD.json records them.
let networkMoveEnv;
try {
  networkMoveEnv = requiredEnv(runtime, "PUBLIC_RUNTIME.json");
} catch (error) {
  fail(`${error.message}: build with web/build-web-main.sh (it reads them from the website's production workflow)`);
}
if (skippedEnv.length > 0) {
  fail(`the standalone tree contains env files (${skippedEnv.join(", ")}); the build read local env files`);
}

// The site-wide CSP must allow Tauri's IPC origins: the website adds them
// only when built with DESKTOP_APP_BUILD=true (config/securityHeaders.ts),
// and Desktop keeps those origins in its local policy. Without them every
// bridge call logs CSP violations and falls back to postMessage.
const DESKTOP_IPC_CSP_SOURCES = ["http://ipc.localhost", "ipc://localhost"];
const siteCsp = (() => {
  const manifest = JSON.parse(
    fs.readFileSync(path.join(outDir, ".next", "routes-manifest.json"), "utf8"),
  );
  for (const rule of manifest.headers || []) {
    if (rule.source !== "/:path*") continue;
    for (const header of rule.headers || []) {
      if (String(header.key).toLowerCase() === "content-security-policy") return header.value;
    }
  }
  return null;
})();
if (!siteCsp) fail("routes-manifest.json has no site-wide (/:path*) Content-Security-Policy");
{
  const connectSrc = ((/(?:^|;)\s*connect-src([^;]*)/i.exec(siteCsp) || [])[1] || "")
    .trim()
    .split(/\s+/);
  const missing = DESKTOP_IPC_CSP_SOURCES.filter((source) => !connectSrc.includes(source));
  if (missing.length > 0) {
    fail(`the site CSP's connect-src lacks ${missing.join(" ")}: build the website with DESKTOP_APP_BUILD=true`);
  }
}

// Compute hashes before the bundle digest so the profile travels with the
// exact web build. Only the assembly step needs the website's HTML parser.
const requireFromSite = require("node:module").createRequire(path.join(webSrc, "package.json"));
const { buildProfile } = require("./desktop-csp.cjs");
const originsFile = argValue("--upload-origins", { optional: true });
const desktopCsp = buildProfile(
  path.join(outDir, ".next", "server", "app"),
  requireFromSite("parse5").parse,
  runtime,
  siteCsp,
  path.join(outDir, "public", "tools", "api"),
  originsFile === null ? undefined : JSON.parse(fs.readFileSync(originsFile, "utf8")),
);
fs.writeFileSync(path.join(outDir, "desktop-csp.json"), JSON.stringify(desktopCsp) + "\n");
fs.copyFileSync(path.join(webDir, "desktop-csp.cjs"), path.join(outDir, "desktop-csp.cjs"));

// 5. The host-facing pieces: server.js, the native-auth endpoint file the
//    host reads (src-tauri/src/bridge/auth/api.rs), and build provenance.
fs.copyFileSync(path.join(webDir, "server.js"), path.join(outDir, "server.js"));
fs.mkdirSync(path.join(outDir, "main", "config"), { recursive: true });
fs.writeFileSync(
  path.join(outDir, "main", "config", "__PUBLIC_RUNTIME.json"),
  `${JSON.stringify({ API_ENDPOINT: runtime.API_ENDPOINT, BASE_ENDPOINT: runtime.BASE_ENDPOINT, WS_ENDPOINT: runtime.WS_ENDPOINT })}\n`,
);
const buildId = fs.readFileSync(path.join(outDir, ".next", "BUILD_ID"), "utf8").trim();
const nextVersion = JSON.parse(
  fs.readFileSync(path.join(outDir, "node_modules", "next", "package.json"), "utf8"),
).version;
fs.writeFileSync(
  path.join(outDir, "BUILD.json"),
  `${JSON.stringify(
    {
      source: "website",
      website_repository: "6529-Collections/6529seize-frontend",
      website_ref: ref,
      website_commit: commit,
      website_clean: true,
      wallet_fixtures: buildSource.verify(webSrc, commit).fixtures,
      website_tree_sha256: buildSource.treeHash(outDir),
      website_uncommitted_merges: mergeHeads ? mergeHeads.split(",") : [],
      next_build_id: buildId,
      next_version: nextVersion,
      layout: "standalone",
      max_path: MAX_BUNDLE_PATH,
      excluded_server_externals: SERVER_EXTERNALS_NOT_LOADED,
      excluded_packages: excludedPackages.size,
      dropped_segment_prefetch_files: droppedSegments,
      api_endpoint: runtime.API_ENDPOINT,
      network_move_env: networkMoveEnv,
      wallet_tables: walletTables,
      desktop_ipc_csp: true,
      built_at: new Date().toISOString(),
    },
    null,
    2,
  )}\n`,
);

buildSource.promote(outDir, output);
console.log(
  `[assemble-web-main] ${copiedFiles} files, ${(copiedBytes / 1024 / 1024).toFixed(1)} MB, ${placements.size} packages placed (${nestedPlacements} nested; whole native packages: ${wholeNativePackages.join(", ") || "none"}; optional native packages left out: ${omittedNativePackages.join(", ") || "none"}; never-loaded server externals left out: ${SERVER_EXTERNALS_NOT_LOADED.join(", ") || "none"} (${excludedPackages.size} packages; named only by ${lazyGuard.referencing.length} lazily loaded chunk(s), checked against ${lazyGuard.entries} route entries); segment-prefetch files over ${MAX_BUNDLE_PATH} characters dropped: ${droppedSegments.length}) -> ${output}`,
);
