#!/usr/bin/env node
// Compares three bridge surfaces:
//   1. what the renderer source calls (window.<obj>.<member> call sites),
//   2. what Electron's preload exposes (contextBridge.exposeInMainWorld),
//   3. what 6529 Desktop defines in the running page (over CDP).
// A member the renderer calls that 6529 Desktop lacks is a bridge bug.
//
//   node tests/parity/bridge-surface.mjs --core <6529-core checkout> --cdp-port 9344 [--out <dir>]
//
// The core checkout is only read.

import { readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";
import { CdpSession, waitForPage } from "./cdp.mjs";
import { preloadSurface } from "./classify.mjs";
import { BRIDGE_NAMES } from "./probe.mjs";

const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(name);
  return i === -1 ? fallback : args[i + 1];
};
const core = opt("--core", null);
if (!core) {
  console.error("usage: bridge-surface.mjs --core <6529-core checkout> [--cdp-port 9344] [--out <dir>]");
  process.exit(2);
}
const cdpPort = Number(opt("--cdp-port", "9344"));
const outDir = opt("--out", null);

// ---- 1. renderer call sites ----
const CALL_RE = new RegExp(`window\\??\\.(${BRIDGE_NAMES.join("|")})\\??\\.([A-Za-z_]\\w*)`, "g");
const used = new Map(); // "obj.member" -> Set(files)
for (const file of walk(join(core, "renderer"))) {
  const text = readFileSync(file, "utf8");
  for (const m of text.matchAll(CALL_RE)) {
    const key = `${m[1]}.${m[2]}`;
    if (!used.has(key)) used.set(key, new Set());
    used.get(key).add(relative(join(core, "renderer"), file).replaceAll("\\", "/"));
  }
}

// ---- 2. Electron preload ----
const preload = preloadSurface(readFileSync(join(core, "electron-src", "preload.ts"), "utf8"));

// ---- 3. live 6529 Desktop page ----
const page = await waitForPage(cdpPort, "http://localhost:", 10_000);
const session = await CdpSession.connect(page.webSocketDebuggerUrl);
const live = await session.evaluate(`(() => {
  const out = {};
  for (const name of ${JSON.stringify(BRIDGE_NAMES)}) {
    const o = window[name];
    out[name] = o && typeof o === "object" ? Object.fromEntries(Object.keys(o).map((k) => [k, typeof o[k]])) : null;
  }
  return out;
})()`);
session.close();

// ---- report ----
const rows = [];
const keys = new Set([...used.keys(), ...Object.entries(preload).flatMap(([o, ms]) => ms.map((m) => `${o}.${m}`))]);
for (const key of [...keys].sort()) {
  const [obj, member] = key.split(".");
  rows.push({
    member: key,
    rendererFiles: used.get(key)?.size ?? 0,
    electron: (preload[obj] ?? []).includes(member),
    desktop: live[obj]?.[member] ?? null,
  });
}
const missing = rows.filter((r) => r.rendererFiles > 0 && !r.desktop);
const electronOnly = rows.filter((r) => r.electron && !r.desktop && r.rendererFiles === 0);
const summary = {
  rendererMembers: rows.filter((r) => r.rendererFiles > 0).length,
  electronMembers: rows.filter((r) => r.electron).length,
  desktopMembers: Object.values(live).reduce((n, o) => n + (o ? Object.keys(o).length : 0), 0),
  missingInDesktop: missing.map((r) => ({ member: r.member, files: [...used.get(r.member)] })),
  electronOnlyUnused: electronOnly.map((r) => r.member),
};
console.log(JSON.stringify(summary, null, 2));
if (outDir) writeFileSync(join(outDir, "bridge-surface.json"), JSON.stringify({ summary, rows }, null, 2));
process.exitCode = missing.length ? 1 : 0;

function* walk(dir) {
  for (const name of readdirSync(dir)) {
    if (["node_modules", "out", "tests", "e2e", "__tests__", "__mocks__"].includes(name) || name.startsWith(".")) continue;
    const p = join(dir, name);
    const st = statSync(p);
    if (st.isDirectory()) yield* walk(p);
    else if (/\.(ts|tsx|js|jsx|mjs)$/.test(name) && !/\.(test|spec)\.[jt]sx?$/.test(name)) yield p;
  }
}
