#!/usr/bin/env node
// Starts and stops a private 6529 Desktop dev instance for the parity suite.
//
//   node tests/parity/app.mjs start --exe <desktop-6529 binary> --web <web-dist> --node <node binary> \
//        [--engine <c6529 binary>] [--cdp-port 9344] [--instance parity] [--log <file>] \
//        [--auth-store memory|os]
//   node tests/parity/app.mjs stop --pid <pid>
//
// `start` sets DESKTOP_INSTANCE (debug builds: own data dir, WebView2 profile,
// remembered port and single-instance lock, so it never hands off to another
// developer's instance), DESKTOP_REGISTER_SCHEME=0 (no registry change),
// DESKTOP_AUTH_STORE=memory and the WebView2 debug port, waits for the app page
// and prints {pid, origin}. `--auth-store os` keeps native-auth secrets in the OS
// credential store instead, so a signed-in session survives a restart (used by
// the signed-in parity mode; see docs/parity.md).
// `stop` closes only that process: WM_CLOSE to its "Tauri Window" (the normal
// exit path, which also stops the Node server), then a tree kill if it lingers.

import { execFileSync, spawn } from "node:child_process";
import { openSync } from "node:fs";
import { sleep, waitForPage } from "./cdp.mjs";

const [cmd, ...rest] = process.argv.slice(2);
const opt = (name, fallback = null) => {
  const i = rest.indexOf(name);
  return i === -1 ? fallback : rest[i + 1];
};

if (cmd === "start") {
  const exe = opt("--exe");
  const cdpPort = opt("--cdp-port", "9344");
  const authStore = opt("--auth-store", "memory");
  if (!exe || !opt("--web") || !["memory", "os"].includes(authStore)) usage();
  const env = {
    ...process.env,
    DESKTOP_WEB_DIR: opt("--web"),
    DESKTOP_INSTANCE: opt("--instance", "parity"),
    DESKTOP_REGISTER_SCHEME: "0",
    // Debug builds: keep native-auth secrets in memory by default, so test runs
    // leave nothing in the OS credential store (whose service is per instance).
    ...(authStore === "memory" ? { DESKTOP_AUTH_STORE: "memory" } : {}),
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${cdpPort}`,
  };
  if (authStore === "os") delete env.DESKTOP_AUTH_STORE;
  if (opt("--node")) env.DESKTOP_NODE = opt("--node");
  if (opt("--engine")) env.DESKTOP_ENGINE = opt("--engine");
  // --log <file> keeps the host's stderr (panics, debug host lines).
  const log = opt("--log") ? openSync(opt("--log"), "a") : "ignore";
  const child = spawn(exe, [], { env, detached: true, stdio: ["ignore", log, log] });
  child.unref();
  const page = await waitForPage(Number(cdpPort), "http://localhost:", 120_000);
  console.log(JSON.stringify({ pid: child.pid, origin: new URL(page.url).origin, cdpPort: Number(cdpPort) }));
} else if (cmd === "stop") {
  const pid = Number(opt("--pid"));
  if (!pid) usage();
  if (process.platform === "win32") {
    const ps = `
Add-Type @'
using System; using System.Text; using System.Runtime.InteropServices;
public static class ParityWin {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  public static int Close(uint target) {
    int n = 0;
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p);
      if (p == target) { var sb = new StringBuilder(64); GetClassName(h, sb, 64);
        if (sb.ToString() == "Tauri Window") { PostMessage(h, 0x0010, IntPtr.Zero, IntPtr.Zero); n++; } }
      return true; }, IntPtr.Zero);
    return n;
  }
}
'@
[ParityWin]::Close(${pid})`;
    const closed = execFileSync("powershell.exe", ["-NoProfile", "-Command", ps], { encoding: "utf8" }).trim();
    console.log(`WM_CLOSE sent to ${closed} window(s)`);
    for (let i = 0; i < 20 && alive(pid); i++) await sleep(500);
    if (alive(pid)) {
      execFileSync("taskkill", ["/PID", String(pid), "/T", "/F"], { stdio: "inherit" });
    }
  } else {
    process.kill(pid, "SIGTERM");
  }
  console.log(alive(pid) ? `process ${pid} still running` : `process ${pid} exited`);
} else {
  usage();
}

function alive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

function usage() {
  console.error("usage: app.mjs start --exe <bin> --web <web-dist> [--node <bin>] [--engine <bin>] [--cdp-port 9344] [--instance parity] [--auth-store memory|os] | stop --pid <pid>");
  process.exit(2);
}
