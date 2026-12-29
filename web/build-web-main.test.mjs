// Run: node --test web/build-web-main.test.mjs
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const script = fileURLToPath(new URL("./build-web-main.sh", import.meta.url));
// macOS ships bash 3.2, where an empty array is an error under `set -u`.
const bash = process.platform === "darwin" ? "/bin/bash" : "bash";

function assemblerArgs(t, ...options) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "build-web-main-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const site = path.join(root, "site");
  const bin = path.join(root, "bin");
  fs.mkdirSync(site);
  fs.mkdirSync(bin);
  fs.writeFileSync(path.join(site, ".git"), "");
  // Stand-ins for the tools the script calls before it assembles the bundle.
  const node = `#!/bin/sh
case "$1" in
  -e) exit 1 ;;
  */build-source.cjs) echo sample-commit ;;
  */production-env.cjs) echo NODE_ENV=production ;;
  */assemble-web-main.cjs) shift; printf 'arg=%s\\n' "$@" ;;
  *) exit 9 ;;
esac
`;
  fs.writeFileSync(path.join(bin, "node"), node, { mode: 0o755 });
  fs.writeFileSync(path.join(bin, "git"), "#!/bin/sh\necho 2026-01-01T00:00:00Z\n", { mode: 0o755 });
  const result = spawnSync(
    bash,
    [script, "--web-src", site, "--out", "out", "--skip-install", "--skip-build", ...options],
    { encoding: "utf8", env: { PATH: `${bin}:${process.env.PATH}` } },
  );
  assert.equal(result.status, 0, result.stderr);
  return result.stdout.split("\n").filter((line) => line.startsWith("arg=")).map((line) => line.slice(4));
}

const skip = process.platform === "win32" && "uses POSIX stand-ins";

test("the website build assembles without upload origins", { skip }, (t) => {
  assert.deepEqual(assemblerArgs(t).slice(-2), ["--commit", "sample-commit"]);
});

test("the website build passes the upload origins file on", { skip }, (t) => {
  assert.deepEqual(
    assemblerArgs(t, "--upload-origins", "my origins.json").slice(-2),
    ["--upload-origins", "my origins.json"],
  );
});
