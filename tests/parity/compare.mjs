#!/usr/bin/env node
// Classifies every desktop route against the website run and writes
// report.json and report.md next to the inputs.
//
//   node tests/parity/compare.mjs --out <dir>      (reads <dir>/desktop.json and <dir>/web.json)
//   node tests/parity/compare.mjs --out <dir> --signed-in
//        (reads <dir>/desktop-signed-in.json, writes report-signed-in.json / .md;
//         no website baseline: desktop-side failures only, see classifySignedInRoute)

import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { classifyRoute, classifySignedInRoute, normaliseError } from "./classify.mjs";

const args = process.argv.slice(2);
const i = args.indexOf("--out");
const dir = i === -1 ? null : args[i + 1];
if (!dir) {
  console.error("usage: compare.mjs --out <dir>");
  process.exit(2);
}
const signedIn = args.includes("--signed-in");
const suffix = signedIn ? "-signed-in" : "";
const desktop = JSON.parse(readFileSync(join(dir, `desktop${suffix}.json`), "utf8"));
const web = !signedIn && existsSync(join(dir, "web.json")) ? JSON.parse(readFileSync(join(dir, "web.json"), "utf8")) : { results: [] };
const webByPath = new Map(web.results.map((r) => [r.path, r]));

const rows = desktop.results.map((d) => {
  const w = d.web === false ? null : (webByPath.get(d.path) ?? null);
  const { status, reasons } = signedIn ? classifySignedInRoute(d) : classifyRoute(d, w);
  return { path: d.path, area: d.area, template: d.template, status, reasons, d, w };
});

const counts = { PASS: 0, EXPECTED: 0, DRIFT: 0, BROKEN: 0 };
for (const r of rows) counts[r.status] += 1;

// Aggregate failures across routes (desktop side) to rank problems by reach.
const agg = (pick) => {
  const m = new Map();
  for (const r of rows) {
    for (const key of new Set(pick(r))) {
      if (!m.has(key)) m.set(key, []);
      m.get(key).push(r.path);
    }
  }
  return [...m.entries()].map(([key, paths]) => ({ key, routes: paths.length, paths })).sort((a, b) => b.routes - a.routes);
};
const webConsole = (r) => new Set((r.w?.consoleErrors ?? []).map((e) => normaliseError(e.text)));
const webFailHosts = (r) => new Set((r.w?.failedRequests ?? []).map((f) => `${f.host} ${f.reason}`));
const aggregates = {
  brokenReasons: agg((r) => r.reasons.filter((x) => x.level === "BROKEN").map((x) => x.text.replace(/\d+ app asset/, "N app asset"))),
  driftReasons: agg((r) => r.reasons.filter((x) => x.level === "DRIFT").map((x) => x.text.split(" vs ")[0].replace(/"[^"]*"/g, '"…"'))),
  pageErrors: agg((r) => (r.d.pageErrors ?? []).map((e) => normaliseError(e.text))),
  consoleErrorsDesktopOnly: agg((r) => (r.d.consoleErrors ?? []).map((e) => normaliseError(e.text)).filter((t) => !webConsole(r).has(t))),
  failedRequestsDesktopOnly: agg((r) => (r.d.failedRequests ?? []).map((f) => `${f.host} ${f.reason}`).filter((k) => !webFailHosts(r).has(k))),
  failedRequestsBoth: agg((r) => (r.d.failedRequests ?? []).map((f) => `${f.host} ${f.reason}`).filter((k) => webFailHosts(r).has(k))),
  bridge: agg((r) => (r.d.bridgeErrors ?? []).map((b) => `${b.kind} ${b.member ?? normaliseError(b.message)}`)),
  routeHandlers: agg((r) => r.d.routeHandlerCalls ?? []),
};

const report = {
  generatedAt: new Date().toISOString(),
  desktop: desktop.env,
  web: web.env ?? null,
  counts,
  routes: rows.map(({ path, area, template, status, reasons, d, w }) => ({
    path,
    area,
    template,
    status,
    reasons,
    desktop: summary(d),
    web: w ? summary(w) : null,
  })),
  aggregates,
};
writeFileSync(join(dir, `report${suffix}.json`), JSON.stringify(report, null, 2));

const md = [];
md.push(signedIn ? `# Parity report (signed in)` : `# Parity report`, "");
md.push(`Desktop: ${desktop.env.base} (${desktop.env.startedAt}). Website: ${web.env?.base ?? "not run"}.`, "");
md.push(`Routes: ${rows.length}. PASS ${counts.PASS}, EXPECTED ${counts.EXPECTED}, DRIFT ${counts.DRIFT}, BROKEN ${counts.BROKEN}.`, "");
md.push("| Route | Status | Desktop (status, text, console/page/failed) | Website | Reasons |", "| --- | --- | --- | --- | --- |");
for (const r of rows) {
  const ds = `${r.d.documentStatus ?? "-"}, ${r.d.textLength ?? "-"}, ${r.d.consoleErrors?.length ?? 0}/${r.d.pageErrors?.length ?? 0}/${r.d.failedRequests?.length ?? 0}`;
  const ws = r.w ? `${r.w.documentStatus ?? "-"}, ${r.w.textLength ?? "-"}, ${r.w.consoleErrors?.length ?? 0}/${r.w.pageErrors?.length ?? 0}/${r.w.failedRequests?.length ?? 0}` : "n/a";
  const why = r.reasons.filter((x) => x.text !== "desktop title bar").map((x) => `${x.level}: ${x.text}`).join("; ").replaceAll("|", "\\|");
  md.push(`| \`${r.path}\` | ${r.status} | ${ds} | ${ws} | ${why.slice(0, 400)} |`);
}
for (const [name, list] of Object.entries(aggregates)) {
  md.push("", `## ${name}`, "");
  if (!list.length) md.push("(none)");
  for (const a of list.slice(0, 25)) md.push(`- ${a.routes} route(s): ${a.key.replaceAll("|", "\\|")}`);
}
writeFileSync(join(dir, `report${suffix}.md`), md.join("\n") + "\n");
console.log(`routes ${rows.length}: ${JSON.stringify(counts)}; wrote report${suffix}.json and report${suffix}.md in ${dir}`);

function summary(r) {
  return {
    documentStatus: r.documentStatus,
    redirects: r.redirects,
    title: r.title,
    textLength: r.textLength,
    h1: r.h1,
    landmarks: r.landmarks,
    errorBoundary: r.errorBoundary,
    consoleErrors: r.consoleErrors?.length ?? 0,
    pageErrors: r.pageErrors?.length ?? 0,
    failedByHost: r.failedByHost,
    bridgeErrors: r.bridgeErrors?.length ?? 0,
    localRequests: r.localRequests,
    routeHandlerCalls: r.routeHandlerCalls,
    documentHeaders: r.documentHeaders,
    screenshot: r.screenshot?.file ?? null,
  };
}
