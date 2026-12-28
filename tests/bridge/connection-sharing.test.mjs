import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

test("Desktop registers and grants only the current sharing commands", () => {
  for (const path of ["build.rs", "src/lib.rs", "permissions/bridge-auth.toml"]) {
    const text = readFileSync(new URL(`../../src-tauri/${path}`, import.meta.url), "utf8");
    const names = text.replaceAll("-", "_");
    assert.match(names, /native_auth_connection_share/, path);
    assert.match(names, /native_auth_redeem_connection_share/, path);
    assert.doesNotMatch(names, /native_auth_legacy_desktop_connection_share/, path);
  }
});

test("the compatibility method rejects locally and share codes still use the bridge", async () => {
  const source = ["02-page-locale.js", "10-native-auth.js"]
    .map((name) => readFileSync(new URL("../../src-tauri/bridge-js/" + name, import.meta.url), "utf8"))
    .join("\n");
  const window = {};
  const calls = [];
  new Function("window", "invoke", source)(window, async (command, args) => {
    calls.push([command, args.request]);
  });
  const auth = window.nativeAuth;
  await assert.rejects(auth.createLegacyDesktopConnectionShare({}), /Use a share code/);
  assert.deepEqual(calls, []);

  const create = { target_client_type: "desktop" };
  const redeem = { connection_share_code: "example" };
  await auth.createConnectionShare(create);
  await auth.redeemConnectionShare(redeem);
  assert.deepEqual(calls, [
    ["native_auth_connection_share", create],
    ["native_auth_redeem_connection_share", redeem],
  ]);
});
