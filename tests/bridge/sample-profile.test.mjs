import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const page = readFileSync(new URL("../../dev/fake-web/bridge-selftest.html", import.meta.url), "utf8");
const script = page.split("<script>")[1].split("</script>")[0];

test("the bridge self-test reports a failed check before using a non-development profile", async () => {
  for (const marker of [undefined, "0", "__DEVELOPMENT_PROFILE__"]) {
    const result = {};
    const document = {
      documentElement: { dataset: { developmentProfile: marker } },
      createElement: () => ({ appendChild() {} }),
      getElementById: (id) => id === "selftest-result" ? result : { appendChild() {} },
    };
    const calls = [];
    const window = {};
    for (const name of ["api", "nativeAuth", "store", "desktopWallet"]) {
      Object.defineProperty(window, name, { get() { calls.push(name); } });
    }
    new Function("window", "document", "location", script)(window, document, { search: "" });
    const summary = await window.bridgeSelftest;
    assert.deepEqual(calls, []);
    assert.equal(summary.pass, 0);
    assert.equal(summary.fail, 1);
    assert.match(summary.results[0].name, /development profile/);
    assert.equal(result.textContent, "bridge selftest: " + JSON.stringify({
      pass: 0, fail: 1, failed: [summary.results[0].name],
    }));
  }
});
