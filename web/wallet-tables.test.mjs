// Tests for web/wallet-tables.cjs: the bundled website's 6529 Network table
// against the host's copy, as the release builds check it.
//
//   node --test web/wallet-tables.test.mjs

import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { spawnSync } from "node:child_process";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.dirname(here);
const cli = path.join(here, "wallet-tables.cjs");
const require = createRequire(import.meta.url);
const { TABLES, BUILD_RECORD, tableHash, websiteTableHashes, writeBuildRecord, builtTableHashes, tableProblems } =
  require(cli);

const NETWORK = TABLES.find((table) => table.name === "website-network.json");
const TABLE_TEXT = '{\n  "sha256": "aa",\n  "canonical": { "v": 1 }\n}\n';
const sha256 = (text) => createHash("sha256").update(text, "utf8").digest("hex");

/** A temporary folder laid out like a website checkout and a host checkout. */
function fixture(t, { websiteText = TABLE_TEXT, hostText = TABLE_TEXT } = {}) {
  const dir = mkdtempSync(path.join(tmpdir(), "wallet-tables-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const website = path.join(dir, "website");
  const host = path.join(dir, "host");
  for (const [root, file, text] of [
    [website, NETWORK.website, websiteText],
    [host, NETWORK.host, hostText],
  ]) {
    if (text === null) continue;
    mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
    writeFileSync(path.join(root, file), text);
  }
  return { dir, website, host };
}

const runCheck = (buildJson, root) =>
  spawnSync(process.execPath, [cli, "check", buildJson, root], { encoding: "utf8" });

test("the network table is the one the host keeps and the website exports", () => {
  assert.equal(NETWORK.host, "src-tauri/src/bridge/wallet/testdata/website-network.json");
  assert.equal(NETWORK.website, "__tests__/fixtures/desktop-wallet-network/website-network.json");
  // The host's own copy exists and is hashed like any file of LF text.
  const own = path.join(repoRoot, NETWORK.host);
  assert.equal(tableHash(own), sha256(readFileSync(own, "utf8").replace(/\r\n/g, "\n")));
});

test("a table's hash is its file's SHA-256, CRLF read as LF", (t) => {
  const { website, host } = fixture(t, { hostText: TABLE_TEXT.replace(/\n/g, "\r\n") });
  assert.equal(tableHash(path.join(website, NETWORK.website)), sha256(TABLE_TEXT));
  assert.equal(tableHash(path.join(host, NETWORK.host)), sha256(TABLE_TEXT));
});

test("the assembler records the website checkout's table, and needs one", (t) => {
  const { website } = fixture(t);
  assert.deepEqual(websiteTableHashes(website), { "website-network.json": sha256(TABLE_TEXT) });
  const empty = fixture(t, { websiteText: null });
  assert.throws(() => websiteTableHashes(empty.website), /has no __tests__\/fixtures\/desktop-wallet-network\/website-network\.json/);
});

const runCli = (...args) => spawnSync(process.execPath, [cli, ...args], { encoding: "utf8" });

/** A finished Next build in the website checkout: `.next/BUILD_ID`. */
function nextBuild(website, id = "build-1") {
  mkdirSync(path.join(website, ".next"), { recursive: true });
  writeFileSync(path.join(website, ".next", "BUILD_ID"), `${id}\n`);
}

test("a build records its table, and the assembler takes it while the checkout still matches", (t) => {
  const { website } = fixture(t);
  // As build-web-main.sh does: hashes before the build, the record after it.
  const before = runCli("hashes", website);
  assert.equal(before.status, 0, before.stderr);
  nextBuild(website);
  const recorded = runCli("record", website, before.stdout.trim());
  assert.equal(recorded.status, 0, recorded.stderr);
  const record = JSON.parse(readFileSync(path.join(website, BUILD_RECORD), "utf8"));
  assert.deepEqual(record, {
    next_build_id: "build-1",
    wallet_tables: { "website-network.json": sha256(TABLE_TEXT) },
  });
  // A rebuild of the same checkout, or a --skip-build reassembly of it, passes.
  assert.deepEqual(builtTableHashes(website), { "website-network.json": sha256(TABLE_TEXT) });
  nextBuild(website, "build-2");
  writeBuildRecord(website, websiteTableHashes(website));
  assert.deepEqual(builtTableHashes(website), { "website-network.json": sha256(TABLE_TEXT) });
});

test("a checkout whose table changed after the build is refused, saying to build again", (t) => {
  const { website } = fixture(t);
  nextBuild(website);
  writeBuildRecord(website, websiteTableHashes(website));
  const changed = TABLE_TEXT.replace('"aa"', '"bb"');
  writeFileSync(path.join(website, NETWORK.website), changed);
  assert.throws(
    () => builtTableHashes(website),
    (error) =>
      error.message.includes("changed after the build") &&
      error.message.includes(`built with ${sha256(TABLE_TEXT)}`) &&
      error.message.includes(`the checkout has ${sha256(changed)}`) &&
      error.message.includes("without --skip-build"),
  );
});

test("a record that belongs to another build is refused", (t) => {
  const { website } = fixture(t);
  nextBuild(website, "build-1");
  writeBuildRecord(website, websiteTableHashes(website));
  // Another next build ran in the checkout after the record was written.
  nextBuild(website, "build-2");
  assert.throws(() => builtTableHashes(website), /belongs to another build \(recorded for build-1, \.next\/BUILD_ID is build-2\)/);
  rmSync(path.join(website, ".next", "BUILD_ID"));
  assert.throws(() => builtTableHashes(website), /\.next\/BUILD_ID is missing/);
});

test("a build without a record, or with a malformed one, is refused: a full build is needed", (t) => {
  const { website } = fixture(t);
  nextBuild(website);
  assert.throws(
    () => builtTableHashes(website),
    /has no \.next\/desktop-wallet-tables\.json: build the website again .*needs a full build, not a reassembly/,
  );
  const file = path.join(website, BUILD_RECORD);
  const hashes = websiteTableHashes(website);
  for (const text of [
    "not json",
    "{}",
    '{"wallet_tables": {"website-network.json": "zz"}, "next_build_id": "build-1"}',
    JSON.stringify({ wallet_tables: hashes }),
  ]) {
    writeFileSync(file, text);
    assert.throws(() => builtTableHashes(website), /desktop-wallet-tables\.json is malformed: build the website again/);
  }
});

test("a record names a SHA-256 for every table, and needs a finished build", (t) => {
  const { website } = fixture(t);
  const good = websiteTableHashes(website);
  assert.throws(() => writeBuildRecord(website, good), /has no \.next\/BUILD_ID: record after a finished next build/);
  nextBuild(website);
  for (const hashes of [{}, null, [], { ...good, extra: good["website-network.json"] }, { "website-network.json": "AB".repeat(32) }]) {
    assert.throws(() => writeBuildRecord(website, hashes), /malformed table hashes/);
  }
  assert.equal(runCli("record", website, "{}").status, 1);
  assert.equal(runCli("hashes", path.join(website, "missing")).status, 1);
});

test("a refused reassembly leaves the earlier bundle untouched", (t) => {
  const { dir, website } = fixture(t);
  // A finished website build (the standalone server) without a record, as a
  // build from before the record existed.
  nextBuild(website);
  mkdirSync(path.join(website, ".next", "standalone"), { recursive: true });
  writeFileSync(path.join(website, ".next", "standalone", "server.js"), "");
  const out = path.join(dir, "web-dist-main");
  mkdirSync(out, { recursive: true });
  writeFileSync(path.join(out, "BUILD.json"), "{}\n");
  const run = spawnSync(
    process.execPath,
    [path.join(here, "assemble-web-main.cjs"), "--web", website, "--out", out],
    { encoding: "utf8" },
  );
  assert.equal(run.status, 1);
  assert.match(run.stderr, /has no \.next\/desktop-wallet-tables\.json: build the website again/);
  assert.equal(readFileSync(path.join(out, "BUILD.json"), "utf8"), "{}\n");
});

test("the same table passes", (t) => {
  const { website, host } = fixture(t);
  assert.deepEqual(tableProblems({ wallet_tables: websiteTableHashes(website) }, host), []);
});

test("a different table fails and names both hashes", (t) => {
  const { website, host } = fixture(t, { websiteText: TABLE_TEXT.replace('"aa"', '"bb"') });
  const recorded = websiteTableHashes(website);
  const problems = tableProblems({ wallet_tables: recorded }, host);
  assert.equal(problems.length, 1);
  assert.match(problems[0], new RegExp(recorded["website-network.json"]));
  assert.match(problems[0], new RegExp(sha256(TABLE_TEXT)));
});

test("a bundle that recorded no table, or a malformed hash, fails", (t) => {
  const { host } = fixture(t);
  for (const build of [{}, { wallet_tables: null }, { wallet_tables: [] }]) {
    assert.match(tableProblems(build, host)[0], /no wallet_tables: build it again/);
  }
  for (const value of [undefined, "", "AB".repeat(32), "ab".repeat(31)]) {
    const problems = tableProblems({ wallet_tables: { "website-network.json": value } }, host);
    assert.match(problems[0], /no SHA-256 for website-network\.json/);
  }
});

test("a host without its copy of the table fails", (t) => {
  const { website, host } = fixture(t, { hostText: null });
  const problems = tableProblems({ wallet_tables: websiteTableHashes(website) }, host);
  assert.deepEqual(problems, [`the host has no ${NETWORK.host} to compare with`]);
});

test("the command exits 0 for the same table and 1 otherwise", (t) => {
  const { dir, website, host } = fixture(t);
  const good = path.join(dir, "BUILD.good.json");
  writeFileSync(good, JSON.stringify({ wallet_tables: websiteTableHashes(website) }));
  const ok = runCheck(good, host);
  assert.equal(ok.status, 0, ok.stderr);
  const bad = path.join(dir, "BUILD.bad.json");
  writeFileSync(bad, JSON.stringify({ wallet_tables: { "website-network.json": "0".repeat(64) } }));
  const refused = runCheck(bad, host);
  assert.equal(refused.status, 1);
  assert.match(refused.stderr, /is not the host's/);
  const none = path.join(dir, "BUILD.none.json");
  writeFileSync(none, JSON.stringify({ website_commit: "x" }));
  assert.equal(runCheck(none, host).status, 1);
  assert.equal(spawnSync(process.execPath, [cli], { encoding: "utf8" }).status, 2);
});

/** A script's lines without its comment lines ("#" first, in bash and PowerShell). */
const codeLines = (text) => text.split(/\r?\n/).filter((line) => !line.trim().startsWith("#"));

/** The code line after the first one containing `needle`, trimmed. */
function lineAfter(text, needle) {
  const lines = codeLines(text);
  const at = lines.findIndex((line) => line.includes(needle));
  assert.notEqual(at, -1, `no code line contains ${needle}`);
  return (lines[at + 1] ?? "").trim();
}

const hasCodeLine = (text, needle) => codeLines(text).some((line) => line.includes(needle));

test("the release builds and the assembler run the check, and stop when it fails", () => {
  const read = (file) => readFileSync(path.join(repoRoot, file), "utf8");
  assert.match(read("web/assemble-web-main.cjs"), /wallet_tables: walletTables/);
  // PowerShell does not stop on a native command's exit code: Check-Exit
  // must follow the call.
  const release = read("packaging/windows/release-build.ps1");
  assert.ok(hasCodeLine(release, "& node (Join-Path $Repo 'web/wallet-tables.cjs') check (Join-Path $Context 'web/BUILD.json') $Repo"));
  assert.ok(lineAfter(release, "web/wallet-tables.cjs') check").startsWith("Check-Exit '"));
  // lib.sh says so when node is missing, and stops when the check fails.
  const lib = read("packaging/lib.sh");
  assert.ok(lineAfter(lib, "command -v node >/dev/null 2>&1").startsWith('|| die "node is not on PATH'));
  assert.ok(lineAfter(lib, 'node "$(native_path "$2/web/wallet-tables.cjs")" check').startsWith("|| die "));
  // Every production build runs check_network_pin (packaging/test-network-pin.sh
  // runs it on fixture bundles).
  for (const script of ["packaging/build-windows.sh", "packaging/build-macos.sh"]) {
    assert.ok(hasCodeLine(read(script), '[ $production -eq 0 ] || check_network_pin "$web" "$repo_root"'), script);
  }
});

test("a check that is commented out does not count", () => {
  const script = '# [ $production -eq 0 ] || check_network_pin "$web" "$repo_root"\n';
  assert.equal(hasCodeLine(script, "check_network_pin"), false);
  assert.equal(hasCodeLine(`${script}  check_network_pin "$web"\n`, "check_network_pin"), true);
});

test("the website build records the table before it builds, and the assembler uses that record", () => {
  const read = (file) => readFileSync(path.join(repoRoot, file), "utf8");
  const lines = codeLines(read("web/build-web-main.sh"));
  const at = (needle) => {
    const index = lines.findIndex((line) => line.includes(needle));
    assert.notEqual(index, -1, `no code line contains ${needle}`);
    return index;
  };
  const block = at('if [[ "$SKIP_BUILD" != "1" ]]; then');
  const hashes = at('wallet_tables="$(node "$WEB_DIR/wallet-tables.cjs" hashes "$WEB_SRC")"');
  const build = at("web6529 run base-build");
  const record = at('node "$WEB_DIR/wallet-tables.cjs" record "$WEB_SRC" "$wallet_tables"');
  const assemble = at('node "$WEB_DIR/assemble-web-main.cjs"');
  // Inside the build block (a --skip-build run keeps the earlier record),
  // hashes before the build and the record after it, all before assembling.
  assert.ok(block < hashes && hashes < build && build < record && record < assemble);
  assert.ok(lines.slice(record + 1, assemble).some((line) => line.trim() === "fi"));
  const assembler = read("web/assemble-web-main.cjs");
  assert.match(assembler, /walletTables = builtTableHashes\(webSrc\);/);
  assert.doesNotMatch(assembler, /websiteTableHashes/);
  // Checked before the output folder is deleted.
  assert.ok(
    assembler.indexOf("walletTables = builtTableHashes(webSrc);") <
      assembler.indexOf("fs.rmSync(outDir, { recursive: true, force: true });"),
  );
});
