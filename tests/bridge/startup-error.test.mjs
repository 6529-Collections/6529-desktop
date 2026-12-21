// Exercise the bundled error page without constructing a user webview.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const resource = (name) => readFileSync(new URL("../../src-tauri/frontend/" + name, import.meta.url), "utf8");
const page = resource("error.html");
const script = resource("error.js");

for (const portError of [true, false]) {
  test(portError ? "port recovery is the only instruction" : "other failures retain normal advice", () => {
    const detail = {};
    const details = { hidden: page.includes("<details hidden>") };
    const heading = { hidden: page.includes("<h1 hidden>") };
    const advice = { hidden: page.includes("<p hidden>") };
    assert.match(page, /<script src="error\.js" defer>/);
    const message = "A 6529 Desktop setting is missing, so it stopped to protect your chats.\n\nLogs: C:/100%";
    const document = {
      getElementById: (id) => id === "detail" ? detail : { addEventListener() {} },
      querySelector: (selector) => ({ "main h1": heading, "main p": advice, details })[selector],
    };
    const location = { hash: "#" + encodeURIComponent(message), search: portError ? "?port" : "" };
    vm.runInNewContext(script, { document, window: { location } });
    assert.equal(detail.textContent, message);
    assert.equal(heading.hidden, portError);
    assert.equal(advice.hidden, portError);
    assert.equal(details.hidden, portError);
  });
}
