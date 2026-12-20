// OWNER: bridge-misc
//
// Seed wallets and the Electron app's other local features are not part of
// 6529 Desktop v0. Their bridge surface is answered entirely in the page by
// bridge-js/25-seed-stubs.js and 26-local-stubs.js, with the shapes the
// website tolerates:
//
// - `window.api.sendSync("getSeedWallets")` -> `{ error: false, data: [] }`
//   (synchronously, as in Electron); other seed-wallet, RPC-provider and
//   worker channels -> `{ error: true, data: "<not available>" }`;
//   `window.api.invoke(...)` on them rejects; channels outside Electron's
//   allow-list throw, as in Electron.
// - `window.seedConnector`: requests reject with "not available in 6529
//   Desktop"; subscriptions return unsubscribe functions.
// - `window.walletPasswords`: every call reports `unavailable`.
// - `window.localDb`, IPFS, validator, worker and log calls: empty results.
//
// No host command exists for any of this, so no private key, mnemonic or
// wallet password can reach the page through it.

use tauri::AppHandle;

/// Start-up work for this module. Called once from `bridge::setup`.
pub fn setup(_app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  Ok(())
}
