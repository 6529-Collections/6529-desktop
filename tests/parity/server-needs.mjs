#!/usr/bin/env node
// Lists what in the web bundle needs the bundled Next.js server at run time:
// route handlers (app/**/route.ts), pages rendered per request (not
// prerendered), redirects/rewrites, and the proxy (middleware). Optionally
// joins the parity run to show which route handlers pages call while loading.
//
//   node tests/parity/server-needs.mjs --web <web-dist dir> [--out <parity run dir>]
//
// Either bundle layout: the fork's renderer/out/ or the website bundle's
// .next/ (detected from .next/required-server-files.json).

import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const args = process.argv.slice(2);
const opt = (name) => {
  const i = args.indexOf(name);
  return i === -1 ? null : args[i + 1];
};
const webDir = opt("--web");
const outDir = opt("--out");
if (!webDir) {
  console.error("usage: server-needs.mjs --web <web-dist dir> [--out <parity run dir>]");
  process.exit(2);
}
const next = existsSync(join(webDir, ".next", "required-server-files.json"))
  ? join(webDir, ".next")
  : join(webDir, "renderer", "out");
const read = (p) => JSON.parse(readFileSync(join(next, p), "utf8"));

const appPaths = read("server/app-paths-manifest.json"); // "/waves/[wave]/page" -> file
const prerender = read("prerender-manifest.json");
const routesManifest = read("routes-manifest.json");
const middleware = read("server/middleware-manifest.json");

const prerendered = new Set(Object.keys(prerender.routes));
const prerenderedDynamic = new Set(Object.keys(prerender.dynamicRoutes));

const pages = [];
const handlers = [];
for (const key of Object.keys(appPaths).sort()) {
  const route = key.replace(/\/(page|route)$/, "") || "/";
  const clean = route.replace(/\/\([^)]+\)/g, "") || "/";
  if (key.endsWith("/route")) {
    handlers.push({ route: clean, prerendered: prerendered.has(clean) });
  } else if (key.endsWith("/page")) {
    if (clean.startsWith("/_")) continue;
    const isStatic = prerendered.has(clean) || prerenderedDynamic.has(clean);
    pages.push({ route: clean, rendering: isStatic ? "prerendered" : "per-request" });
  }
}

let calledByPages = {};
if (outDir && existsSync(join(outDir, "desktop.json"))) {
  const desktop = JSON.parse(readFileSync(join(outDir, "desktop.json"), "utf8"));
  for (const r of desktop.results) {
    for (const h of r.routeHandlerCalls ?? []) (calledByPages[h] ??= []).push(r.path);
  }
}

const result = {
  pages: {
    total: pages.length,
    prerendered: pages.filter((p) => p.rendering === "prerendered").length,
    perRequest: pages.filter((p) => p.rendering === "per-request").map((p) => p.route),
  },
  routeHandlers: handlers.map((h) => ({ ...h, calledDuringParityRun: calledByPages[h.route]?.length ?? 0 })),
  routeHandlersCalledByPages: calledByPages,
  redirects: routesManifest.redirects.filter((r) => !r.internal).map((r) => ({ source: r.source, destination: r.destination, status: r.statusCode ?? (r.permanent ? 308 : 307) })),
  rewrites: routesManifest.rewrites,
  middleware: Object.keys(middleware.middleware ?? {}).length > 0 || existsSync(join(next, "server", "middleware.js")),
};
console.log(JSON.stringify({ ...result, pages: { ...result.pages, perRequest: result.pages.perRequest.length } }, null, 2));
if (outDir) writeFileSync(join(outDir, "server-needs.json"), JSON.stringify(result, null, 2));
