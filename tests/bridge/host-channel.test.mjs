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
const FILES = ["00-core.js", "01-link-text.js", "02-page-locale.js", "21-api-info-external.js", "22-nav.js", "30-deeplinks.js"];

/**
 * A page with the bridge loaded over a fake Tauri IPC. `failListen(event)`
 * decides whether `plugin:event|listen` fails for that event (per call).
 */
function loadBridge({ failListen = () => false, document = {} } = {}) {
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
    document,
  );
  const hostEmit = (event, payload) => {
    for (const id of listeners.get(event) || []) handlers.get(id)({ event, payload });
  };
  return { window, invoked, errors, hostEmit };
}

const tick = () => new Promise((r) => setTimeout(r, 0));

test("external links share one temporary notice and do not retry automatically", async () => {
  const notices = [];
  const document = {
    body: { appendChild(node) { notices.push(node); } },
    createElement() {
      return {
        style: {},
        setAttribute(key, value) { this[key] = value; },
        remove() { notices.splice(notices.indexOf(this), 1); },
      };
    },
  };
  const { window } = loadBridge({ document });
  const calls = [];
  const timers = [];
  window.setTimeout = (fn, ms) => timers.push({ fn, ms });
  window.__TAURI_INTERNALS__.invoke = (command, args) => {
    assert.equal(command, "app_open_external");
    calls.push(args.browser);
    return calls.length <= 3 ? Promise.resolve() : Promise.reject("external-open-limit");
  };
  const url = "https://example.org/about";
  assert.equal(window.api.openExternal(url), undefined);
  window.api.openExternalChrome(url);
  window.api.openExternalFirefox(url);
  await tick();
  assert.equal(notices.length, 0);
  window.api.openExternalBrave(url);
  window.api.openExternal(url);
  await tick();
  assert.deepEqual(calls, [null, "chrome", "firefox", "brave", null]);
  assert.equal(notices.length, 1);
  assert.equal(notices[0].role, "status");
  assert.equal(notices[0].lang, "en");
  assert.equal(notices[0].dir, "ltr");
  assert.ok(!notices[0].textContent);
  assert.equal(timers.length, 1);
  assert.ok(timers[0].ms > 0);
  timers.shift().fn();
  assert.equal(notices[0].textContent, "Too many links at once. Wait five seconds and try again.");
  assert.equal(timers.length, 1);
  assert.equal(timers[0].ms, 5000);
  const notice = notices[0];
  timers.shift().fn();
  assert.equal(notice.textContent, "");
  assert.equal(notices.length, 0);
  assert.equal(calls.length, 5);

  document.documentElement = { lang: "he-IL" };
  window.api.openExternal(url);
  await tick();
  timers.shift().fn();
  assert.equal(notices[0].lang, "he-IL");
  assert.equal(notices[0].dir, "rtl");
  assert.match(notices[0].textContent, /[א-ת]/u);
  timers.shift().fn();
  assert.equal(notices.length, 0);
});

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
