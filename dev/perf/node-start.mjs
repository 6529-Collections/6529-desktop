// Times `node server.js` from spawn to the READY line and to the first
// home-page response, N times. Usage:
//   node node-start.mjs <node.exe> <web dir> <runs> [KEY=VALUE ...extra env]
import { spawn, execFileSync } from "node:child_process";
const [nodeExe, webDir, runsArg, ...extra] = process.argv.slice(2);
const runs = Number(runsArg || 5);
const env = { SystemRoot: process.env.SystemRoot, TEMP: process.env.TEMP, TMP: process.env.TMP,
  NODE_ENV: "production", NEXT_TELEMETRY_DISABLED: "1", HOSTNAME: "127.0.0.1", PORT: "0" };
for (const kv of extra) { const i = kv.indexOf("="); env[kv.slice(0, i)] = kv.slice(i + 1); }
const out = [];
for (let r = 0; r < runs; r++) {
  const t0 = performance.now();
  const child = spawn(nodeExe, [...(env.NODE_ARGS ? env.NODE_ARGS.split(" ") : []), env.SERVER_JS || `${webDir}/server.js`], { cwd: webDir, env, stdio: ["pipe", "pipe", "pipe"] });
  const port = await new Promise((resolve, reject) => {
    let buf = "";
    child.stdout.on("data", (d) => { buf += d; const m = buf.match(/READY http:\/\/localhost:(\d+)/); if (m) resolve(Number(m[1])); });
    child.on("exit", (c) => reject(new Error("exit " + c)));
  });
  const ready = performance.now() - t0;
  const r1 = await fetch(`http://127.0.0.1:${port}/`); await r1.text();
  const home = performance.now() - t0;
  const t2 = performance.now(); const r2 = await fetch(`http://127.0.0.1:${port}/`); await r2.text();
  const home2 = performance.now() - t2;
  const t3 = performance.now(); const r3 = await fetch(`http://127.0.0.1:${port}/waves`); await r3.text();
  const waves = performance.now() - t3;
  await new Promise((r) => setTimeout(r, 5000));
  const mem = execFileSync("powershell", ["-NoProfile", "-Command",
    `$p = Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter "IDProcess=${child.pid}"; "$($p.WorkingSetPrivate) $($p.WorkingSet) $($p.PrivateBytes)"`], { encoding: "utf8" }).trim().split(" ").map((x) => Math.round(Number(x) / 1048576));
  child.kill();
  await new Promise((r) => child.on("exit", r));
  out.push({ ready: Math.round(ready), firstHome: Math.round(home), secondHome: Math.round(home2), firstWaves: Math.round(waves), status: r1.status, privWsMiB: mem[0], wsMiB: mem[1], commitMiB: mem[2], encoding: r1.headers.get('content-encoding') });
}
console.log(JSON.stringify(out));
const med = (k) => { const v = out.map((o) => o[k]).sort((a, b) => a - b); return v[Math.floor(v.length / 2)]; };
console.log(JSON.stringify({ medianReady: med("ready"), medianFirstHome: med("firstHome"), medianSecondHome: med("secondHome"), medianFirstWaves: med("firstWaves"), medianPrivWsMiB: med("privWsMiB"), medianCommitMiB: med("commitMiB") }));
