// OWNER: bridge-auth
//
// window.nativeAuth (bridge-js/10-native-auth.js): Desktop sign-in with
// client_type=desktop (session v2). The host calls the 6529 API itself, keeps
// refresh tokens in the OS credential store and never returns them to the
// page. Same methods, arguments, results and errors as the Electron app's
// preload bridge (6529-core electron-src/preload.ts `nativeAuth`).
//
// Layout:
// - auth/contract.rs  request validation, API bodies, response checks, shaping
// - auth/api.rs       HTTP to the API (ureq + rustls), endpoint resolution
// - auth/secrets.rs   OS credential store behind a trait (+ in-memory store)
// - auth/profiles.rs  saved Desktop profiles (encrypted, key in the store)
// - auth/service.rs   the behaviour, synchronous, testable without Tauri
// - this file         Tauri commands, caller checks, error mapping
//
// Errors: commands reject with a plain message string, which the bridge JS
// turns into an `Error`. `sessionRefresh` resolves API failures as data
// (`{ kind: "native-auth-api-error", status, message, retryAfter? }`), which
// the website's `unwrapNativeAuthResult` turns into a status-aware error, as
// with Electron's `serializeNativeAuthResult`.

mod api;
mod contract;
#[cfg(test)]
mod mock_api;
mod profiles;
mod secrets;
mod service;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use serde_json::Value;
use tauri::{AppHandle, Manager, Runtime, Webview};

use self::service::{redact_for_log, AuthError, AuthResult, NativeAuth};

/// Debug builds only: `DESKTOP_AUTH_STORE=memory` keeps secrets in memory
/// (lost on exit) instead of the OS credential store.
pub const ENV_AUTH_STORE: &str = "DESKTOP_AUTH_STORE";

struct NativeAuthState(Arc<NativeAuth>);

/// Start-up work for this module. Called once from `bridge::setup`.
pub fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  let web_dir = match std::env::var_os(crate::web_server::ENV_WEB_DIR) {
    Some(dir) => Some(std::path::PathBuf::from(dir)),
    None => app
      .path()
      .resource_dir()
      .ok()
      .map(|r| r.join(crate::web_server::RESOURCE_WEB_DIR)),
  };
  let runtime_config = web_dir.as_deref().and_then(api::read_runtime_config);
  let env_override = std::env::var(api::ENV_API_ENDPOINT).ok();
  let endpoint = api::resolve_endpoint(env_override.as_deref(), runtime_config.as_deref());
  match &endpoint {
    Ok((base, source)) => crate::web_server::log_host(
      app,
      &format!("native auth: API endpoint {base} (from {source:?})"),
    ),
    Err(err) => crate::web_server::log_host(app, &format!("native auth: no API endpoint: {err}")),
  }
  let api = endpoint.map(|(base, _)| api::ApiClient::new(base));

  let secrets: Arc<dyn secrets::SecretStore> = match std::env::var(ENV_AUTH_STORE).as_deref() {
    Ok("memory") if cfg!(debug_assertions) => {
      crate::web_server::log_host(app, "native auth: in-memory credential store (debug)");
      Arc::new(secrets::MemoryStore::new())
    }
    _ => {
      // Per build and per instance (see `credential_service`). Nothing is
      // read from the former fixed service name: no real users had it.
      let service = secrets::credential_service(&app.config().identifier);
      crate::web_server::log_host(app, &format!("native auth: credential service {service}"));
      Arc::new(secrets::KeyringStore::new(service))
    }
  };
  let data_dir = app.path().app_data_dir()?;
  app.manage(NativeAuthState(Arc::new(NativeAuth::new(
    api, secrets, &data_dir,
  ))));
  Ok(())
}

/// wallet-forwarding: the signed-in active profile's address while the host
/// holds a Desktop session for it. Reads the credential store (blocking).
pub fn active_session_address<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
  app
    .try_state::<NativeAuthState>()?
    .0
    .active_session_address()
}

pub(super) fn save_transaction<R: Runtime>(app: &AppHandle<R>, address: &str, event: Value) {
  let saved = app.try_state::<NativeAuthState>().and_then(|auth| {
    auth
      .0
      .transaction(address, profiles::Transaction::Save(event))
      .ok()
      .flatten()
  });
  if saved.is_none() {
    crate::web_server::log_host(app, "wallet: could not save the transaction result");
  }
}

pub(super) fn active_transaction<R: Runtime>(
  app: &AppHandle<R>,
  acknowledged: Option<&str>,
) -> Option<Value> {
  let auth = app.try_state::<NativeAuthState>()?;
  let active = auth.0.active_session_address()?;
  let operation = acknowledged.map_or(
    profiles::Transaction::Read,
    profiles::Transaction::Acknowledge,
  );
  let event = auth.0.transaction(&active, operation).ok()??;
  (auth.0.active_session_address().as_deref() == Some(active.as_str())).then_some(event)
}

/// Only the main window, while it shows http://localhost:<app port>, may call
/// these commands (Electron's `isMainRenderer`). The capability already limits
/// them to the main window at http://localhost:*; this pins the exact port.
fn ensure_main_page<R: Runtime>(
  app: &AppHandle<R>,
  webview: &Webview<R>,
  denied: &str,
) -> Result<(), String> {
  let is_main = webview.label() == crate::window::MAIN_LABEL;
  // The tracked top-level URL, never `webview.url()` (see window::TopUrl).
  let at_app = crate::window::main_window_at_app(app);
  if is_main && at_app {
    Ok(())
  } else {
    Err(denied.to_owned())
  }
}

const DENIED: &str = "6529 Desktop sign-in is unavailable to this page";
const PROFILES_DENIED: &str = "Desktop profile storage is unavailable to this frame";

/// Runs one service call on a blocking thread (the HTTP client and the
/// credential store block).
async fn run<R, T, F>(app: &AppHandle<R>, name: &'static str, f: F) -> AuthResult<T>
where
  R: Runtime,
  T: Send + 'static,
  F: FnOnce(&NativeAuth) -> AuthResult<T> + Send + 'static,
{
  let auth = app.state::<NativeAuthState>().0.clone();
  let result = tauri::async_runtime::spawn_blocking(move || f(&auth))
    .await
    .unwrap_or_else(|_| Err(AuthError::Message("Native auth request failed".into())));
  if let Err(err) = &result {
    let detail = match err {
      AuthError::Api { status, .. } => format!("API status {status}"),
      AuthError::Message(m) => redact_for_log(m),
    };
    crate::web_server::log_host(app, &format!("native auth: {name} failed: {detail}"));
  }
  result
}

fn reject<T>(result: AuthResult<T>) -> Result<T, String> {
  result.map_err(|e| e.message().to_owned())
}

fn arg(value: Option<Value>) -> Value {
  value.unwrap_or(Value::Null)
}

#[tauri::command]
pub async fn native_auth_is_available<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
) -> Result<bool, String> {
  ensure_main_page(&app, &webview, DENIED)?;
  reject(run(&app, "isAvailable", |a| Ok(a.is_available())).await)
}

/// Electron shows its main window here. The 6529 Desktop window is visible
/// from creation, so this only acknowledges the call.
#[tauri::command]
pub async fn native_auth_profiles_ready<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
) -> Result<(), String> {
  ensure_main_page(&app, &webview, PROFILES_DENIED)?;
  reject(run(&app, "profilesReady", |a| a.backend().map(|_| ())).await)
}

/// Restarts the app after a failed profile restore (Electron restarts because
/// macOS Safe Storage can cache a failed keychain lookup per process).
#[tauri::command]
pub async fn native_auth_restart_profile_restore<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
) -> Result<(), String> {
  ensure_main_page(&app, &webview, PROFILES_DENIED)?;
  reject(run(&app, "restartProfileRestore", |a| a.check_restart_allowed()).await)?;
  crate::web_server::log_host(
    &app,
    "native auth: restarting after a failed profile restore",
  );
  #[cfg(all(target_os = "linux", feature = "auto-install"))]
  if crate::updates::auto::linux::running().is_ok() {
    app.exit(tauri::RESTART_EXIT_CODE);
    return Ok(());
  }
  app.request_restart();
  Ok(())
}

#[tauri::command]
pub async fn native_auth_restore_profiles<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
  state: Option<Value>,
) -> Result<Value, String> {
  ensure_main_page(&app, &webview, PROFILES_DENIED)?;
  let state = arg(state);
  let result = reject(run(&app, "restoreProfiles", move |a| a.restore_profiles(&state)).await);
  crate::bridge::wallet::session_changed(&app);
  result
}

#[tauri::command]
pub async fn native_auth_save_profiles<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
  state: Option<Value>,
) -> Result<(), String> {
  ensure_main_page(&app, &webview, PROFILES_DENIED)?;
  let state = arg(state);
  let result = reject(run(&app, "saveProfiles", move |a| a.save_profiles(&state)).await);
  crate::bridge::wallet::session_changed(&app);
  result
}

#[tauri::command]
pub async fn native_auth_remove_refresh_token<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
  request: Option<Value>,
) -> Result<(), String> {
  ensure_main_page(&app, &webview, DENIED)?;
  let request = arg(request);
  let result = reject(
    run(&app, "removeRefreshToken", move |a| {
      a.remove_refresh_token(&request)
    })
    .await,
  );
  crate::bridge::wallet::session_changed(&app);
  result
}

#[tauri::command]
pub async fn native_auth_session_login<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
  request: Option<Value>,
) -> Result<Value, String> {
  ensure_main_page(&app, &webview, DENIED)?;
  let request = arg(request);
  reject(run(&app, "sessionLogin", move |a| a.session_login(&request)).await)
}

/// API failures resolve as `NativeAuthFailure` data; other failures reject.
#[tauri::command]
pub async fn native_auth_session_refresh<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
  request: Option<Value>,
) -> Result<Value, String> {
  ensure_main_page(&app, &webview, DENIED)?;
  let request = arg(request);
  serialize_result(run(&app, "sessionRefresh", move |a| a.session_refresh(&request)).await)
}

/// `serializeNativeAuthResult`.
fn serialize_result(result: AuthResult<Value>) -> Result<Value, String> {
  match result {
    Ok(value) => Ok(value),
    Err(AuthError::Api {
      status,
      message,
      retry_after,
    }) => Ok(contract::api_failure(
      status,
      &message,
      retry_after.as_deref(),
    )),
    Err(AuthError::Message(message)) => Err(message),
  }
}

#[tauri::command]
pub async fn native_auth_connection_share<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
  request: Option<Value>,
) -> Result<Value, String> {
  ensure_main_page(&app, &webview, DENIED)?;
  let request = arg(request);
  reject(
    run(&app, "createConnectionShare", move |a| {
      a.create_connection_share(&request)
    })
    .await,
  )
}

#[tauri::command]
pub async fn native_auth_legacy_desktop_connection_share<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
  request: Option<Value>,
) -> Result<Value, String> {
  ensure_main_page(&app, &webview, DENIED)?;
  let request = arg(request);
  reject(
    run(&app, "createLegacyDesktopConnectionShare", move |a| {
      a.create_legacy_desktop_connection_share(&request)
    })
    .await,
  )
}

#[tauri::command]
pub async fn native_auth_redeem_connection_share<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
  request: Option<Value>,
) -> Result<Value, String> {
  ensure_main_page(&app, &webview, DENIED)?;
  let request = arg(request);
  reject(
    run(&app, "redeemConnectionShare", move |a| {
      a.redeem_connection_share(&request)
    })
    .await,
  )
}

#[tauri::command]
pub async fn native_auth_session_logout<R: Runtime>(
  app: AppHandle<R>,
  webview: Webview<R>,
  request: Option<Value>,
) -> Result<(), String> {
  ensure_main_page(&app, &webview, DENIED)?;
  let request = arg(request);
  let result = reject(run(&app, "sessionLogout", move |a| a.session_logout(&request)).await);
  crate::bridge::wallet::session_changed(&app);
  result
}
