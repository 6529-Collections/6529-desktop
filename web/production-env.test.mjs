// Tests for web/production-env.cjs (the website production workflow's public
// build env, read by build-web-main.sh).
//
//   node --test web/production-env.test.mjs
//
// With DESKTOP_TEST_WEBSITE_WORKFLOW=<production-build-artifact.yml> it also
// reads a real workflow file.

import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { spawnSync } from "node:child_process";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const cli = path.join(here, "production-env.cjs");
const require = createRequire(import.meta.url);
const { REQUIRED_KEYS, parseWorkflowEnv, requiredEnv, readProductionEnv } = require(cli);

const MOVE_ENV = `  NEXT_PUBLIC_WAVES_FREEZE_AT: "2026-11-30T00:00:00Z"
  NEXT_PUBLIC_WAVES_SWITCH_ON_AT: "2026-12-01T00:00:00Z"
  NEXT_PUBLIC_IDENTITY_FREEZE_AT: "2026-11-29T00:00:00Z"
  NEXT_PUBLIC_IDENTITY_SWITCH_ON_AT: "2026-11-30T02:00:00Z"
  NEXT_PUBLIC_FEATURE_CHAIN_IDENTITY: "true"
  NEXT_PUBLIC_FEATURE_CHAIN_WAVES: "true"
  NEXT_PUBLIC_CHAIN_GATEWAY_URL: "https://gateway.6529.io"
  NEXT_PUBLIC_CHAIN_NETWORK_ID: "0x${"ab".repeat(32)}"
`;

// The shape of the website's production-build-artifact.yml.
const WORKFLOW = `name: Build Production Artifact

on:
  workflow_dispatch:
    inputs:
      target_sha:
        required: true
        type: string

concurrency:
  group: production-artifact-\${{ inputs.target_sha }}
  cancel-in-progress: false

env:
  API_ENDPOINT: "https://api.6529.io"
  # A comment line, then the move schedule.
${MOVE_ENV}
  NEXTGEN_CHAIN_ID: "1"
  DESKTOP_CLASSIC_SCHEME: classiccore6529
  QUOTED_SINGLE: 'it''s'   # trailing comment
  PLAIN_WITH_COMMENT: plain value # trailing comment
  ASSETS_FROM_S3: "true"

jobs:
  build:
    env:
      VERSION: \${{ inputs.target_sha }}
      SENTRY_DSN: \${{ secrets.SENTRY_DSN }}
`;

test("reads the top-level env block only, in order", () => {
  const env = parseWorkflowEnv(WORKFLOW);
  assert.equal(env.API_ENDPOINT, "https://api.6529.io");
  assert.equal(env.NEXT_PUBLIC_IDENTITY_SWITCH_ON_AT, "2026-11-30T02:00:00Z");
  assert.equal(env.NEXT_PUBLIC_CHAIN_NETWORK_ID, `0x${"ab".repeat(32)}`);
  assert.equal(env.NEXTGEN_CHAIN_ID, "1");
  assert.equal(env.DESKTOP_CLASSIC_SCHEME, "classiccore6529");
  assert.equal(env.QUOTED_SINGLE, "it's");
  assert.equal(env.PLAIN_WITH_COMMENT, "plain value");
  assert.equal(env.ASSETS_FROM_S3, "true");
  assert.equal(env.VERSION, undefined, "job-level env is not read");
  assert.equal(env.SENTRY_DSN, undefined);
  assert.equal(Object.keys(env)[0], "API_ENDPOINT");
});

test("yields every required key", () => {
  const values = requiredEnv(parseWorkflowEnv(WORKFLOW), "workflow");
  assert.deepEqual(Object.keys(values), [...REQUIRED_KEYS]);
  assert.equal(REQUIRED_KEYS.length, 8);
});

test("fails when a required key is missing or empty", () => {
  const without = WORKFLOW.replace(/^ {2}NEXT_PUBLIC_WAVES_FREEZE_AT:.*\n/m, "");
  assert.throws(() => requiredEnv(parseWorkflowEnv(without), "workflow"), /lacks NEXT_PUBLIC_WAVES_FREEZE_AT/);
  const empty = WORKFLOW.replace(/^( {2}NEXT_PUBLIC_CHAIN_GATEWAY_URL:).*$/m, '$1 ""');
  assert.throws(() => requiredEnv(parseWorkflowEnv(empty), "workflow"), /lacks NEXT_PUBLIC_CHAIN_GATEWAY_URL/);
  assert.throws(() => requiredEnv({}, "PUBLIC_RUNTIME.json"), new RegExp(REQUIRED_KEYS.join(", ")));
});

for (const [name, entry, message] of [
  ["a GitHub expression", "  X: ${{ vars.X }}", /GitHub expression/],
  ["a quoted GitHub expression", '  X: "${{ secrets.X }}"', /GitHub expression/],
  ["a secret", '  SENTRY_DSN: "https://example.invalid"', /never taken from the workflow/],
  ["a build-machine value", '  PORT: "3000"', /never taken from the workflow/],
  ["a duplicate key", '  API_ENDPOINT: "https://other.invalid"', /duplicate key API_ENDPOINT/],
  ["a nested entry", "    NESTED: x", /nested or misaligned/],
  ["a block scalar", "  X: |", /unsupported value form/],
  ["an anchor", "  X: &a value", /unsupported value form/],
  ["a flow map", "  X: { a: 1 }", /unsupported value form/],
  ["an empty value", "  X:", /has no value/],
  ["a null value", "  X: ~", /empty value/],
  ["an unterminated quote", '  X: "open', /unterminated/],
  ["text after a quoted value", '  X: "a" b', /unexpected text/],
  ["an unsupported escape", '  X: "a\\nb"', /unsupported escape/],
  ["an invalid key", '  X-Y: "a"', /invalid key/],
]) {
  test(`fails on ${name}`, () => {
    const source = WORKFLOW.replace("\njobs:", `${entry}\n\njobs:`);
    assert.throws(() => parseWorkflowEnv(source), message);
  });
}

test("fails without exactly one top-level env block", () => {
  assert.throws(() => parseWorkflowEnv("name: x\njobs: {}\n"), /found 0/);
  assert.throws(() => parseWorkflowEnv(`${WORKFLOW}\nenv:\n  A: b\n`), /found 2/);
  assert.throws(() => parseWorkflowEnv("env:\njobs: {}\n"), /is empty/);
});

test("accepts CRLF line endings and a byte-order mark", () => {
  const env = parseWorkflowEnv(`﻿${WORKFLOW.replace(/\n/g, "\r\n")}`);
  assert.equal(env.NEXT_PUBLIC_WAVES_SWITCH_ON_AT, "2026-12-01T00:00:00Z");
});

test("the command prints KEY=VALUE lines and fails on a missing key", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "production-env-"));
  try {
    const good = path.join(dir, "good.yml");
    writeFileSync(good, WORKFLOW);
    const ok = spawnSync(process.execPath, [cli, good], { encoding: "utf8" });
    assert.equal(ok.status, 0, ok.stderr);
    const lines = ok.stdout.trimEnd().split("\n");
    assert.ok(lines.includes("NEXT_PUBLIC_CHAIN_GATEWAY_URL=https://gateway.6529.io"));
    assert.ok(lines.includes("QUOTED_SINGLE=it's"));
    for (const line of lines) assert.match(line, /^[A-Za-z_][A-Za-z0-9_]*=[^\r\n]*$/);

    const bad = path.join(dir, "bad.yml");
    writeFileSync(bad, WORKFLOW.replace(/^ {2}NEXT_PUBLIC_CHAIN_NETWORK_ID:.*\n/m, ""));
    const refused = spawnSync(process.execPath, [cli, bad], { encoding: "utf8" });
    assert.equal(refused.status, 1);
    assert.equal(refused.stdout, "");
    assert.match(refused.stderr, /lacks NEXT_PUBLIC_CHAIN_NETWORK_ID/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

const realWorkflow = process.env.DESKTOP_TEST_WEBSITE_WORKFLOW;
test("reads the website's real production workflow", { skip: !realWorkflow }, () => {
  const env = readProductionEnv(realWorkflow);
  assert.equal(env.API_ENDPOINT, "https://api.6529.io");
  assert.equal(env.NEXT_PUBLIC_FEATURE_CHAIN_IDENTITY, "true");
});
