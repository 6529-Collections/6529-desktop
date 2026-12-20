// Waits until 6529 Desktop's main window shows the real website over the
// WebView2 DevTools port, then prints one JSON line: time to content, page
// title, text length, whether the bridge is present and what
// window.api.getEngineStatus() returns; with an expected version also the
// native identity and window.updater.getState(). No dependencies (Node 22+).
//
//   node wait-content.mjs <port> <start epoch ms> [timeout s] [expected version]
const [port = "9355", startArg, timeoutArg = "120", expectedVersion] = process.argv.slice(2);
const start = Number(startArg || Date.now());
const deadline = Date.now() + Number(timeoutArg) * 1000;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function evaluate(wsUrl, expression) {
  const ws = new WebSocket(wsUrl);
  await new Promise((resolve, reject) => {
    ws.onopen = resolve;
    ws.onerror = () => reject(new Error("websocket error"));
  });
  try {
    const reply = new Promise((resolve) => {
      ws.onmessage = (m) => {
        const msg = JSON.parse(m.data);
        if (msg.id === 1) resolve(msg);
      };
    });
    ws.send(JSON.stringify({
      id: 1,
      method: "Runtime.evaluate",
      params: { expression, awaitPromise: true, returnByValue: true },
    }));
    const msg = await reply;
    return msg.result?.result?.value;
  } finally {
    ws.close();
  }
}

// Scope the heading to the pinned website's home hero, and check source text
// independently of presentation. Update this text when the website pin changes.
// Desktop draws the version with CSS ::after, outside body.innerText.
const probe = `(() => {
  const heading = document.querySelector('[data-home-section="Introduction"] h1')?.textContent?.replace(/\\s+/g, " ").trim();
  const hostVersion = getComputedStyle(document.documentElement).getPropertyValue("--desktop-app-version").trim();
  return {
  url: location.href,
  title: document.title,
  text: (document.body && document.body.innerText || "").length,
  api: typeof window.api,
  heading,
  hostVersion,
  home: heading === "A peer-to-peer protocol for network organizations",
  version: hostVersion === ${JSON.stringify(JSON.stringify(expectedVersion || ""))},
}; })()`;

let last = null;
while (Date.now() < deadline) {
  try {
    const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
    const page = targets.find((t) => t.type === "page" && t.url.startsWith("http://localhost:"));
    if (page) {
      const state = await evaluate(page.webSocketDebuggerUrl, probe);
      last = state;
      if (state && state.title && state.text > 200 && state.api === "object"
          && (!expectedVersion || (state.home && state.version))) {
        const contentMs = Date.now() - start;
        const app = await evaluate(page.webSocketDebuggerUrl, "window.api.getInfo()");
        if (expectedVersion && (app?.app_version !== expectedVersion || app.environment !== "production" || app.scheme !== "core6529")) {
          last = { ...state, app };
          await sleep(200);
          continue;
        }
        const engine = await evaluate(
          page.webSocketDebuggerUrl,
          "window.api.getEngineStatus().then((s) => JSON.stringify(s))",
        );
        const engineState = JSON.parse(engine);
        if (expectedVersion && (!engineState.available || !engineState.running)) {
          last = { ...state, engine: engineState };
          await sleep(200);
          continue;
        }
        // Automatic updates (docs/updates.md, section 9): a signed production
        // build installs its own updates and reports an update state for its
        // own version from start, with both switches on in a fresh profile.
        let updates;
        if (expectedVersion) {
          updates = JSON.parse(await evaluate(
            page.webSocketDebuggerUrl,
            "window.updater.getState().then((s) => JSON.stringify(s))",
          ));
          if (app.supportsInAppUpdates !== true || !updates || !/^U([1-9]|1[0-4])$/.test(updates.id)
              || updates.running !== expectedVersion || updates.check !== true || updates.auto !== true) {
            last = { ...state, app, engine: engineState, updates };
            await sleep(200);
            continue;
          }
        }
        console.log(JSON.stringify({ contentMs, ...state, app, engine: engineState, updates }));
        process.exit(0);
      }
    }
  } catch {
    // not up yet
  }
  await sleep(200);
}
console.log(JSON.stringify({ timeout: true, last }));
process.exit(1);
