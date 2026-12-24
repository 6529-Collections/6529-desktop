import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const script = readFileSync(new URL("../../src-tauri/src/window_chrome/window-chrome.js", import.meta.url), "utf8");

// Model the observed mutations, including writes of an unchanged attribute.
// Bound the microtask queue so a parser-starving regression fails promptly.
function start(platform, optedIn, url = "http://localhost:6529/") {
  const attributes = new Map();
  const pending = new Set();
  const observers = new Set();
  const commands = [];
  function mutate(attribute) {
    for (const observer of observers) {
      if (!attribute || observer.options.attributeFilter?.includes(attribute)) pending.add(observer);
    }
  }
  class MutationObserver {
    constructor(callback) { this.callback = callback; }
    observe(_, options) { this.options = options; observers.add(this); }
    disconnect() { observers.delete(this); pending.delete(this); }
  }
  const document = {
    body: null,
    documentElement: {
      getAttribute: (key) => attributes.get(key),
      setAttribute(key, value) { attributes.set(key, value); mutate(key); },
      appendChild() { mutate(); },
    },
    createElement: () => ({
      setAttribute() {},
      get textContent() { return this.text; },
      set textContent(value) { this.text = value; mutate(); },
    }),
    querySelector: () => optedIn,
    addEventListener() {},
  };
  const window = {
    location: new URL(url),
    __TAURI_INTERNALS__: { async invoke(command) { commands.push(command); } },
    addEventListener() {},
  };
  window.top = window.self = window;
  const native = { platform, style: "native", insets: {}, height: 0 };
  const overlay = platform === "linux" ? native : { ...native, style: "overlay", height: 40 };
  vm.runInNewContext(script, {
    window, document, MutationObserver,
    __STATES__: { native, overlay }, __INITIAL_MODE__: "native", __FORK_SHIM__: false, __APP_VERSION__: "test",
  });
  function flush() {
    mutate();
    for (let turn = 0; pending.size; turn++) {
      assert.ok(turn < 10, "window chrome must stop scheduling its own mutations");
      const batch = [...pending];
      pending.clear();
      for (const observer of batch) observer.callback();
    }
  }
  return {
    attributes, commands, flush,
    parseBody() { document.body = {}; flush(); },
    optIn() { optedIn = true; flush(); },
  };
}

test("Linux stays native when the page requests an overlay at startup", () => {
  const app = start("linux", true);
  app.parseBody();
  app.flush();
  assert.equal(app.attributes.get("data-desktop-titlebar"), "native");
  assert.deepEqual(app.commands, ["window_chrome_page_ready"]);
});

test("fallback stylesheet settles while waiting for the body", () => {
  const app = start("macos", false);
  app.flush();
  assert.deepEqual(app.commands, []);
  app.parseBody();
  assert.equal(app.attributes.get("data-desktop-titlebar"), "native");
});

for (const platform of ["linux", "windows", "macos"]) {
  test(platform + " installs window chrome on the platform's built-in origin", () => {
    for (const [url, expected] of [
      ["http://tauri.localhost/index.html", platform === "windows"],
      ["http://tauri.localhost:80/error.html?port#detail", platform === "windows"],
      ["tauri://localhost/error.html", platform !== "windows"],
      ["http://tauri.localhost:4321/", false],
      ["https://tauri.localhost/", false],
      ["https://tauri.localhost:4321/", false],
      ["tauri://localhost:4321/", false],
      ["tauri://tauri.localhost/", false],
    ]) {
      const page = start(platform, false, url);
      page.parseBody();
      assert.equal(page.attributes.has("data-desktop-platform"), expected, url);
      assert.deepEqual(page.commands, [], url);
    }
  });

  test(platform + " handles late opt-in and restores a removed attribute once", () => {
    const app = start(platform, false);
    app.parseBody();
    app.attributes.clear();
    app.optIn();
    app.flush();
    const supported = platform !== "linux";
    assert.equal(app.attributes.get("data-desktop-titlebar"), supported ? "overlay" : "native");
    assert.deepEqual(app.commands, Array(supported ? 2 : 1).fill("window_chrome_page_ready"));
  });
}
