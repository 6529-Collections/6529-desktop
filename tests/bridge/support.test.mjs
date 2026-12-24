import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";

const source = (file) => readFileSync(new URL("../../src-tauri/" + file, import.meta.url), "utf8");

test("log cleanup only edits the excerpt the user pasted", () => {
  let redact;
  const excerpt = {value: "C:\\Users\\Example Name\\file /home/user/log\n0x" + "b".repeat(40) +
    "\nme@example.test https://example.test/path 127.0.0.1\nAuthorization: sample\nstartup failed", focus() {}};
  const elements = {excerpt, logs: {hidden: true}, detail: {textContent: "original"}, review: {}, redact: {addEventListener(_, fn) { redact = fn; }}};
  runInNewContext(source("frontend/error.js"), {
    window: {location: {search: "", hash: "#unrelated"}},
    document: {querySelector: () => ({}), getElementById: (id) => elements[id]},
  });
  assert.equal(elements.detail.textContent, "original");
  redact();
  assert.equal(elements.detail.textContent, "original");
  assert.equal(excerpt.value, "[home]\\file [home]/log\n[address or ID]\n[email] [URL] [IP]\n[private line]\nstartup failed");
});

test("failed notifications have at most 32 retries in flight and one retry per call", async () => {
  const pending = [];
  const calls = [];
  const window = {api: {}};
  runInNewContext(source("bridge-js/23-notifications.js"), {
    window, hostChannel: () => ({}), setTimeout: (fn) => pending.push(fn),
    invoke: async (_, args) => { calls.push(args.id); throw Error("busy"); },
    console: {warn() {}},
  });
  for (let id = 0; id < 40; id++) window.notifications.showNotification(id);
  await new Promise(setImmediate);
  assert.equal(pending.length, 32);
  for (const fn of pending.splice(0)) fn();
  await new Promise(setImmediate);
  assert.equal(pending.length, 0);
  assert.deepEqual(calls.slice(40), calls.slice(0, 32));
});
