import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import source from "./build-source.cjs";

function sandbox(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "desktop-source-"));
  t.after(() => fs.rmSync(dir, {recursive:true, force:true}));
  return dir;
}

test("a partial assembly never replaces the last good output", (t) => {
  const root = sandbox(t);
  const output = path.join(root, "output");
  const staging = path.join(root, "staging");
  fs.mkdirSync(output);
  fs.writeFileSync(path.join(output, "first"), "good");
  const before = source.treeHash(output);
  assert.throws(() => source.promote(staging, output));
  assert.equal(source.treeHash(output), before);
  fs.mkdirSync(staging);
  fs.writeFileSync(path.join(staging, "second"), "new");
  source.promote(staging, output);
  assert.deepEqual(fs.readdirSync(output), ["second"]);
});

test("a build record cannot follow a new website commit or dirty checkout", (t) => {
  const root = sandbox(t);
  const git = (...args) => execFileSync("git", ["-C", root, ...args], {stdio:"pipe"});
  git("init", "-q");
  const commit = () => git("-c", "user.name=Test", "-c", "user.email=test@example.org", "commit", "-q", "--allow-empty", "-m", "fixture");
  fs.mkdirSync(path.join(root, ".next"));
  fs.writeFileSync(path.join(root, ".gitignore"), ".next/\n");
  git("add", ".gitignore");
  commit();
  const initial = source.revision(root);
  fs.writeFileSync(path.join(root, ".next/desktop-source.json"), JSON.stringify({website_commit:initial, next_build_id:"a"}));
  fs.writeFileSync(path.join(root, ".next/BUILD_ID"), "b");
  assert.throws(() => source.verify(root, initial), /differs/);
  commit();
  assert.throws(() => source.verify(root, source.revision(root)), /differs/);
  fs.writeFileSync(path.join(root, "untracked"), "changed");
  assert.throws(() => source.revision(root), /clean checkout/);
});

test("assembly can use the recorded commit but still checks the checkout", (t) => {
  const root = sandbox(t);
  const git = (...args) => execFileSync("git", ["-C", root, ...args], {stdio:"pipe"});
  git("init", "-q");
  fs.mkdirSync(path.join(root, ".next"));
  fs.writeFileSync(path.join(root, ".gitignore"), ".next/\n");
  fs.writeFileSync(path.join(root, ".next/BUILD_ID"), "build-1");
  for (const [group, names] of Object.entries({
    network: ["network", "network-vectors"],
    "safe-tx": ["safetx", "safetx-vectors"],
    transactions: ["tx-rules", "transactions"],
  })) {
    const dir = path.join(root, "__tests__/fixtures/desktop-wallet-" + group);
    fs.mkdirSync(dir, {recursive: true});
    for (const name of names) {
      const file = "website-" + name + ".json";
      const fixture = JSON.parse(fs.readFileSync(new URL("../src-tauri/src/bridge/wallet/testdata/" + file, import.meta.url)));
      const data = name === "transactions" ? fixture.vectors : name === "tx-rules" ? {canonical:fixture} : fixture;
      fs.writeFileSync(path.join(dir, file), JSON.stringify(data));
    }
  }
  git("add", ".");
  const commit = () => git("-c", "user.name=Test", "-c", "user.email=test@example.org", "commit", "-q", "--allow-empty", "-m", "fixture");
  commit();
  const initial = source.revision(root);
  source.record(root, initial);
  assert.equal(source.verify(root, null).website_commit, initial);
  assert.throws(() => source.verify(root, "0".repeat(40)), /differs/);
  commit();
  assert.throws(() => source.verify(root, null), /differs/);
});

test("the release rejects missing wallet fixtures and another website checkout", (t) => {
  const root = sandbox(t);
  fs.writeFileSync(path.join(root, "BUILD.json"), "{}");
  assert.throws(() => source.checkBundle(root), /source pin/);
  assert.throws(() => source.checkFixtures(root), /website-network/);
});

test("packaging needs the current Desktop server, policy module and assembled profile", (t) => {
  const root = sandbox(t);
  for (const file of ["server.js", "desktop-csp.cjs"]) {
    fs.copyFileSync(new URL("./" + file, import.meta.url), path.join(root, file));
  }
  const file = path.join(root, "desktop-csp.json");
  assert.throws(() => source.checkDesktopPolicy(root), /desktop-csp.json/);
  fs.writeFileSync(file, "{}");
  assert.throws(() => source.checkDesktopPolicy(root), /script policy/);
  const startup = Array(8).fill("hash");
  const write = () => fs.writeFileSync(file, JSON.stringify({
    startup, routes: { "/about": ["data"] }, connect: ["'self'"], site: "script-src 'self'",
  }));
  write();
  assert.throws(() => source.checkDesktopPolicy(root), /script policy/);
  startup[6] = "'sha256-8xy7VEvRHcVJpgA9I6+tD0o2pAXAnYfY/jy/+/5VpDc='";
  startup.pop();
  write();
  assert.throws(() => source.checkDesktopPolicy(root), /script policy/);
  startup.push("hash");
  write();
  source.checkDesktopPolicy(root);
  fs.writeFileSync(path.join(root, "server.js"), "previous server");
  assert.throws(() => source.checkDesktopPolicy(root), /Reassemble/);
});

test("the zip contents must match the recorded digest before platform changes", (t) => {
  const root = sandbox(t);
  const pin = JSON.parse(fs.readFileSync(new URL("./SOURCE.json", import.meta.url)));
  fs.mkdirSync(path.join(root, ".next"));
  fs.writeFileSync(path.join(root, ".next/BUILD_ID"), "id");
  fs.writeFileSync(path.join(root, "BUILD.json"), JSON.stringify({
    ...pin, next_build_id: "id", website_clean: true,
    website_tree_sha256: source.treeHash(root), website_uncommitted_merges: [],
  }));
  assert.throws(() => source.checkBundle(root, true), /fixture/);
  fs.writeFileSync(path.join(root, "server.js"), "changed");
  assert.throws(() => source.checkBundle(root, true), /contents changed/);
});
