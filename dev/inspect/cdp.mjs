// Evaluates JavaScript in 6529 Desktop's main window over the WebView2
// DevTools protocol. No dependencies (Node 22+ has a global WebSocket).
//
// Start the app with WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333, then:
//   node dev/inspect/cdp.mjs --targets
//   node dev/inspect/cdp.mjs "typeof window.api"
//   node dev/inspect/cdp.mjs "window.__TAURI_INTERNALS__.invoke('desktop_ping')"   (promises are awaited)
//   node dev/inspect/cdp.mjs --click "#ext"                    (element.click() from script)
//   node dev/inspect/cdp.mjs --user-click "#ext"               (a real mouse click at the element's
//                                                              centre: Input.dispatchMouseEvent)
//   node dev/inspect/cdp.mjs --raw Network.clearBrowserCache '{}'   (any protocol method)
// Options: --port <n> (default 9333, or env CDP_PORT), --url <prefix> (default http://localhost:)
const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(name);
  if (i === -1) return fallback;
  const [, value] = args.splice(i, 2);
  return value;
};
const flag = (name) => {
  const i = args.indexOf(name);
  if (i !== -1) args.splice(i, 1);
  return i !== -1;
};
const port = opt("--port", process.env.CDP_PORT || "9333");
const urlPrefix = opt("--url", "http://localhost:");
const click = opt("--click", null);
const userClick = opt("--user-click", null);
const raw = opt("--raw", null);
const listOnly = flag("--targets");

const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
if (listOnly) {
  console.log(JSON.stringify(targets.map(({ type, url, title }) => ({ type, url, title })), null, 2));
  process.exit(0);
}
const target = targets.find((t) => t.type === "page" && t.url.startsWith(urlPrefix));
if (!target) {
  console.error(`no page target with url ${urlPrefix}*; targets:`, targets.map((t) => t.url));
  process.exit(2);
}

const ws = new WebSocket(target.webSocketDebuggerUrl);
await new Promise((resolve, reject) => {
  ws.onopen = resolve;
  ws.onerror = reject;
});
let nextId = 1;
const pending = new Map();
ws.onmessage = (event) => {
  const msg = JSON.parse(event.data);
  const done = pending.get(msg.id);
  if (!done) return;
  pending.delete(msg.id);
  done(msg);
};
const call = (method, params = {}) =>
  new Promise((resolve) => {
    const id = nextId++;
    pending.set(id, resolve);
    ws.send(JSON.stringify({ id, method, params }));
  });
const fail = (detail) => {
  console.error(JSON.stringify(detail, null, 2));
  process.exit(1);
};
const evaluate = async (expression) => {
  const msg = await call("Runtime.evaluate", {
    expression,
    awaitPromise: true,
    returnByValue: true,
    userGesture: true,
  });
  const r = msg.result || {};
  if (msg.error || r.exceptionDetails) fail(msg.error || r.exceptionDetails);
  return r.result?.value ?? r.result?.description ?? null;
};

let value;
if (raw) {
  const msg = await call(raw, args.length ? JSON.parse(args.join(" ")) : {});
  if (msg.error) fail(msg.error);
  value = msg.result ?? null;
} else if (userClick) {
  const rect = await evaluate(`(() => {
    const el = document.querySelector(${JSON.stringify(userClick)});
    if (!el) throw new Error("no element");
    el.scrollIntoView({ block: "center", inline: "center" });
    const r = el.getBoundingClientRect();
    return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
  })()`);
  const base = { x: rect.x, y: rect.y, button: "left", clickCount: 1 };
  for (const type of ["mouseMoved", "mousePressed", "mouseReleased"]) {
    const msg = await call("Input.dispatchMouseEvent", { type, ...base, button: type === "mouseMoved" ? "none" : "left" });
    if (msg.error) fail(msg.error);
  }
  value = `user-clicked at ${Math.round(rect.x)},${Math.round(rect.y)}`;
} else {
  value = await evaluate(
    click
      ? `(() => { const el = document.querySelector(${JSON.stringify(click)}); if (!el) throw new Error("no element"); el.click(); return "clicked"; })()`
      : args.join(" "),
  );
}
ws.close();
console.log(JSON.stringify({ url: target.url, value }));
