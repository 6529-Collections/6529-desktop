"use strict";

const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");
const { createHash } = require("node:crypto");
const { isDeepStrictEqual } = require("node:util");

const { isStartupProfile } = require("./desktop-csp.cjs");

const sourceFile = ".next/desktop-source.json";
const read = (root, name) => fs.readFileSync(path.join(root, name), "utf8").trim();
const sha = (data) => createHash("sha256").update(data).digest("hex");

function revision(root) {
  const git = (...args) => execFileSync("git", ["-C", root, ...args], {encoding: "utf8"}).trim();
  if (git("status", "--porcelain", "--untracked-files=normal")) {
    throw new Error("Build the website from a clean checkout");
  }
  const commit = git("rev-parse", "HEAD");
  if (!/^[0-9a-f]{40}$/.test(commit)) throw new Error("Missing website commit");
  return commit;
}

// Two of the website fixtures wrap their data differently in Desktop.
const fixtures = {
  network: ["network", "network-vectors"],
  "safe-tx": ["safetx", "safetx-vectors"],
  transactions: ["tx-rules", "transactions"],
};

function checkFixtures(root, host = path.resolve(__dirname, "..")) {
  const hashes = {};
  for (const [group, names] of Object.entries(fixtures)) {
    for (const name of names) {
      const file = "website-" + name + ".json";
      const source = JSON.parse(read(root, "__tests__/fixtures/desktop-wallet-" + group + "/" + file));
      const expected = JSON.parse(read(host, "src-tauri/src/bridge/wallet/testdata/" + file));
      const actual = name === "tx-rules" ? source.canonical : source;
      const compared = name === "transactions" ? expected.vectors : expected;
      if (!isDeepStrictEqual(actual, compared)) throw new Error("Desktop wallet fixture differs from " + file);
      hashes[file] = sha(JSON.stringify(expected));
    }
  }
  return hashes;
}

function record(root, commit) {
  if (revision(root) !== commit) throw new Error("Website commit changed during the build");
  const id = read(root, ".next/BUILD_ID");
  if (!id) throw new Error("Missing website build ID");
  const data = {website_commit: commit, next_build_id: id, fixtures: checkFixtures(root)};
  fs.writeFileSync(path.join(root, sourceFile), JSON.stringify(data) + "\n");
}

function verify(root, commit) {
  const data = JSON.parse(read(root, sourceFile));
  if (revision(root) !== data.website_commit || (commit !== null && data.website_commit !== commit) ||
      data.next_build_id !== read(root, ".next/BUILD_ID") || !data.next_build_id ||
      !isDeepStrictEqual(data.fixtures, checkFixtures(root))) {
    throw new Error("Website checkout differs from the recorded build. Rebuild the website.");
  }
  return data;
}

function treeHash(root) {
  const hash = createHash("sha256");
  function visit(dir) {
    for (const name of fs.readdirSync(path.join(root, dir)).sort()) {
      const file = path.posix.join(dir, name);
      if (file === "BUILD.json") continue;
      const full = path.join(root, file);
      if (fs.statSync(full).isDirectory()) visit(file);
      else hash.update(sha(fs.readFileSync(full)) + "  " + file + "\n");
    }
  }
  visit("");
  return hash.digest("hex");
}

function promote(staging, output) {
  const previous = staging + ".previous";
  if (fs.existsSync(output)) fs.renameSync(output, previous);
  try {
    fs.renameSync(staging, output);
  } catch (error) {
    if (fs.existsSync(previous)) fs.renameSync(previous, output);
    throw error;
  }
  if (fs.existsSync(previous)) fs.rmSync(previous, {recursive: true});
}

// Different Desktop releases can pin the same website commit. An old web
// bundle must not silently restore an earlier server or policy.
function checkDesktopPolicy(root) {
  const bundled = (file) => read(root, file).replace(/\r\n/g, "\n");
  for (const file of ["server.js", "desktop-csp.cjs"]) {
    if (bundled(file) !== read(__dirname, file).replace(/\r\n/g, "\n")) {
      throw new Error("Reassemble the website with the current Desktop " + file);
    }
  }
  const profile = JSON.parse(bundled("desktop-csp.json"));
  if (!isStartupProfile(profile.startup) || !profile.routes?.["/about"]?.length ||
      !Array.isArray(profile.connect) || !profile.site) {
    throw new Error("Missing Desktop script policy");
  }
}

function checkBundle(root, original = false) {
  const build = JSON.parse(read(root, "BUILD.json"));
  const pin = require("./SOURCE.json");
  if (build.website_repository !== pin.website_repository ||
      build.website_commit !== pin.website_commit || build.website_clean !== true ||
      !Array.isArray(build.website_uncommitted_merges) || build.website_uncommitted_merges.length ||
      !/^[a-f0-9]{64}$/.test(build.website_tree_sha256) ||
      !build.next_build_id || build.next_build_id !== read(root, ".next/BUILD_ID")) {
    throw new Error("Website build does not match the Desktop source pin");
  }
  if (original && treeHash(root) !== build.website_tree_sha256) {
    throw new Error("Website bundle contents changed since assembly");
  }
  for (const name of Object.values(fixtures).flat()) {
    const file = "website-" + name + ".json";
    const expected = JSON.parse(read(__dirname, "../src-tauri/src/bridge/wallet/testdata/" + file));
    if (build.wallet_fixtures?.[file] !== sha(JSON.stringify(expected))) {
      throw new Error("Rebuild with the Desktop wallet fixture " + file);
    }
  }
  checkDesktopPolicy(root);
}

module.exports = { checkBundle, checkDesktopPolicy, revision, checkFixtures, verify, record, treeHash, promote };
if (require.main === module) {
  const [, , action, root, commit] = process.argv;
  if (action === "check" || action === "original") checkBundle(root, action === "original");
  else if (action === "record") record(root, commit);
  else if (action === "revision") console.log(revision(root));
  else throw new Error("Expected revision, record, check or original");
}
