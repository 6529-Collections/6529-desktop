// One measured launch of a desktop app (6529 Desktop or the Electron 6529 Core).
//   node measure.mjs <config.json> <label>
// Config: { exe, args:[], env:{}, debugPort, prefix, outDir, full, wavePath,
//           idleSettleS, cpuWindowS, waveWaitS }
// Writes <outDir>/<label>.json. Times are ms after the launch call (t0).
import { spawn, execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const here = path.dirname(new URL(import.meta.url).pathname).replace(/^\/(\w:)/, "$1");
const [cfgPath, label] = process.argv.slice(2);
const cfg = JSON.parse(fs.readFileSync(cfgPath, "utf8").replace(/^﻿/, ""));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const ps = (file, args) =>
  execFileSync("powershell", ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", path.join(here, file), ...args], {
    encoding: "utf8",
    maxBuffer: 64 << 20,
  });

// System-wide CPU use over 2 s, percent of all logical processors.
async function cpuQuiet() {
  const a = os.cpus();
  await sleep(2000);
  const b = os.cpus();
  let idle = 0, total = 0;
  b.forEach((c, i) => {
    for (const k of Object.keys(c.times)) total += c.times[k] - a[i].times[k];
    idle += c.times.idle - a[i].times.idle;
  });
  return Math.round((1 - idle / total) * 1000) / 10;
}

class Cdp {
  static async open(url) {
    const c = new Cdp();
    c.ws = new WebSocket(url);
    c.id = 1;
    c.pending = new Map();
    await new Promise((res, rej) => {
      c.ws.onopen = res;
      c.ws.onerror = () => rej(new Error("ws"));
    });
    c.ws.onmessage = (m) => {
      const msg = JSON.parse(m.data);
      if (msg.id && c.pending.has(msg.id)) {
        c.pending.get(msg.id)(msg);
        c.pending.delete(msg.id);
      }
    };
    c.ws.onclose = () => {
      c.closed = true;
      for (const r of c.pending.values()) r({ error: "closed" });
    };
    return c;
  }
  send(method, params = {}, timeout = 5000) {
    const id = this.id++;
    return new Promise((res) => {
      const t = setTimeout(() => {
        this.pending.delete(id);
        res({ error: "timeout" });
      }, timeout);
      this.pending.set(id, (m) => {
        clearTimeout(t);
        res(m);
      });
      try {
        this.ws.send(JSON.stringify({ id, method, params }));
      } catch {
        res({ error: "send" });
      }
    });
  }
  async eval(expression, timeout = 5000) {
    const m = await this.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, timeout);
    return m.result?.result?.value;
  }
  close() {
    try { this.ws.close(); } catch {}
  }
}

const appPage = (t) => t.type === "page" && /^http:\/\/(localhost|127\.0\.0\.1):\d+\//.test(t.url);
const PROBE = `(() => ({ url: location.href, title: document.title, ready: document.readyState,
  text: (document.body && document.body.innerText || "").length }))()`;
const usableNow = (s) => s && s.ready === "complete" && s.title && s.text > 1500;
const PAINT = `new Promise((resolve) => {
  const nav = performance.getEntriesByType("navigation")[0];
  const fcp = performance.getEntriesByName("first-contentful-paint")[0];
  const out = { origin: performance.timeOrigin, fcp: fcp ? fcp.startTime : null,
    dcl: nav ? nav.domContentLoadedEventEnd : null, load: nav ? nav.loadEventEnd : null, lcp: null,
    ttfb: nav ? nav.responseStart : null };
  try {
    new PerformanceObserver((l) => { const e = l.getEntries(); out.lcp = e[e.length - 1].startTime; })
      .observe({ type: "largest-contentful-paint", buffered: true });
  } catch {}
  setTimeout(() => resolve(out), 300);
})`;

async function pageTarget() {
  const list = await (await fetch(`http://127.0.0.1:${cfg.debugPort}/json/list`)).json();
  return list.find(appPage) || null;
}

async function main() {
  fs.mkdirSync(cfg.outDir, { recursive: true });
  const result = { label, exe: cfg.exe, startedAt: new Date().toISOString() };
  result.systemCpuBefore = await cpuQuiet();
  const winOut = path.join(cfg.outDir, `${label}.windows.tsv`);
  for (const f of [winOut, `${winOut}.ready`]) fs.rmSync(f, { force: true });
  const watcher = spawn("powershell", ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", path.join(here, "winwatch.ps1"),
    "-PathPrefix", cfg.prefix, "-Seconds", String(cfg.full ? 420 : 150), "-Out", winOut], { stdio: "ignore" });
  while (!fs.existsSync(`${winOut}.ready`)) await sleep(50);

  const t0 = Date.now();
  const child = spawn(cfg.exe, cfg.args || [], {
    env: { ...process.env, ...(cfg.env || {}) },
    detached: true,
    stdio: "ignore",
    cwd: path.dirname(cfg.exe),
  });
  child.unref();
  result.rootPid = child.pid;
  const rel = () => Date.now() - t0;

  // Debug port, page target, usable.
  let target = null;
  const deadline = t0 + 120_000;
  while (!target && Date.now() < deadline) {
    try {
      const list = await (await fetch(`http://127.0.0.1:${cfg.debugPort}/json/list`)).json();
      result.debugPortMs ??= rel();
      target = list.find(appPage) || null;
    } catch {}
    if (!target) await sleep(50);
  }
  if (!target) throw new Error("no app page target");
  result.pageTargetMs = rel();
  let cdp = await Cdp.open(target.webSocketDebuggerUrl);
  let state = null;
  while (Date.now() < deadline) {
    state = await cdp.eval(PROBE, 2000).catch(() => null);
    if (usableNow(state)) break;
    if (cdp.closed) {
      target = await pageTarget();
      if (target) cdp = await Cdp.open(target.webSocketDebuggerUrl);
    }
    await sleep(100);
  }
  result.usableMs = rel();
  result.usableState = state;
  const paint = await cdp.eval(PAINT);
  result.paint = paint;
  if (paint && paint.fcp != null) result.webFcpMs = Math.round(paint.origin + paint.fcp - t0);
  if (paint && paint.lcp != null) result.webLcpMs = Math.round(paint.origin + paint.lcp - t0);
  if (paint) result.navStartMs = Math.round(paint.origin - t0);

  if (cfg.full) {
    await sleep(cfg.idleSettleS * 1000);
    const a = JSON.parse(ps("sample.ps1", ["-RootPid", String(child.pid), "-PathPrefix", cfg.prefix]));
    result.sampleHome = a;
    await sleep(cfg.cpuWindowS * 1000);
    const b = JSON.parse(ps("sample.ps1", ["-RootPid", String(child.pid), "-PathPrefix", cfg.prefix]));
    result.sampleHome2 = b;
    const before = new Map(a.procs.map((p) => [p.pid, p.cpuMs]));
    let cpu = 0;
    for (const p of b.procs) cpu += p.cpuMs - (before.get(p.pid) ?? 0);
    result.idleCpuMs = cpu;
    result.idleCpuPctOfCore = Math.round((cpu / (b.t - a.t)) * 1000) / 10;
    if (cfg.wavePath) {
      await cdp.eval(`location.href = ${JSON.stringify(cfg.wavePath)}`).catch(() => null);
      await sleep(cfg.waveWaitS * 1000);
      const t = await pageTarget().catch(() => null);
      if (t) {
        const c2 = await Cdp.open(t.webSocketDebuggerUrl);
        result.waveState = await c2.eval(PROBE).catch(() => null);
        c2.close();
      }
      result.sampleWave = JSON.parse(ps("sample.ps1", ["-RootPid", String(child.pid), "-PathPrefix", cfg.prefix]));
    }
  }
  cdp.close();

  // Close like the user does (WM_CLOSE to the visible windows), then check.
  result.close = JSON.parse(ps("close.ps1", ["-RootPid", String(child.pid), "-PathPrefix", cfg.prefix, "-WaitMs", String(cfg.closeWaitMs || 20000)]));
  watcher.kill();
  await sleep(200);
  if (fs.existsSync(winOut)) {
    result.windows = fs.readFileSync(winOut, "utf8").trim().split(/\r?\n/).filter(Boolean).map((l) => {
      const [t, pid, cls, size, ...title] = l.split("\t");
      return { ms: Number(t) - t0, pid: Number(pid), cls, size, title: title.join("\t") };
    });
    result.firstWindowMs = result.windows[0]?.ms ?? null;
  }
  fs.writeFileSync(path.join(cfg.outDir, `${label}.json`), JSON.stringify(result, null, 1));
  const s = (x) => (x && x.procs ? Math.round(x.procs.reduce((n, p) => n + p.wsPrivate, 0) / 1048576) : null);
  console.log(JSON.stringify({ label, cpuBefore: result.systemCpuBefore, firstWindow: result.firstWindowMs,
    fcp: result.webFcpMs, usable: result.usableMs, homeMiB: s(result.sampleHome), waveMiB: s(result.sampleWave),
    idleCpu: result.idleCpuPctOfCore, procs: result.sampleHome?.procs.length, close: result.close }));
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
