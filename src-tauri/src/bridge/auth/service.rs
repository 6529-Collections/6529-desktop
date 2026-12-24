// OWNER: bridge-auth
//
// The window.nativeAuth behaviour, synchronous and free of Tauri types so it
// can be tested against a mock API and an in-memory credential store. The
// command layer (../auth.rs) runs each call on a blocking thread.
//
// Ported from 6529-core electron-src/index.ts (`nativeSessionLogin`,
// `nativeSessionRefresh`, `nativeCreateConnectionShare`,
// `nativeRedeemConnectionShare`, `nativeSessionLogout`, the refresh-token helpers) and
// electron-src/desktop-profile-storage.ts.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::api::{ApiClient, ApiError};
use super::contract::{self as c, msg};
use super::profiles::ProfileStorage;
use super::secrets::{refresh_token_account, SecretStore};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
  /// The API answered with an error status (`NativeAuthApiError`).
  Api {
    status: u16,
    message: String,
    retry_after: Option<String>,
  },
  /// Any other failure, with Electron's message where it has one.
  Message(String),
}

impl AuthError {
  pub fn message(&self) -> &str {
    match self {
      AuthError::Api { message, .. } | AuthError::Message(message) => message,
    }
  }
}

impl From<ApiError> for AuthError {
  fn from(err: ApiError) -> Self {
    match err {
      ApiError::Status {
        status,
        message,
        retry_after,
      } => AuthError::Api {
        status,
        message,
        retry_after,
      },
      ApiError::Transport(message) => AuthError::Message(message),
    }
  }
}

impl From<&str> for AuthError {
  fn from(message: &str) -> Self {
    AuthError::Message(message.to_owned())
  }
}

impl From<String> for AuthError {
  fn from(message: String) -> Self {
    AuthError::Message(message)
  }
}

pub type AuthResult<T> = Result<T, AuthError>;

pub struct NativeAuth {
  api: Result<ApiClient, String>,
  secrets: Arc<dyn SecretStore>,
  profiles: ProfileStorage,
  /// Refresh tokens already read from the credential store, by account.
  cache: Mutex<HashMap<String, String>>,
  /// One lock per refresh-token account: login, refresh, share, logout and
  /// removal of the same session run one at a time, so a late refresh cannot
  /// restore a token that a logout removed.
  locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
  /// A second request cannot queue another prompt behind the first.
  sharing: Mutex<()>,
  /// wallet-forwarding: the active address of the last profile state the
  /// page restored or saved (lower case), kept in memory only.
  active: Mutex<Option<String>>,
}

impl NativeAuth {
  pub fn new(
    api: Result<ApiClient, String>,
    secrets: Arc<dyn SecretStore>,
    data_dir: &Path,
  ) -> Self {
    Self {
      api,
      profiles: ProfileStorage::new(data_dir, secrets.clone()),
      secrets,
      cache: Mutex::new(HashMap::new()),
      locks: Mutex::new(HashMap::new()),
      sharing: Mutex::new(()),
      active: Mutex::new(None),
    }
  }

  fn api(&self) -> AuthResult<&ApiClient> {
    self.api.as_ref().map_err(|e| AuthError::Message(e.clone()))
  }

  /// The API base URL; also the namespace of every stored secret.
  pub fn backend(&self) -> AuthResult<&str> {
    Ok(self.api()?.base())
  }

  #[cfg(test)]
  pub fn profiles(&self) -> &ProfileStorage {
    &self.profiles
  }

  /// `isAvailable`: whether the OS credential store can hold secrets.
  pub fn is_available(&self) -> bool {
    self.secrets.available()
  }

  fn lock_for(&self, account: &str) -> Arc<Mutex<()>> {
    let mut locks = self.locks.lock().unwrap_or_else(|e| e.into_inner());
    locks.entry(account.to_owned()).or_default().clone()
  }

  fn account(&self, client_type: &str, address: &str) -> AuthResult<String> {
    Ok(refresh_token_account(
      self.backend()?,
      address,
      client_type,
    )?)
  }

  /// Login and redeem create a server-side session whose refresh token must
  /// be stored: check the store first (Electron checks only after the API
  /// call, leaving an orphaned session when storage is unavailable).
  fn require_store(&self) -> AuthResult<()> {
    if self.secrets.available() {
      Ok(())
    } else {
      Err(msg::STORAGE_UNAVAILABLE.into())
    }
  }

  /// `getNativeRefreshTokenForRequest`.
  fn read_token(&self, account: &str) -> AuthResult<String> {
    if !self.secrets.available() {
      return Err(msg::STORAGE_UNAVAILABLE.into());
    }
    if let Some(token) = self
      .cache
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .get(account)
    {
      return Ok(token.clone());
    }
    match self.secrets.get(account)? {
      Some(token) if !token.is_empty() => {
        self
          .cache
          .lock()
          .unwrap_or_else(|e| e.into_inner())
          .insert(account.to_owned(), token.clone());
        Ok(token)
      }
      _ => Err(msg::INVALID_SESSION.into()),
    }
  }

  /// `setNativeRefreshTokenForSession`: keyed by the response's address and
  /// client type.
  fn store_token(&self, response: &Value) -> AuthResult<()> {
    if !self.secrets.available() {
      return Err(msg::STORAGE_UNAVAILABLE.into());
    }
    let account = self.account(
      c::field(response, "client_type"),
      c::field(response, "address"),
    )?;
    let token = c::field(response, "native_refresh_token");
    let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
    if cache.get(&account).map(String::as_str) == Some(token) {
      return Ok(());
    }
    self.secrets.set(&account, token)?;
    cache.insert(account, token.to_owned());
    Ok(())
  }

  fn delete_token(&self, account: &str) -> AuthResult<()> {
    self
      .cache
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .remove(account);
    Ok(self.secrets.delete(account)?)
  }

  /// `hasSession` for profile retention. A credential-store read error keeps
  /// the profile: dropping it would lose the saved account for good, while a
  /// stale entry only fails its next refresh.
  fn has_desktop_session(&self, address: &str) -> bool {
    let Ok(account) = self.account(c::DESKTOP, address) else {
      return false;
    };
    if self
      .cache
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .contains_key(&account)
    {
      return true;
    }
    !matches!(self.secrets.get(&account), Ok(None))
  }

  // -------------------------------------------------------------------------
  // window.nativeAuth

  /// `sessionLogin(request)`.
  pub fn session_login(&self, request: &Value) -> AuthResult<Value> {
    let req = c::parse_login_request(request)?;
    let account = self.account(&req.client_type, &req.client_address)?;
    self.require_store()?;
    let lock = self.lock_for(&account);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let response = self
      .api()?
      .post("auth/session-login", &c::login_body(&req), None, true)?;
    if !c::is_session_response(&response) {
      return Err(msg::INVALID_LOGIN_RESPONSE.into());
    }
    if c::field(&response, "client_type") != req.client_type {
      return Err(msg::LOGIN_CLIENT_TYPE_MISMATCH.into());
    }
    if !c::same_address(c::field(&response, "address"), &req.client_address) {
      return Err(msg::LOGIN_ADDRESS_MISMATCH.into());
    }
    self.store_token(&response)?;
    Ok(c::sanitize_session_response(response))
  }

  /// `sessionRefresh(request)`: rotates the stored refresh token.
  pub fn session_refresh(&self, request: &Value) -> AuthResult<Value> {
    let req = c::parse_refresh_request(request)?;
    let account = self.account(&req.client_type, &req.client_address)?;
    let lock = self.lock_for(&account);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let token = self.read_token(&account)?;
    let response = self.api()?.post(
      "auth/session-refresh",
      &c::refresh_body(&req, &token),
      None,
      true,
    )?;
    if !c::is_session_response(&response) {
      return Err(msg::INVALID_REFRESH_RESPONSE.into());
    }
    if c::field(&response, "client_type") != req.client_type {
      return Err(msg::REFRESH_CLIENT_TYPE_MISMATCH.into());
    }
    if !c::same_address(c::field(&response, "address"), &req.client_address) {
      return Err(msg::REFRESH_ADDRESS_MISMATCH.into());
    }
    self.store_token(&response)?;
    Ok(c::sanitize_session_response(response))
  }

  /// Runs `f` with the source proof body (`{}` or the stored session's
  /// `client_type`, `client_address`, `native_refresh_token`), holding that
  /// session's lock.
  fn with_source_proof<T>(
    &self,
    source: Option<&c::SourceProof>,
    f: impl FnOnce(c::Obj) -> AuthResult<T>,
  ) -> AuthResult<T> {
    match source {
      None => f(c::source_proof_body(None)),
      Some(proof) => {
        let account = self.account(&proof.client_type, &proof.client_address)?;
        let lock = self.lock_for(&account);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let token = self.read_token(&account)?;
        f(c::source_proof_body(Some((proof, &token))))
      }
    }
  }

  /// `createConnectionShare(request)`.
  pub fn create_connection_share(
    &self,
    request: &Value,
    confirm: impl FnOnce(String) -> bool,
  ) -> AuthResult<Value> {
    let req = c::parse_share_request(request)?;
    let _sharing = self
      .sharing
      .try_lock()
      .map_err(|_| "A connection request is already in progress")?;
    let address = self.active_session_address().ok_or(msg::INVALID_SESSION)?;
    if req
      .source
      .as_ref()
      .is_some_and(|source| !c::same_address(&address, &source.client_address))
    {
      return Err(msg::INVALID_SESSION.into());
    }

    // Use only the selected profile and fixed labels in the native dialog.
    // Do not hold the profile or session lock while the user decides.
    let target = match req.target_client_type.as_str() {
      c::DESKTOP => "another computer",
      c::NATIVE => "a mobile device",
      _ => return Err(msg::INVALID_SHARE_REQUEST.into()),
    };
    let setup = if req.encrypted_device_setup.is_some() {
      " This also shares your encrypted device setup."
    } else {
      ""
    };
    if !confirm(format!(
      "Create a sign-in code for {target}?\n\nAccount\n{address}\n\n\
       Anyone with the code can sign in to this account.{setup} Only continue for your own device."
    )) {
      return Err("Connection sharing canceled".into());
    }
    let response = self.with_source_proof(req.source.as_ref(), |source| {
      // The profile may change during the prompt or while waiting for the session lock.
      if self.active_session_address().as_ref() != Some(&address) {
        return Err(msg::INVALID_SESSION.into());
      }
      Ok(self.api()?.post(
        "auth/connection-share",
        &c::share_body(&req, source),
        req.access_token.as_deref(),
        true,
      )?)
    })?;
    if !c::is_share_response(&response) {
      return Err(msg::INVALID_SHARE_RESPONSE.into());
    }
    if c::field(&response, "target_client_type") != req.target_client_type {
      return Err(msg::SHARE_CLIENT_TYPE_MISMATCH.into());
    }
    if !c::same_address(c::field(&response, "address"), &address)
      || self.active_session_address().as_ref() != Some(&address)
    {
      return Err(msg::INVALID_SESSION.into());
    }
    Ok(response)
  }

  /// `redeemConnectionShare(request)`: a new session from a share code.
  pub fn redeem_connection_share(&self, request: &Value) -> AuthResult<Value> {
    let req = c::parse_redeem_request(request)?;
    self.require_store()?;
    let response = self.api()?.post(
      "auth/connection-share/redeem",
      &c::redeem_body(&req),
      req.access_token.as_deref(),
      true,
    )?;
    if !c::is_session_response(&response) {
      return Err(msg::INVALID_REDEEM_RESPONSE.into());
    }
    if c::field(&response, "client_type") != req.target_client_type {
      return Err(msg::REDEEM_CLIENT_TYPE_MISMATCH.into());
    }
    let account = self.account(
      c::field(&response, "client_type"),
      c::field(&response, "address"),
    )?;
    let lock = self.lock_for(&account);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    self.store_token(&response)?;
    Ok(c::sanitize_session_response(response))
  }

  /// `sessionLogout(request)`. After the API accepts the logout the stored
  /// token is also deleted (it is revoked); the page still calls
  /// `removeRefreshToken` afterwards, as with Electron.
  pub fn session_logout(&self, request: &Value) -> AuthResult<()> {
    let req = c::parse_logout_request(request)?;
    let account = self.account(&req.session.client_type, &req.session.client_address)?;
    let lock = self.lock_for(&account);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let token = self.read_token(&account)?;
    self.api()?.post(
      "auth/session-logout",
      &c::logout_body(&req, &token),
      req.access_token.as_deref(),
      false,
    )?;
    self.delete_token(&account)
  }

  /// `removeRefreshToken(request)`.
  pub fn remove_refresh_token(&self, request: &Value) -> AuthResult<()> {
    let req = c::parse_remove_request(request)?;
    let account = self.account(&req.client_type, &req.client_address)?;
    let lock = self.lock_for(&account);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    self.delete_token(&account)
  }

  /// `restoreProfiles(current)`.
  pub fn restore_profiles(&self, current: &Value) -> AuthResult<Value> {
    let backend = self.backend()?.to_owned();
    let mut active = self
      .active
      .lock()
      .map_err(|_| "Profile state unavailable")?;
    let mut state = self
      .profiles
      .restore(&backend, current, &|a| self.has_desktop_session(a))?;
    *active = state.active_address.clone();
    for profile in &mut state.accounts {
      if state.active_address.as_ref() != Some(&profile.address) {
        profile.jwt = None;
      }
    }
    Ok(state.to_value())
  }

  /// `saveProfiles(state)`.
  pub fn save_profiles(&self, state: &Value) -> AuthResult<()> {
    let backend = self.backend()?.to_owned();
    let has_session = |a: &str| self.has_desktop_session(a);
    let mut active = self
      .active
      .lock()
      .map_err(|_| "Profile state unavailable")?;
    let saved = self.profiles.save(&backend, state, &has_session)?;
    *active = saved.active_address;
    Ok(())
  }

  pub fn transaction(
    &self,
    address: &str,
    operation: super::profiles::Transaction<'_>,
  ) -> AuthResult<Option<Value>> {
    Ok(
      self
        .profiles
        .transaction(self.backend()?, address, operation)?,
    )
  }

  /// The caller still checks the session before sending a wallet request.
  pub fn active_session_address(&self) -> Option<String> {
    let active = self
      .active
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .clone()?;
    if !self.secrets.available() || self.backend().is_err() {
      return None;
    }
    let account = self.account(c::DESKTOP, &active).ok()?;
    let cached = self
      .cache
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .contains_key(&account);
    // Stricter than profile retention: a store read error is no session.
    (cached || matches!(self.secrets.get(&account), Ok(Some(t)) if !t.is_empty())).then_some(active)
  }

  /// `restartProfileRestore()` precondition.
  pub fn check_restart_allowed(&self) -> AuthResult<()> {
    if self.profiles.has_restore_failure(self.backend()?) {
      Ok(())
    } else {
      Err("No Desktop profile restore failure requires a restart".into())
    }
  }
}

/// Replaces anything token-like (24+ characters from a token alphabet) for
/// log lines. Log lines never carry request or response bodies; this guards
/// API error texts and store errors.
pub fn redact_for_log(text: &str) -> String {
  let mut out = String::with_capacity(text.len());
  let mut run = String::new();
  let flush = |run: &mut String, out: &mut String| {
    if run.chars().count() >= 24 {
      out.push_str("[redacted]");
    } else {
      out.push_str(run);
    }
    run.clear();
  };
  for ch in text.chars() {
    if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '+' | '/' | '=') {
      run.push(ch);
    } else {
      flush(&mut run, &mut out);
      out.push(ch);
    }
  }
  flush(&mut run, &mut out);
  out
}
