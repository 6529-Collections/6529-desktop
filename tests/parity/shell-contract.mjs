#!/usr/bin/env node
// Checks the running 6529 Desktop page against the website's bridge contract:
// every member declared in the website's `types/desktop-shell.ts` (the only
// way website code reaches the bridge, through `helpers/desktop-shell.ts`)
// must exist on the matching `window.*` object, and the website's own
// capability check must be true. The website's source is only read.
//
//   node tests/parity/shell-contract.mjs --web-src <website checkout> --cdp-port 9344 [--out <dir>]
//
// Exit code 1 if a required member is missing or the check is false.

import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { CdpSession, waitForPage } from "./cdp.mjs";

const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(name);
  return i === -1 ? fallback : args[i + 1];
};
const webSrc = opt("--web-src", null);
if (!webSrc) {
  console.error("usage: shell-contract.mjs --web-src <website checkout> [--cdp-port 9344] [--out <dir>]");
  process.exit(2);
}
const cdpPort = Number(opt("--cdp-port", "9344"));
const outDir = opt("--out", null);

// interface name in types/desktop-shell.ts -> window object
const OBJECTS = {
  DesktopShellApi: "api",
  DesktopNativeAuth: "nativeAuth",
  DesktopNotifications: "notifications",
  DesktopUpdater: "updater",
  DesktopStore: "store",
};

const source = readFileSync(join(webSrc, "types", "desktop-shell.ts"), "utf8");
const contract = {};
for (const [iface, objectName] of Object.entries(OBJECTS)) {
  const match = new RegExp(`export interface ${iface}\\b[^{]*\\{([\\s\\S]*?)\\n\\}`).exec(source);
  if (!match) throw new Error(`interface ${iface} not found in types/desktop-shell.ts`);
  const members = [];
  // Members sit at two spaces; deeper `readonly` lines are argument fields.
  for (const m of match[1].matchAll(/^ {2}readonly\s+([A-Za-z_]\w*)(\??):/gm)) {
    members.push({ name: m[1], optional: m[2] === "?" });
  }
  contract[objectName] = members;
}

const page = await waitForPage(cdpPort, "http://localhost:", 10_000);
const session = await CdpSession.connect(page.webSocketDebuggerUrl);
const live = await session.evaluate(`(() => {
  const out = {};
  for (const name of ${JSON.stringify(Object.values(OBJECTS))}) {
    const o = window[name];
    out[name] = o && typeof o === "object" && !Array.isArray(o)
      ? Object.fromEntries(Object.keys(o).map((k) => [k, typeof o[k]]))
      : null;
  }
  // helpers/desktop-shell.ts isDesktopShell(), verbatim logic.
  const fn = (o, m) => typeof o === "object" && o !== null && !Array.isArray(o) && typeof o[m] === "function";
  out.__isDesktopShell = fn(window.api, "openExternal") && fn(window.nativeAuth, "sessionLogin");
  out.__electronUserAgent = navigator.userAgent.includes("Electron");
  return out;
})()`);
session.close();

const rows = [];
for (const [objectName, members] of Object.entries(contract)) {
  for (const member of members) {
    const type = live[objectName]?.[member.name] ?? null;
    rows.push({ member: `${objectName}.${member.name}`, optional: member.optional, live: type });
  }
}
const missing = rows.filter((r) => r.live !== "function" && !r.optional);
const extra = [];
for (const [objectName, members] of Object.entries(contract)) {
  const declared = new Set(members.map((m) => m.name));
  for (const key of Object.keys(live[objectName] ?? {})) {
    if (!declared.has(key)) extra.push(`${objectName}.${key}`);
  }
}
const summary = {
  isDesktopShell: live.__isDesktopShell,
  electronUserAgent: live.__electronUserAgent,
  declared: rows.length,
  present: rows.filter((r) => r.live === "function").length,
  missing: missing.map((r) => r.member),
  optionalMissing: rows.filter((r) => r.live !== "function" && r.optional).map((r) => r.member),
  extraOnBridge: extra.length,
};
console.log(JSON.stringify(summary, null, 2));
if (outDir) {
  writeFileSync(join(outDir, "shell-contract.json"), JSON.stringify({ summary, rows, extra }, null, 2));
}
process.exit(missing.length === 0 && live.__isDesktopShell ? 0 : 1);
