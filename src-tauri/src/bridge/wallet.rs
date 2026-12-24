// OWNER: wallet-forwarding
//
// window.desktopWallet (bridge-js/35-wallet.js): wallet request forwarding.
// A Desktop profile that signed in with a browser wallet has a session but no
// wallet in the app. Its signature requests (`personal_sign`,
// `eth_signTypedData_v4`) and allow-listed transactions
// (`eth_sendTransaction` to 6529 contracts) go to the user's system browser
// and the answer comes back by a deep link:
//
// 1. The page calls `wallet_request`. The host checks the caller (main
//    window, exact app origin), validates the request (contract.rs), binds it
//    to the signed-in active profile, makes a one-time id it keeps to itself,
//    signs an envelope with the per-start key and opens
//    `http://localhost:<port>/browser-connector#w=<envelope>&s=<signature>`
//    in the system browser itself. The page never sees the id or the URL.
// 2. The browser page checks the envelope against the signer address the
//    local web server reports (`DESKTOP_WALLET_REQUEST_SIGNER`), shows the
//    request, asks the browser wallet and returns
//    `<scheme>://wallet?data={v,id,ok,value|code}`.
// 3. deeplink.rs hands that link straight here (never queued, never emitted).
//    The host matches it to the live request once, before the host's own
//    deadline, verifies the signature against the exact payload (or checks
//    the transaction hash on chain) and answers the waiting command.
//
// Layout: contract.rs (shared contract), messages.rs (personal_sign
// allow-list), schemas.rs (typed-data allow-list), transactions.rs
// (transaction allow-list), market.rs (trades: Seaport calls, rc.6), abi.rs
// (strict calldata decoding), rpc.rs
// (transaction-hash check), crypto.rs (keccak, EIP-191, keys, recovery),
// eip712.rs (typed-data digest), forwarder.rs (the behaviour, testable
// without Tauri), this file (Tauri commands and hooks).
// See docs/wallet-forwarding.md.

mod abi;
mod contract;
mod crypto;
mod eip712;
mod forwarder;
mod market;
mod messages;
mod network;
mod rpc;
mod safe_tx;
mod schemas;
#[cfg(test)]
mod tests;
mod transactions;

use std::sync::Arc;

use serde_json::Value;
use tauri::plugin::TauriPlugin;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Emitter, EventTarget, Manager, Runtime, Webview};

use self::contract::BridgeCode;
use self::crypto::{Address, RequestSigner};
use self::forwarder::{Forwarder, Host};

/// The env var the host gives the local web server: the envelope signer's
/// address, which the browser page reads from `GET /browser-connector/signer`.
pub const ENV_SIGNER: &str = "DESKTOP_WALLET_REQUEST_SIGNER";
/// Host-to-page event: the waiting state changed. Payload: `{ pending: false }`
/// or `{ pending: true, code, method, expiresAt }`.
pub const EVENT_STATUS: &str = "desktop-wallet-request";
/// Host-to-page event: a transaction hash arrived that no waiting request
/// could receive (its request had ended, or a new page loaded while it was
/// checked). Payload: the checked answer (`{ ok: true, value }` or
/// `{ ok: false, code, reason, transactionHash }`) plus `chainId`.
pub const EVENT_LATE_TRANSACTION: &str = "desktop-wallet-late-transaction";

const DENIED: &str = "6529 Desktop wallet forwarding is unavailable to this page";

struct TauriHost<R: Runtime> {
  app: AppHandle<R>,
}

impl<R: Runtime> Host for TauriHost<R> {
  fn active_session(&self) -> Option<Address> {
    crate::bridge::auth::active_session_address(&self.app)
      .as_deref()
      .and_then(crypto::parse_address)
  }

  fn origin(&self) -> Option<String> {
    let port = crate::web_server::port(&self.app);
    (port != 0).then(|| format!("http://localhost:{port}"))
  }

  fn scheme(&self) -> String {
    crate::deeplink::scheme(&self.app)
  }

  #[cfg(target_os = "linux")]
  fn wallet_return_ready(&self) -> bool {
    // The debug capture writes to a test file and never opens a browser.
    #[cfg(debug_assertions)]
    if test_open_file().is_some() {
      return true;
    }
    crate::deeplink::wallet_return_ready(&self.app)
  }

  fn open_browser(&self, url: &str) -> Result<(), String> {
    // Debug builds only: an end-to-end test may take the URL instead of a
    // browser tab (`DESKTOP_WALLET_OPEN_FILE`; compiled out of release).
    #[cfg(debug_assertions)]
    if let Some(path) = test_open_file() {
      return test_hook::record_open(&path, url);
    }
    // Never pass the error on: it may quote the URL.
    // Linux inside the AppImage: without the image's environment.
    crate::bridge::external::open_with_system(&self.app, url)
      .map_err(|_| "the system browser could not be opened".to_owned())
  }

  fn log(&self, line: &str) {
    crate::web_server::log_host(&self.app, line);
  }

  fn status_changed(&self, status: Value) {
    let target = EventTarget::webview_window(crate::window::MAIN_LABEL);
    let _ = self.app.emit_to(target, EVENT_STATUS, status);
  }

  fn save_transaction(&self, address: Address, event: Value) {
    super::auth::save_transaction(&self.app, &crypto::checksum_address(&address), event);
  }

  fn late_transaction(&self, event: Value) {
    let target = EventTarget::webview_window(crate::window::MAIN_LABEL);
    let _ = self.app.emit_to(target, EVENT_LATE_TRANSACTION, event);
  }
}

/// Debug builds only: when set to a file path, the host appends each wallet
/// request URL it would open (one line per open, reopen included) to that
/// file and opens no browser. For automated end-to-end runs, so they do not
/// open tabs in the machine's default browser. The URL carries the request
/// id: use a private temporary file. Not compiled into release builds
/// (`test_hook` exists only with `debug_assertions`; checked by
/// `release_builds_have_no_test_hook`).
#[cfg(debug_assertions)]
pub const ENV_TEST_OPEN_FILE: &str = "DESKTOP_WALLET_OPEN_FILE";

#[cfg(debug_assertions)]
fn test_open_file() -> Option<std::path::PathBuf> {
  std::env::var_os(ENV_TEST_OPEN_FILE)
    .filter(|v| !v.is_empty())
    .map(std::path::PathBuf::from)
}

#[cfg(debug_assertions)]
mod test_hook {
  use std::io::Write;

  pub fn record_open(path: &std::path::Path, url: &str) -> Result<(), String> {
    let mut file = std::fs::OpenOptions::new()
      .create(true)
      .append(true)
      .open(path)
      .map_err(|_| "the test open file could not be written".to_owned())?;
    writeln!(file, "{url}").map_err(|_| "the test open file could not be written".to_owned())
  }

  #[cfg(test)]
  mod tests {
    #[test]
    fn appends_one_line_per_open() {
      let path = std::env::temp_dir().join(format!("wallet-open-{}.txt", std::process::id()));
      let _ = std::fs::remove_file(&path);
      super::record_open(&path, "http://localhost:1/browser-connector#w=a&s=b").unwrap();
      super::record_open(&path, "http://localhost:1/browser-connector#w=c&s=d").unwrap();
      let text = std::fs::read_to_string(&path).unwrap();
      assert_eq!(text.lines().count(), 2);
      assert!(text.starts_with("http://localhost:1/browser-connector#w=a"));
      std::fs::remove_file(&path).unwrap();
      assert!(super::record_open(std::path::Path::new(""), "x").is_err());
    }

    /// The hook and its env var name exist only under `debug_assertions`.
    /// (A release build is also checked by searching the binary for the
    /// variable name; see docs/wallet-forwarding.md.)
    #[test]
    fn the_hook_is_gated_on_debug_assertions() {
      let source = include_str!("wallet.rs");
      for item in [
        "pub const ENV_TEST_OPEN_FILE",
        "fn test_open_file()",
        "mod test_hook {",
        "if let Some(path) = test_open_file()",
      ] {
        let at = source.find(item).unwrap();
        let before = source[..at].trim_end();
        assert!(
          before.ends_with("#[cfg(debug_assertions)]"),
          "{item} must be directly under #[cfg(debug_assertions)]"
        );
      }
    }
  }
}

struct WalletState(Arc<Forwarder>);

/// Start-up work: the per-start signing key. Called once from `bridge::setup`,
/// before the web server starts (it needs the signer address).
pub fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  let host = Arc::new(TauriHost { app: app.clone() });
  let forwarder = Forwarder::new(host, RequestSigner::generate());
  app.manage(WalletState(Arc::new(forwarder)));
  Ok(())
}

/// Whether a signature or transaction request is waiting or being checked
/// (automatic updates do not restart the app then: R47's safe gap for
/// Desktop).
pub fn signature_pending<R: Runtime>(app: &AppHandle<R>) -> bool {
  forwarder(app).is_some_and(|f| f.status()["pending"] == serde_json::Value::Bool(true))
}

fn forwarder<R: Runtime>(app: &AppHandle<R>) -> Option<Arc<Forwarder>> {
  app.try_state::<WalletState>().map(|s| s.0.clone())
}

/// The envelope signer's address for the web server's environment.
pub fn signer_address<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
  forwarder(app).map(|f| f.signer_address())
}

/// deeplink.rs: the JSON of a `<scheme>://wallet?data=` link.
pub fn receive_return<R: Runtime>(app: &AppHandle<R>, data: &Value) {
  match forwarder(app) {
    Some(f) => {
      #[cfg(feature = "auto-install")]
      f.receive_return_guarded(data, super::updater::wallet_call(app));
      #[cfg(not(feature = "auto-install"))]
      f.receive_return(data);
    }
    None => crate::web_server::log_host(app, "wallet forwarding: not set up, dropped a link"),
  }
}

/// auth.rs: profiles or sessions changed (sign-in, sign-out, switch, token
/// removal). Cancels a pending request that no longer matches the signed-in
/// active profile. Reads the credential store, so it runs off the caller.
pub fn session_changed<R: Runtime>(app: &AppHandle<R>) {
  if let Some(f) = forwarder(app) {
    // At once: a request being started now must not record under the old
    // session. The cancel check reads the credential store, so it runs off
    // the caller.
    f.note_session_change();
    tauri::async_runtime::spawn_blocking(move || f.session_changed());
  }
}

/// A new document in the main window cannot receive an earlier request's
/// answer: cancel it.
pub fn page_hooks_plugin<R: Runtime>() -> TauriPlugin<R> {
  tauri::plugin::Builder::new("desktop-wallet")
    .on_page_load(|webview, payload| {
      if payload.event() == PageLoadEvent::Started && webview.label() == crate::window::MAIN_LABEL {
        if let Some(f) = forwarder(webview.app_handle()) {
          f.page_changed();
        }
      }
    })
    .build()
}

/// The sign-in bridge's gate: only the main window, while it shows
/// http://localhost:<app port> (the capability already limits the origin).
fn ensure_main_page<R: Runtime>(app: &AppHandle<R>, webview: &Webview<R>) -> Result<(), String> {
  // The tracked top-level URL, never `webview.url()` (see window::TopUrl).
  if webview.label() == crate::window::MAIN_LABEL && crate::window::main_window_at_app(app) {
    Ok(())
  } else {
    Err(DENIED.to_owned())
  }
}

fn require<R: Runtime>(app: &AppHandle<R>, webview: &Webview<R>) -> Result<Arc<Forwarder>, String> {
  ensure_main_page(app, webview)?;
  forwarder(app).ok_or_else(|| DENIED.to_owned())
}

/// `window.desktopWallet.request({ method, params, address, chainId })`.
/// Resolves with `{ ok: true, value }` or `{ ok: false, code, reason }`.
#[tauri::command]
pub async fn wallet_request<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
  request: Option<Value>,
) -> Result<Value, String> {
  let f = require(&app, &webview)?;
  let request = request.unwrap_or(Value::Null);
  #[cfg(feature = "auto-install")]
  let Some(call) = super::updater::wallet_call(&app) else {
    return Ok(contract::BridgeResponse::fail(BridgeCode::Busy, "update-in-progress").to_value());
  };
  let response = tauri::async_runtime::spawn_blocking(move || {
    // Keep the reservation even if the webview stops waiting for this task.
    #[cfg(feature = "auto-install")]
    let _call = call;
    f.request(&request)
  })
  .await
  .unwrap_or_else(|_| contract::BridgeResponse::fail(BridgeCode::Failed, "internal"));
  Ok(response.to_value())
}

/// `window.desktopWallet.cancel()`.
#[tauri::command]
pub fn wallet_request_cancel<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
) -> Result<(), String> {
  require(&app, &webview)?.cancel();
  Ok(())
}

/// `window.desktopWallet.reopen()`: true when a request was pending.
#[tauri::command]
pub async fn wallet_request_reopen<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
) -> Result<bool, String> {
  let f = require(&app, &webview)?;
  Ok(
    tauri::async_runtime::spawn_blocking(move || f.reopen())
      .await
      .unwrap_or(false),
  )
}

/// `window.desktopWallet.status()`.
#[tauri::command]
pub async fn wallet_request_status<R: Runtime>(
  app: AppHandle<R>,
  acknowledged: Option<String>,
  webview: Webview<R>,
) -> Result<Value, String> {
  let f = require(&app, &webview)?;
  tauri::async_runtime::spawn_blocking(move || {
    let mut status = f.status();
    if let Some(hash) = acknowledged {
      // A new request may already be waiting. Only the matching hash in
      // the active profile can be acknowledged.
      let _ = super::auth::active_transaction(&app, Some(&hash));
    } else if status["pending"] == false {
      if let Some(event) = super::auth::active_transaction(&app, None) {
        status["lastTransaction"] = event;
      }
    }
    status
  })
  .await
  .map_err(|_| "Cannot read wallet status".to_owned())
}

/// `window.desktopWallet.capabilities()`:
/// `{ version: 1, methods, context, transactionRules, safeTx,
/// networkSignatures }`.
#[tauri::command]
pub fn wallet_capabilities<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
) -> Result<Value, String> {
  require(&app, &webview)?;
  Ok(Forwarder::capabilities())
}
