// Unit test for the bridge's host-event plumbing (bridge-js/21-*.js
// hostChannel) and the deep-link release gate (bridge-js/30-deeplinks.js):
// navigationReady() must not ask the host to release queued deep links while
// a host subscription failed, because nobody would receive them.
//   node --test tests/bridge/host-channel.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const read = (file) =>
  readFileSync(new URL(`../../src-tauri/bridge-js/${file}`, import.meta.url), "utf8");
// The files the gate depends on, in build order (build_support/bridge_script.rs
// wraps each in its own try block inside one function).
const FILES = ["00-core.js", "21-api-info-external.js", "22-nav.js", "30-deeplinks.js"];

/**
 * A page with the bridge loaded over a fake Tauri IPC. `failListen(event)`
 * decides whether `plugin:event|listen` fails for that event (per call).
 */
function loadBridge({ failListen = () => false } = {}) {
  const invoked = [];
  const handlers = new Map(); // callback id -> fn
  const listeners = new Map(); // event -> [callback id]
  const errors = [];
  let nextId = 1;
  const window = {
    api: undefined,
    navigation: undefined,
    history: { length: 1, state: null, pushState() {}, replaceState() {}, back() {}, forward() {} },
    location: { href: "http://localhost:1/", pathname: "/" },
    sessionStorage: { getItem: () => null, setItem() {} },
    addEventListener() {},
    __TAURI_INTERNALS__: {
      transformCallback(fn) {
        const id = nextId++;
        handlers.set(id, fn);
        return id;
      },
      invoke(cmd, args) {
        invoked.push(cmd === "plugin:event|listen" ? `listen:${args.event}` : cmd);
        if (cmd === "plugin:event|listen") {
          if (failListen(args.event)) {
            return Promise.reject(new Error(`listen ${args.event} refused`));
          }
          const list = listeners.get(args.event) || [];
          list.push(args.handler);
          listeners.set(args.event, list);
          return Promise.resolve(list.length);
        }
        return Promise.resolve(null);
      },
    },
  };
  const console = { error: (...a) => errors.push(a.join(" ")), warn() {}, log() {} };
  const body = FILES.map(
    (file) => `try {\n${read(file)}\n} catch (e) { console.error("bridge-js/${file} failed", e); }`,
  ).join("\n");
  // eslint-disable-next-line no-new-func
  new Function("window", "console", "navigator", "document", `"use strict";\n${body}`)(
    window,
    console,
    { platform: "Win32", userAgent: "test" },
    {},
  );
  const hostEmit = (event, payload) => {
    for (const id of listeners.get(event) || []) handlers.get(id)({ event, payload });
  };
  return { window, invoked, errors, hostEmit };
}

const tick = () => new Promise((r) => setTimeout(r, 0));

test("navigationReady releases links only after both host subscriptions exist", async () => {
  const { window, invoked, hostEmit } = loadBridge();
  const got = [];
  window.api.onNavigate((_event, path) => got.push(path));
  await window.api.navigationReady();
  assert.deepEqual(
    invoked.filter((c) => c !== "listen:wallet-connection" && c !== "listen:navigate"),
    ["deeplink_navigation_ready"],
  );
  assert.ok(invoked.indexOf("listen:navigate") < invoked.indexOf("deeplink_navigation_ready"));
  assert.ok(invoked.indexOf("listen:wallet-connection") < invoked.indexOf("deeplink_navigation_ready"));
  hostEmit("navigate", "/waves");
  assert.deepEqual(got, ["/waves"]);
});

test("a failed subscription keeps links queued; the next navigationReady retries", async () => {
  let refuse = true;
  const { window, invoked, errors, hostEmit } = loadBridge({
    failListen: (event) => event === "navigate" && refuse,
  });
  const got = [];
  window.api.onNavigate((_event, path) => got.push(path));
  await tick();
  await assert.rejects(window.api.navigationReady(), /listen navigate refused/);
  assert.ok(!invoked.includes("deeplink_navigation_ready"), "host not told to release links");
  assert.ok(errors.some((e) => e.includes("could not listen to navigate")), "logged");

  // The host can now register the listener: the next call subscribes and releases.
  refuse = false;
  await window.api.navigationReady();
  assert.equal(invoked.filter((c) => c === "deeplink_navigation_ready").length, 1);
  hostEmit("navigate", "/network/tdh");
  assert.deepEqual(got, ["/network/tdh"], "the listener added before the failure receives links");
});

test("on() does not leave an unhandled rejection when the subscription fails", async () => {
  const unhandled = [];
  const onUnhandled = (reason) => unhandled.push(reason);
  process.on("unhandledRejection", onUnhandled);
  try {
    const { window } = loadBridge({ failListen: () => true });
    window.api.onNotificationNavigate?.(() => {});
    window.api.onNavigate(() => {});
    window.api.onWalletConnection(() => {});
    await tick();
    await tick();
    assert.deepEqual(unhandled, []);
  } finally {
    process.off("unhandledRejection", onUnhandled);
  }
});
