import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const page = readFileSync(new URL("../../dev/fake-web/deeplink-probe.html", import.meta.url), "utf8");
const script = page.match(/<script>([\s\S]*?)<\/script>/)[1];

function probe({ listen = () => Promise.resolve(), ready = () => Promise.resolve() } = {}) {
  const log = { textContent: "" };
  const result = { textContent: "" };
  const events = new Map();
  const api = {};
  let finish;
  const window = {
    __TAURI_INTERNALS__: {
      transformCallback: (callback) => callback,
      invoke(_, { event, handler }) {
        events.set(event, handler);
        return listen(event);
      },
    },
    api: {
      onWalletConnection(callback) { api.wallet = callback; },
      onNavigate(callback) { api.navigate = callback; },
      navigationReady: ready,
    },
  };
  vm.runInNewContext(script, {
    window,
    document: { getElementById: (id) => ({ log, "selftest-result": result })[id] },
    location: { search: "" },
    URLSearchParams,
    setTimeout(callback) { finish = callback; },
  });
  return {
    events, api, log,
    summary() {
      finish();
      assert.match(result.textContent, /^deeplink probe: /);
      return JSON.parse(result.textContent.slice("deeplink probe: ".length));
    },
  };
}

test("the probe reports channel order without payloads on either output", () => {
  const { events, api, log, summary } = probe();
  events.get("deep-link://new-url")({ payload: ["sample-link"] });
  api.wallet(null, { data: "sample-data" });
  api.navigate(null, "/sample-path");
  const channels = ["event:deep-link://new-url", "api.onWalletConnection", "api.onNavigate"];
  assert.equal(log.textContent, channels.join("\n") + "\n");
  assert.deepEqual(summary(), {
    received: channels.map((channel) => ({ channel, payload: "[redacted]" })),
    errors: [],
  });
});

test("the probe identifies failed steps without copying error details", async () => {
  const { log, summary } = probe({
    listen(event) {
      if (event === "navigate") throw new Error("sample setup details");
      if (event === "wallet-connection") return Promise.reject(new Error("sample listener details"));
      return Promise.resolve();
    },
    ready: () => Promise.reject(new Error("sample readiness details")),
  });
  await Promise.resolve();
  assert.equal(log.textContent, "");
  assert.deepEqual(summary(), {
    received: [],
    errors: ["listen failed for navigate", "listen failed for wallet-connection", "navigationReady failed"],
  });
});

test("the probe distinguishes a quiet run from a failed bridge", () => {
  assert.deepEqual(probe().summary(), { received: [], errors: [] });
  const { summary } = probe({ ready() { throw new Error("sample bridge details"); } });
  assert.deepEqual(summary(), { received: [], errors: ["bridge setup failed"] });
});
