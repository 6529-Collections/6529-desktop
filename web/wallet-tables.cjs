"use strict";
// The 6529 Network table the host forwards signatures with
// (src-tauri/src/bridge/wallet/testdata/website-network.json) must be the
// bundled website's own (__tests__/fixtures/desktop-wallet-network/
// website-network.json in the checkout the bundle was built from). With two
// different tables the bundled website sees another `networkSignatures` hash
// and shows "Continue in your browser" for every 6529 Network change, and no
// other build step notices.
//
// build-web-main.sh records each table's SHA-256 when it builds the website
// (`.next/desktop-wallet-tables.json`: the table as it was before `prebuild`,
// and the build's `.next/BUILD_ID`); assemble-web-main.cjs checks that record
// before it touches its output folder, copies it into BUILD.json
// (`wallet_tables`), and refuses a record of another build or a checkout
// whose table no longer matches it, so a `--skip-build` reassembly cannot
// record a table the build did not carry. The release builds (packaging/windows/release-build.ps1,
// packaging/lib.sh check_network_pin) compare BUILD.json with the host's copy:
//
//   node web/wallet-tables.cjs hashes <website checkout>          (prints JSON)
//   node web/wallet-tables.cjs record <website checkout> <JSON>   (after the build)
//   node web/wallet-tables.cjs check <web bundle>/BUILD.json <repo root>
//
// Line endings are read as LF on both sides, so a CRLF checkout of either
// repository does not fail the check by itself.

const crypto = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");

/** Tables the host keeps a byte-identical copy of. */
const TABLES = [
  {
    name: "website-network.json",
    website: "__tests__/fixtures/desktop-wallet-network/website-network.json",
    host: "src-tauri/src/bridge/wallet/testdata/website-network.json",
  },
];

/** The build's record of the tables it was built with, in the website checkout. */
const BUILD_RECORD = ".next/desktop-wallet-tables.json";
/** The id of the Next build the record belongs to. */
const NEXT_BUILD_ID = ".next/BUILD_ID";

const SHA256 = /^[0-9a-f]{64}$/;

/** What to do when a build has no usable record, or the checkout moved on. */
const REBUILD =
  "build the website again with web/build-web-main.sh (without --skip-build); a build made before this record existed needs a full build, not a reassembly";

/** SHA-256 (lower-case hex) of a text file, with CRLF read as LF. */
function tableHash(file) {
  const text = fs.readFileSync(file, "utf8").replace(/\r\n/g, "\n");
  return crypto.createHash("sha256").update(text, "utf8").digest("hex");
}

/**
 * Each table's hash in the website checkout. Throws when the checkout has no
 * such table (a website without 6529 Network signatures for 6529 Desktop).
 */
function websiteTableHashes(webSrc) {
  const hashes = {};
  for (const table of TABLES) {
    const file = path.join(webSrc, table.website);
    if (!fs.existsSync(file)) {
      throw new Error(`the website checkout has no ${table.website}`);
    }
    hashes[table.name] = tableHash(file);
  }
  return hashes;
}

/** Whether `value` names a SHA-256 for every table, and nothing else. */
function isTableHashes(value) {
  return (
    value !== null &&
    typeof value === "object" &&
    !Array.isArray(value) &&
    Object.keys(value).length === TABLES.length &&
    TABLES.every((table) => typeof value[table.name] === "string" && SHA256.test(value[table.name]))
  );
}

/** The Next build id in the checkout's `.next`, or null without one. */
function nextBuildId(webSrc) {
  const file = path.join(webSrc, NEXT_BUILD_ID);
  return fs.existsSync(file) ? fs.readFileSync(file, "utf8").trim() || null : null;
}

/**
 * Writes the build record after a finished build: the hashes taken before it
 * started (`websiteTableHashes` before `prebuild` and `next build`) and the
 * build's id. Throws on malformed hashes, or without a finished build.
 */
function writeBuildRecord(webSrc, hashes) {
  if (!isTableHashes(hashes)) throw new Error("malformed table hashes for the build record");
  const buildId = nextBuildId(webSrc);
  if (buildId === null) {
    throw new Error(`the website checkout has no ${NEXT_BUILD_ID}: record after a finished next build`);
  }
  const file = path.join(webSrc, BUILD_RECORD);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, `${JSON.stringify({ next_build_id: buildId, wallet_tables: hashes }, null, 2)}\n`);
}

/**
 * BUILD.json's `wallet_tables`: the hashes the build recorded, after checking
 * that the record belongs to the build in `.next` and the checkout still has
 * those tables. Throws, saying to build again, when the build has no usable
 * record, the record is another build's, or a table changed since the build.
 */
function builtTableHashes(webSrc) {
  const file = path.join(webSrc, BUILD_RECORD);
  if (!fs.existsSync(file)) {
    throw new Error(`the website build has no ${BUILD_RECORD}: ${REBUILD}`);
  }
  let record;
  try {
    record = JSON.parse(fs.readFileSync(file, "utf8"));
  } catch {
    record = null;
  }
  const recorded = record?.wallet_tables;
  if (!isTableHashes(recorded) || typeof record.next_build_id !== "string" || record.next_build_id === "") {
    throw new Error(`the website build's ${BUILD_RECORD} is malformed: ${REBUILD}`);
  }
  const buildId = nextBuildId(webSrc);
  if (buildId !== record.next_build_id) {
    throw new Error(
      `the website build's ${BUILD_RECORD} belongs to another build (recorded for ${record.next_build_id}, ${NEXT_BUILD_ID} is ${buildId ?? "missing"}): ${REBUILD}`,
    );
  }
  const current = websiteTableHashes(webSrc);
  for (const table of TABLES) {
    if (current[table.name] !== recorded[table.name]) {
      throw new Error(
        `the website checkout's ${table.website} changed after the build (built with ${recorded[table.name]}, the checkout has ${current[table.name]}): ${REBUILD}`,
      );
    }
  }
  return recorded;
}

/** What is wrong between a bundle's BUILD.json and the host; empty when they agree. */
function tableProblems(build, repoRoot) {
  const recorded = build && build.wallet_tables;
  if (!recorded || typeof recorded !== "object" || Array.isArray(recorded)) {
    return [
      "the web bundle's BUILD.json has no wallet_tables: build it again with web/build-web-main.sh (without --skip-build) from this Desktop commit",
    ];
  }
  const problems = [];
  for (const table of TABLES) {
    const have = recorded[table.name];
    if (typeof have !== "string" || !SHA256.test(have)) {
      problems.push(`the web bundle's BUILD.json has no SHA-256 for ${table.name}`);
      continue;
    }
    const hostFile = path.join(repoRoot, table.host);
    if (!fs.existsSync(hostFile)) {
      problems.push(`the host has no ${table.host} to compare with`);
      continue;
    }
    const want = tableHash(hostFile);
    if (have !== want) {
      problems.push(
        `the bundled website's ${table.name} (${have}) is not the host's ${table.host} (${want}): pin a website commit with the host's 6529 Network table, or bring the host's copy up to date`,
      );
    }
  }
  return problems;
}

module.exports = {
  TABLES,
  BUILD_RECORD,
  tableHash,
  websiteTableHashes,
  writeBuildRecord,
  builtTableHashes,
  tableProblems,
};

function usage() {
  console.error(
    "usage: node web/wallet-tables.cjs hashes <website checkout>\n" +
      "       node web/wallet-tables.cjs record <website checkout> <hashes JSON>\n" +
      "       node web/wallet-tables.cjs check <web bundle>/BUILD.json <repo root>",
  );
  process.exit(2);
}

function main([command, first, second]) {
  if (command === "hashes" && first) {
    console.log(JSON.stringify(websiteTableHashes(first)));
    return;
  }
  if (command === "record" && first && second) {
    writeBuildRecord(first, JSON.parse(second));
    console.log(`[wallet-tables] recorded the website's 6529 Network table in ${BUILD_RECORD}`);
    return;
  }
  if (command !== "check" || !first || !second) usage();
  let build;
  try {
    build = JSON.parse(fs.readFileSync(first, "utf8"));
  } catch (error) {
    console.error(`[wallet-tables] cannot read ${first}: ${error.message}`);
    process.exit(1);
  }
  const problems = tableProblems(build, second);
  for (const problem of problems) console.error(`[wallet-tables] ${problem}`);
  if (problems.length > 0) process.exit(1);
  console.log("[wallet-tables] the bundled website's 6529 Network table is the host's");
}

if (require.main === module) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(`[wallet-tables] ${error.message}`);
    process.exit(1);
  }
}
