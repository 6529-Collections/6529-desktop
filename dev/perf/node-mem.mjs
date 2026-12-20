// Node server memory after a page mix and 60 s idle, plus warm SSR timing.
//   node node-mem.mjs <node.exe> <web dir> <server.js> [node args...]
import { spawn, execFileSync } from "node:child_process";
const [nodeExe, webDir, serverJs, ...nodeArgs] = process.argv.slice(2);
const env = { SystemRoot: process.env.SystemRoot, TEMP: process.env.TEMP, NODE_ENV: "production",
  NEXT_TELEMETRY_DISABLED: "1", HOSTNAME: "127.0.0.1", PORT: "0", DESKTOP_WEB_BUNDLE_DIR: webDir };
const child = spawn(nodeExe, [...nodeArgs, serverJs], { cwd: webDir, env, stdio: ["pipe", "pipe", "pipe"] });
const port = await new Promise((res) => { let b = ""; child.stdout.on("data", (d) => { b += d; const m = b.match(/READY http:\/\/localhost:(\d+)/); if (m) res(m[1]); }); });
const mem = () => execFileSync("powershell", ["-NoProfile", "-Command", `$p = Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter "IDProcess=${child.pid}"; "$($p.WorkingSetPrivate) $($p.PrivateBytes)"`], { encoding: "utf8" }).trim().split(" ").map((x) => Math.round(Number(x) / 1048576));
const get = async (p) => { const t = performance.now(); const r = await fetch(`http://127.0.0.1:${port}${p}`); await r.text(); return Math.round(performance.now() - t); };
const pages = ["/", "/waves", "/waves/b38288e6-ca9d-45ce-8323-3dc5e094f04e", "/the-memes", "/network", "/museum/genesis", "/punk6529"];
const first = {}; for (const p of pages) first[p] = await get(p);
const warm = []; for (let i = 0; i < 5; i++) for (const p of pages) warm.push(await get(p));
const afterLoad = mem();
await new Promise((r) => setTimeout(r, 60000));
const idle = mem();
child.kill();
const sum = (a) => a.reduce((x, y) => x + y, 0);
console.log(JSON.stringify({ args: nodeArgs.join(" "), server: serverJs.split("/").pop(), firstTotalMs: sum(Object.values(first)), warmTotalMs: sum(warm), afterLoadPrivWs: afterLoad[0], idlePrivWs: idle[0], idleCommit: idle[1] }));
process.exit(0);
