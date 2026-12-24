// Exercise the bundled error page without constructing a user webview.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const resource = (name) => readFileSync(new URL("../../src-tauri/frontend/" + name, import.meta.url), "utf8");
const page = resource("error.html");
const script = resource("error.js");

function render(search, hash = "") {
  assert.match(page, /<script src="error\.js" defer>/);
  assert.match(page, /<h1>6529 Desktop could not start<\/h1>/);
  const detail = { hidden: page.includes('<p id="detail" hidden>'), textContent: "" };
  const logs = { hidden: page.includes('<section id="logs" hidden>') };
  const details = { hidden: page.includes("<details hidden>") };
  const heading = { hidden: page.includes("<h1 hidden>") };
  const advice = { hidden: page.includes("<p hidden>") };
  const excerpt = { value: "", focus() {} };
  const review = {};
  const redact = { addEventListener(event, handler) { this[event] = handler; } };
  const document = {
    getElementById: (id) => ({ detail, logs, excerpt, review, redact })[id],
    querySelector: (selector) => ({ "main h1": heading, "main p": advice, details })[selector],
  };
  vm.runInNewContext(script, { document, window: { location: { search, hash } } });
  return { detail, logs, details, heading, advice, excerpt, review, redact };
}

for (const [code, instruction] of [
  ["unreadable", "can't read its settings"],
  ["missing", "setting is missing"],
  ["invalid", "setting is damaged"],
  ["disk-full", "disk isn't full"],
  ["save", "write to the app data folder"],
  ["no-port", "No connection is free"],
  ["busy", "Another program is using"],
  ["reserved", "use its saved port"],
]) {
  test(code + " shows only the bundled recovery instruction", () => {
    const { detail, logs, heading, advice, details } = render("?" + code, "#Local%20diagnostic");
    assert.equal(detail.hidden, false);
    assert.ok(detail.textContent.includes(instruction));
    assert.equal(detail.textContent, render("?" + code).detail.textContent);
    assert.equal(heading.hidden, false);
    assert.equal(logs.hidden, code !== "busy");
    assert.equal(advice.hidden, true);
    assert.equal(details.hidden, true);
  });
}

test("unknown codes and old links show generic advice without diagnostic text", () => {
  for (const search of ["", "?port", "?unknown", "?save-extra"]) {
    const { detail, logs, heading, advice, details } = render(search, "#Local%20diagnostic%25");
    assert.equal(detail.hidden, true);
    assert.equal(detail.textContent, "");
    assert.equal(heading.hidden, false);
    assert.equal(advice.hidden, false);
    assert.equal(logs.hidden, false);
    assert.equal(details.hidden, false);
  }
});

test("generic advice keeps local excerpt review available", () => {
  const { excerpt, review, redact } = render("");
  assert.equal(excerpt.value, "");
  excerpt.value = "Startup stopped\nContact person@example.org";
  redact.click();
  assert.equal(excerpt.value, "Startup stopped\nContact [email]");
  assert.match(review.textContent, /before sharing/);
});
