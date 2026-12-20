import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

test("profile changes keep their order and a failed save does not block the next one", async () => {
  const source = readFileSync(new URL("../../src-tauri/bridge-js/10-native-auth.js", import.meta.url), "utf8");
  const window = {};
  const calls = [];
  let fail;
  new Function("window", "invoke", source)(window, (cmd, {state}) => {
    calls.push([cmd, state.name]);
    if (calls.length === 1) return new Promise((_, reject) => { fail = reject; });
    return Promise.resolve(state);
  });
  const state = { name: "first" };
  const first = window.nativeAuth.saveProfiles(state);
  state.name = "second";
  const next = window.nativeAuth.saveProfiles(state);
  const last = window.nativeAuth.restoreProfiles({ name: "last" });
  await Promise.resolve();
  assert.deepEqual(calls, [["native_auth_save_profiles", "first"]]);
  fail("cannot write");
  await assert.rejects(first, /cannot write/);
  await next;
  assert.deepEqual(await last, {name: "last"});
  assert.deepEqual(calls.slice(1), [
    ["native_auth_save_profiles", "second"], ["native_auth_restore_profiles", "last"],
  ]);
});
