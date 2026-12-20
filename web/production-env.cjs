#!/usr/bin/env node
// Reads the public build environment of the website's production build: the
// top-level `env:` block of the website's
// .github/workflows/production-build-artifact.yml, in the checkout being built.
// build-web-main.sh exports these values, so the desktop bundle is built with
// exactly what production builds from the same commit (the identity and waves
// move schedule, the 6529 Network chain settings, feature flags, endpoints).
//
//   node web/production-env.cjs <production-build-artifact.yml>
//
// Prints one KEY=VALUE line per entry. Fails (exit 1) when the block cannot be
// read strictly, when an entry is a GitHub expression (`${{ ... }}`) or a
// secret, or when one of REQUIRED_KEYS is missing or empty.
//
// The parser accepts only what a flat env block needs: `KEY: value` lines at
// one indentation, with double-quoted, single-quoted or plain scalar values,
// comment lines and trailing comments. Anything else (nested maps, block
// scalars, anchors, flow collections) fails instead of being guessed at.

"use strict";

const fs = require("node:fs");

// The identity and waves move schedule and the 6529 Network chain settings.
// Without them the website stays in move phase "none" and calls 6529.io's
// closed routes (HTTP 423). BUILD.json records them; release-build.ps1
// refuses a bundle without them.
const REQUIRED_KEYS = Object.freeze([
  "NEXT_PUBLIC_IDENTITY_FREEZE_AT",
  "NEXT_PUBLIC_IDENTITY_SWITCH_ON_AT",
  "NEXT_PUBLIC_WAVES_FREEZE_AT",
  "NEXT_PUBLIC_WAVES_SWITCH_ON_AT",
  "NEXT_PUBLIC_FEATURE_CHAIN_IDENTITY",
  "NEXT_PUBLIC_FEATURE_CHAIN_WAVES",
  "NEXT_PUBLIC_CHAIN_GATEWAY_URL",
  "NEXT_PUBLIC_CHAIN_NETWORK_ID",
]);

// Never taken from the workflow: secrets (production passes them to its build
// step from CI secrets; the desktop build leaves them unset) and values the
// website's public schema would bake in from the build machine.
const REFUSED_KEYS = Object.freeze([
  "ALCHEMY_API_KEY",
  "ETHEREUM_RPC_URL",
  "GIPHY_API_KEY",
  "STAGING_API_KEY",
  "AWS_RUM_APP_ID",
  "AWS_RUM_REGION",
  "AWS_RUM_SAMPLE_RATE",
  "NEXT_PUBLIC_MIXPANEL_TOKEN",
  "SENTRY_AUTH_TOKEN",
  "SENTRY_DSN",
  "DEV_MODE_AUTH_JWT",
  "USE_DEV_AUTH",
  "DEV_MODE_WALLET_ADDRESS",
  "PORT",
  "HOSTNAME",
  "VERSION",
]);

const KEY_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;

function fail(message) {
  throw new Error(`production env: ${message}`);
}

// Strips a trailing ` # comment` from the text after a closed quoted scalar.
function expectOnlyComment(rest, lineNo) {
  const trimmed = rest.trim();
  if (trimmed !== "" && !trimmed.startsWith("#")) {
    fail(`line ${lineNo}: unexpected text after the value: ${trimmed}`);
  }
}

function parseScalar(raw, lineNo) {
  const text = raw.trimStart();
  if (text.startsWith('"')) {
    let value = "";
    for (let i = 1; i < text.length; i++) {
      const ch = text[i];
      if (ch === "\\") {
        const next = text[i + 1];
        if (next === '"' || next === "\\" || next === "/") {
          value += next;
          i++;
          continue;
        }
        fail(`line ${lineNo}: unsupported escape \\${next ?? ""} in a double-quoted value`);
      }
      if (ch === '"') {
        expectOnlyComment(text.slice(i + 1), lineNo);
        return value;
      }
      value += ch;
    }
    fail(`line ${lineNo}: unterminated double-quoted value`);
  }
  if (text.startsWith("'")) {
    let value = "";
    for (let i = 1; i < text.length; i++) {
      const ch = text[i];
      if (ch === "'") {
        if (text[i + 1] === "'") {
          value += "'";
          i++;
          continue;
        }
        expectOnlyComment(text.slice(i + 1), lineNo);
        return value;
      }
      value += ch;
    }
    fail(`line ${lineNo}: unterminated single-quoted value`);
  }
  // Plain scalar: ends at ` #`.
  const hash = text.search(/\s#/);
  const value = (hash === -1 ? text : text.slice(0, hash)).trim();
  if (value === "" || value === "~" || value === "null") {
    fail(`line ${lineNo}: empty value`);
  }
  if (/^[|>&*!{[%@`]/.test(value) || value.startsWith("- ") || /:\s/.test(value)) {
    fail(`line ${lineNo}: unsupported value form: ${value}`);
  }
  return value;
}

/** Returns the top-level `env:` block of a workflow as an ordered object. */
function parseWorkflowEnv(source) {
  const lines = source.replace(/^﻿/, "").split(/\r?\n/);
  const starts = [];
  lines.forEach((line, index) => {
    if (/^env:\s*(#.*)?$/.test(line)) starts.push(index);
  });
  if (starts.length !== 1) fail(`expected one top-level "env:" block, found ${starts.length}`);
  const env = {};
  let indent = null;
  for (let index = starts[0] + 1; index < lines.length; index++) {
    const line = lines[index];
    const lineNo = index + 1;
    if (/^\s*(#.*)?$/.test(line)) continue;
    const lead = /^ */.exec(line)[0].length;
    if (lead === 0) break; // the next top-level key
    if (/^\s*\t/.test(line)) fail(`line ${lineNo}: tab indentation`);
    if (indent === null) indent = lead;
    if (lead !== indent) fail(`line ${lineNo}: nested or misaligned entry`);
    const match = /^([^:\s]+):(?:\s+(.*))?$/.exec(line.slice(lead));
    if (!match) fail(`line ${lineNo}: not a "KEY: value" entry`);
    const [, key, rawValue] = match;
    if (!KEY_RE.test(key)) fail(`line ${lineNo}: invalid key ${key}`);
    if (Object.prototype.hasOwnProperty.call(env, key)) fail(`line ${lineNo}: duplicate key ${key}`);
    if (rawValue === undefined) fail(`line ${lineNo}: ${key} has no value`);
    const value = parseScalar(rawValue, lineNo);
    if (value.includes("${{")) fail(`line ${lineNo}: ${key} is a GitHub expression`);
    if (/[\r\n\0]/.test(value)) fail(`line ${lineNo}: ${key} has a control character`);
    if (REFUSED_KEYS.includes(key)) fail(`line ${lineNo}: ${key} is never taken from the workflow`);
    env[key] = value;
  }
  if (indent === null) fail('the "env:" block is empty');
  return env;
}

/** The REQUIRED_KEYS values of an env-like object; throws if any is missing or empty. */
function requiredEnv(env, where) {
  const missing = REQUIRED_KEYS.filter(
    (key) => typeof env[key] !== "string" || env[key].trim() === "",
  );
  if (missing.length > 0) fail(`${where} lacks ${missing.join(", ")}`);
  return Object.fromEntries(REQUIRED_KEYS.map((key) => [key, env[key]]));
}

function readProductionEnv(file) {
  const env = parseWorkflowEnv(fs.readFileSync(file, "utf8"));
  requiredEnv(env, file);
  return env;
}

module.exports = { REQUIRED_KEYS, REFUSED_KEYS, parseWorkflowEnv, requiredEnv, readProductionEnv };

if (require.main === module) {
  const file = process.argv[2];
  if (!file || process.argv.length !== 3) {
    console.error("usage: node web/production-env.cjs <production-build-artifact.yml>");
    process.exit(2);
  }
  try {
    const env = readProductionEnv(file);
    process.stdout.write(
      Object.entries(env)
        .map(([key, value]) => `${key}=${value}\n`)
        .join(""),
    );
  } catch (error) {
    console.error(error.message);
    process.exit(1);
  }
}
