#!/usr/bin/env node
// Assembles web-dist/ from a built 6529-core checkout: the same files
// electron-builder packages for the renderer (see 6529-core
// electron-builder.production.json "files"), plus server.js.
//
// Usage: node assemble-web-dist.cjs --core <6529-core checkout> --out <dir>

"use strict";

const fs = require("node:fs");
const path = require("node:path");
const { execFileSync } = require("node:child_process");

function argValue(name) {
  const index = process.argv.indexOf(name);
  if (index === -1 || index + 1 >= process.argv.length) {
    throw new Error(`Missing ${name} <path>`);
  }
  return path.resolve(process.argv[index + 1]);
}

const coreDir = argValue("--core");
const outDir = argValue("--out");
const webDir = __dirname;

// Mirrors the exclusions in electron-builder.production.json.
const EXCLUDED_DIRS = new Set([
  path.join("renderer", "out", "cache"),
  path.join("renderer", "out", "dev"),
  path.join("renderer", "out", "diagnostics"),
  path.join("renderer", "out", "types"),
  path.join("renderer", "out", "turbopack"),
]);
const EXCLUDED_FILES = new Set([
  path.join("renderer", "out", "trace"),
  path.join("renderer", "out", "trace-build"),
]);

function isExcluded(relativePath, isDirectory) {
  if (isDirectory) {
    return EXCLUDED_DIRS.has(relativePath);
  }
  return (
    EXCLUDED_FILES.has(relativePath) ||
    relativePath.endsWith(".map") ||
    relativePath.endsWith(".nft.json")
  );
}

let copiedFiles = 0;
let copiedBytes = 0;

function copyTree(relativePath) {
  const source = path.join(coreDir, relativePath);
  const stats = fs.lstatSync(source);
  if (stats.isSymbolicLink()) {
    throw new Error(
      `Unexpected symlink ${relativePath}; run materialize-renderer-externals first`,
    );
  }
  if (stats.isDirectory()) {
    if (isExcluded(relativePath, true)) {
      return;
    }
    fs.mkdirSync(path.join(outDir, relativePath), { recursive: true });
    for (const entry of fs.readdirSync(source)) {
      copyTree(path.join(relativePath, entry));
    }
    return;
  }
  if (isExcluded(relativePath, false)) {
    return;
  }
  const target = path.join(outDir, relativePath);
  fs.mkdirSync(path.dirname(target), { recursive: true });
  fs.copyFileSync(source, target);
  copiedFiles += 1;
  copiedBytes += stats.size;
}

function requireFile(relativePath) {
  if (!fs.existsSync(path.join(coreDir, relativePath))) {
    throw new Error(`Missing build output ${relativePath}`);
  }
}

function git(args) {
  return execFileSync("git", ["-C", coreDir, ...args], {
    encoding: "utf8",
  }).trim();
}

for (const required of [
  "next.config.mjs",
  path.join("main", "config", "__PUBLIC_RUNTIME.json"),
  path.join("renderer", "config", "env.schema.runtime.cjs"),
  path.join("renderer", "out", "BUILD_ID"),
  path.join("renderer", "out", "node_modules", "next", "package.json"),
]) {
  requireFile(required);
}

fs.rmSync(outDir, { recursive: true, force: true });
fs.mkdirSync(outDir, { recursive: true });

for (const relativePath of [
  "next.config.mjs",
  path.join("main", "config", "__PUBLIC_RUNTIME.json"),
  path.join("renderer", "config", "env.schema.runtime.cjs"),
  path.join("renderer", "out"),
  path.join("renderer", "public"),
]) {
  copyTree(relativePath);
}
// Packaged when present (electron-builder globs tolerate its absence).
const OPTIONAL_TREES = [path.join("renderer", "content", "public-reviews")];
for (const relativePath of OPTIONAL_TREES) {
  if (fs.existsSync(path.join(coreDir, relativePath))) {
    copyTree(relativePath);
  } else {
    console.log(`[assemble-web-dist] ${relativePath} not in this build; skipped`);
  }
}

// Keep only each review's active version, as the Electron afterPack does.
const { pruneInactiveReviewVersions } = require(
  path.join(coreDir, "scripts", "helpers", "review-data.cjs"),
);
const pruned = pruneInactiveReviewVersions(outDir);
const prunedBytes = pruned.reduce((sum, entry) => sum + entry.bytes, 0);

// next.config.mjs reads the app version from ./package.json.
const corePackage = JSON.parse(
  fs.readFileSync(path.join(coreDir, "package.json"), "utf8"),
);
fs.writeFileSync(
  path.join(outDir, "package.json"),
  `${JSON.stringify(
    {
      name: "6529-desktop-web",
      version: corePackage.version,
      private: true,
      main: "server.js",
      env: { ENVIRONMENT: "production" },
    },
    null,
    2,
  )}\n`,
);

fs.copyFileSync(path.join(webDir, "server.js"), path.join(outDir, "server.js"));

const rendererSource = JSON.parse(
  fs.readFileSync(path.join(coreDir, "renderer-source.json"), "utf8"),
);
const buildInfo = {
  core_repository: "6529-Collections/6529-core",
  core_commit: git(["rev-parse", "HEAD"]),
  website_repository: rendererSource.repository,
  website_commit: rendererSource.sha,
  next_build_id: fs
    .readFileSync(path.join(coreDir, "renderer", "out", "BUILD_ID"), "utf8")
    .trim(),
  app_environment: process.env.APP_ENVIRONMENT || null,
  backend_target: process.env.BACKEND_TARGET || null,
  built_at: new Date().toISOString(),
};
fs.writeFileSync(
  path.join(outDir, "BUILD.json"),
  `${JSON.stringify(buildInfo, null, 2)}\n`,
);

console.log(
  `[assemble-web-dist] ${copiedFiles} files, ${(copiedBytes / 1e6).toFixed(
    1,
  )} MB copied; pruned ${pruned.length} inactive review versions (${(
    prunedBytes / 1e6
  ).toFixed(1)} MB)`,
);
console.log(`[assemble-web-dist] core ${buildInfo.core_commit}`);
console.log(`[assemble-web-dist] website ${buildInfo.website_commit}`);
