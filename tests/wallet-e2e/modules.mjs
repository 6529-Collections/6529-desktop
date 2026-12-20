// Resolves the test wallet's two dependencies (@walletconnect/sign-client and
// viem). By default they come from tests/wallet-e2e/node_modules (`npm ci` in
// this folder). WC_E2E_MODULES may list other node_modules folders instead
// (separated by the platform path delimiter), for example an existing website
// checkout, so a run needs no new download.
import { createRequire } from "node:module";
import { delimiter, join, dirname } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));

function searchDirs() {
  const extra = (process.env.WC_E2E_MODULES ?? "")
    .split(delimiter)
    .map((s) => s.trim())
    .filter(Boolean);
  return [...extra, join(here, "node_modules")];
}

/** Imports `specifier` (optionally a subpath) from the first folder that has it. */
export async function importDependency(specifier) {
  const tried = [];
  for (const dir of searchDirs()) {
    const require = createRequire(join(dir, "__resolve__.cjs"));
    try {
      const resolved = require.resolve(specifier);
      return await import(pathToFileURL(resolved).href);
    } catch (err) {
      if (err?.code !== "MODULE_NOT_FOUND" && err?.code !== "ERR_PACKAGE_PATH_NOT_EXPORTED") throw err;
      tried.push(dir);
    }
  }
  throw new Error(
    `cannot find ${specifier}; run \`npm ci\` in tests/wallet-e2e or set WC_E2E_MODULES (looked in ${tried.length} folder(s))`,
  );
}
