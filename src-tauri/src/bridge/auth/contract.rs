// OWNER: bridge-auth
//
// The window.nativeAuth wire contract, ported from the Electron app
// (6529-core electron-src/index.ts, shared/connection-device-setup.ts,
// electron-src/native-auth-session.ts): request validation, API request
// bodies, response validation and the shaping that keeps the native refresh
// token away from the page. Pure functions; no I/O.
//
// Validation mirrors the JavaScript checks exactly: a key that is absent is
// `undefined`; `null` is only accepted where Electron accepts it.

use serde_json::{json, Map, Value};

pub type Obj = Map<String, Value>;

pub const DESKTOP: &str = "desktop";
pub const NATIVE: &str = "native";

/// Errors with the same messages Electron throws.
pub mod msg {
  pub const INVALID_LOGIN_REQUEST: &str = "Invalid native session login request";
  pub const INVALID_REFRESH_REQUEST: &str = "Invalid native session refresh request";
  pub const INVALID_SHARE_REQUEST: &str = "Invalid native connection share request";
  pub const INVALID_LEGACY_SHARE_REQUEST: &str = "Invalid legacy desktop connection share request";
  pub const INVALID_REDEEM_REQUEST: &str = "Invalid native connection share redeem request";
  pub const INVALID_LOGOUT_REQUEST: &str = "Invalid native session logout request";
  pub const INVALID_REMOVE_REQUEST: &str = "Invalid native refresh token removal request";
  pub const INVALID_LOGIN_RESPONSE: &str = "Invalid native session login response";
  pub const LOGIN_CLIENT_TYPE_MISMATCH: &str = "Native session login response client type mismatch";
  pub const LOGIN_ADDRESS_MISMATCH: &str = "Native session login response address mismatch";
  pub const INVALID_REFRESH_RESPONSE: &str = "Invalid native session refresh response";
  pub const REFRESH_CLIENT_TYPE_MISMATCH: &str =
    "Native session refresh response client type mismatch";
  pub const REFRESH_ADDRESS_MISMATCH: &str = "Native session refresh response address mismatch";
  pub const INVALID_SHARE_RESPONSE: &str = "Invalid native connection share response";
  pub const SHARE_CLIENT_TYPE_MISMATCH: &str =
    "Native connection share response client type mismatch";
  pub const INVALID_LEGACY_SHARE_RESPONSE: &str =
    "Invalid legacy desktop connection share response";
  pub const INVALID_REDEEM_RESPONSE: &str = "Invalid native connection share redeem response";
  pub const REDEEM_CLIENT_TYPE_MISMATCH: &str =
    "Native connection share redeem client type mismatch";
  pub const INVALID_SESSION: &str = "Invalid session";
  pub const STORAGE_UNAVAILABLE: &str = "Native auth secure storage is unavailable";
  pub const INVALID_TOKEN_ADDRESS: &str = "Invalid native auth refresh token address";
}

// ---------------------------------------------------------------------------
// Field checks (JavaScript semantics)

fn obj(value: &Value) -> Option<&Obj> {
  value.as_object()
}

fn is_client_type(value: Option<&Value>) -> bool {
  matches!(value.and_then(Value::as_str), Some(NATIVE | DESKTOP))
}

/// `undefined` or a client type.
fn optional_client_type(record: &Obj, key: &str) -> bool {
  match record.get(key) {
    None => true,
    v => is_client_type(v),
  }
}

/// A string with `length > 0`.
fn non_empty_string(record: &Obj, key: &str) -> bool {
  record
    .get(key)
    .and_then(Value::as_str)
    .is_some_and(|s| !s.is_empty())
}

/// `undefined`, `null` or a string.
fn optional_nullable_string(record: &Obj, key: &str) -> bool {
  matches!(
    record.get(key),
    None | Some(Value::Null) | Some(Value::String(_))
  )
}

fn string_or_null(record: &Obj, key: &str) -> bool {
  matches!(record.get(key), Some(Value::Null) | Some(Value::String(_)))
}

fn is_string(record: &Obj, key: &str) -> bool {
  matches!(record.get(key), Some(Value::String(_)))
}

/// `client_type` and `client_address` are both absent, or both valid.
fn optional_source_proof(record: &Obj) -> bool {
  if !record.contains_key("client_type") && !record.contains_key("client_address") {
    return true;
  }
  is_client_type(record.get("client_type")) && non_empty_string(record, "client_address")
}

/// shared/connection-device-setup.ts: ciphertext only, bounded and versioned:
/// `^v1\.[A-Za-z0-9_-]{16}\.[A-Za-z0-9_-]+$`, at most 32768 characters.
pub fn is_encrypted_connection_device_setup(value: &Value) -> bool {
  let Some(s) = value.as_str() else {
    return false;
  };
  if s.len() > 32_768 {
    return false;
  }
  let Some(rest) = s.strip_prefix("v1.") else {
    return false;
  };
  let Some((iv, data)) = rest.split_once('.') else {
    return false;
  };
  let token_char = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
  iv.len() == 16 && iv.chars().all(token_char) && !data.is_empty() && data.chars().all(token_char)
}

fn str_field(record: &Obj, key: &str) -> Option<String> {
  record.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn access_token_of(record: &Obj) -> Option<String> {
  str_field(record, "access_token")
}

// ---------------------------------------------------------------------------
// Requests

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginRequest {
  pub client_type: String,
  pub server_signature: String,
  pub client_signature: String,
  pub client_address: String,
  pub role: Option<String>,
}

/// `{ client_type?, client_address }` for refresh and refresh-token removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionKeyRequest {
  pub client_type: String,
  pub client_address: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceProof {
  pub client_type: String,
  pub client_address: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRequest {
  pub access_token: Option<String>,
  pub target_client_type: String,
  pub encrypted_device_setup: Option<String>,
  pub source: Option<SourceProof>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyShareRequest {
  pub access_token: Option<String>,
  pub source: Option<SourceProof>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedeemRequest {
  pub access_token: Option<String>,
  pub connection_share_code: String,
  pub target_client_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogoutRequest {
  pub session: SessionKeyRequest,
  pub access_token: Option<String>,
  pub all_sessions: bool,
}

fn client_type_or_desktop(record: &Obj) -> String {
  str_field(record, "client_type").unwrap_or_else(|| DESKTOP.to_owned())
}

fn target_or_native(record: &Obj) -> String {
  str_field(record, "target_client_type").unwrap_or_else(|| NATIVE.to_owned())
}

/// Electron's `getNativeConnectionShareSourceProof` selection: present only
/// when `client_type` is given (`client_address` must then be a string).
fn source_proof_of(
  record: &Obj,
  invalid: &'static str,
) -> Result<Option<SourceProof>, &'static str> {
  match str_field(record, "client_type") {
    None => Ok(None),
    Some(client_type) => match str_field(record, "client_address") {
      Some(client_address) => Ok(Some(SourceProof {
        client_type,
        client_address,
      })),
      None => Err(invalid),
    },
  }
}

pub fn parse_login_request(value: &Value) -> Result<LoginRequest, &'static str> {
  let r = obj(value).ok_or(msg::INVALID_LOGIN_REQUEST)?;
  let valid = optional_client_type(r, "client_type")
    && non_empty_string(r, "server_signature")
    && non_empty_string(r, "client_signature")
    && non_empty_string(r, "client_address")
    && optional_nullable_string(r, "role");
  if !valid {
    return Err(msg::INVALID_LOGIN_REQUEST);
  }
  Ok(LoginRequest {
    client_type: client_type_or_desktop(r),
    server_signature: str_field(r, "server_signature").unwrap_or_default(),
    client_signature: str_field(r, "client_signature").unwrap_or_default(),
    client_address: str_field(r, "client_address").unwrap_or_default(),
    role: str_field(r, "role"),
  })
}

fn parse_session_key(
  value: &Value,
  invalid: &'static str,
) -> Result<SessionKeyRequest, &'static str> {
  let r = obj(value).ok_or(invalid)?;
  if !(optional_client_type(r, "client_type") && non_empty_string(r, "client_address")) {
    return Err(invalid);
  }
  Ok(SessionKeyRequest {
    client_type: client_type_or_desktop(r),
    client_address: str_field(r, "client_address").unwrap_or_default(),
  })
}

pub fn parse_refresh_request(value: &Value) -> Result<SessionKeyRequest, &'static str> {
  parse_session_key(value, msg::INVALID_REFRESH_REQUEST)
}

pub fn parse_remove_request(value: &Value) -> Result<SessionKeyRequest, &'static str> {
  parse_session_key(value, msg::INVALID_REMOVE_REQUEST)
}

pub fn parse_logout_request(value: &Value) -> Result<LogoutRequest, &'static str> {
  let session = parse_session_key(value, msg::INVALID_LOGOUT_REQUEST)?;
  let r = obj(value).ok_or(msg::INVALID_LOGOUT_REQUEST)?;
  let Some(all_sessions) = r.get("all_sessions").and_then(Value::as_bool) else {
    return Err(msg::INVALID_LOGOUT_REQUEST);
  };
  if !optional_nullable_string(r, "access_token") {
    return Err(msg::INVALID_LOGOUT_REQUEST);
  }
  Ok(LogoutRequest {
    session,
    access_token: access_token_of(r),
    all_sessions,
  })
}

pub fn parse_share_request(value: &Value) -> Result<ShareRequest, &'static str> {
  let r = obj(value).ok_or(msg::INVALID_SHARE_REQUEST)?;
  let setup_ok = match r.get("encrypted_device_setup") {
    None => true,
    Some(v) => is_encrypted_connection_device_setup(v),
  };
  let valid = setup_ok
    && optional_nullable_string(r, "access_token")
    && optional_source_proof(r)
    && optional_client_type(r, "target_client_type");
  if !valid {
    return Err(msg::INVALID_SHARE_REQUEST);
  }
  Ok(ShareRequest {
    access_token: access_token_of(r),
    target_client_type: target_or_native(r),
    encrypted_device_setup: str_field(r, "encrypted_device_setup"),
    source: source_proof_of(r, msg::INVALID_SHARE_REQUEST)?,
  })
}

pub fn parse_legacy_share_request(value: &Value) -> Result<LegacyShareRequest, &'static str> {
  let r = obj(value).ok_or(msg::INVALID_LEGACY_SHARE_REQUEST)?;
  if !(optional_nullable_string(r, "access_token") && optional_source_proof(r)) {
    return Err(msg::INVALID_LEGACY_SHARE_REQUEST);
  }
  Ok(LegacyShareRequest {
    access_token: access_token_of(r),
    // Electron reports this case with the generic share message.
    source: source_proof_of(r, msg::INVALID_SHARE_REQUEST)?,
  })
}

pub fn parse_redeem_request(value: &Value) -> Result<RedeemRequest, &'static str> {
  let r = obj(value).ok_or(msg::INVALID_REDEEM_REQUEST)?;
  let valid = optional_nullable_string(r, "access_token")
    && non_empty_string(r, "connection_share_code")
    && optional_client_type(r, "target_client_type");
  if !valid {
    return Err(msg::INVALID_REDEEM_REQUEST);
  }
  Ok(RedeemRequest {
    access_token: access_token_of(r),
    connection_share_code: str_field(r, "connection_share_code").unwrap_or_default(),
    target_client_type: target_or_native(r),
  })
}

// ---------------------------------------------------------------------------
// API request bodies

pub fn login_body(req: &LoginRequest) -> Value {
  let mut body = json!({
    "client_type": req.client_type,
    "server_signature": req.server_signature,
    "client_signature": req.client_signature,
    "client_address": req.client_address,
  });
  if let Some(role) = &req.role {
    body["role"] = json!(role);
  }
  body
}

pub fn refresh_body(req: &SessionKeyRequest, refresh_token: &str) -> Value {
  json!({
    "client_type": req.client_type,
    "client_address": req.client_address,
    "native_refresh_token": refresh_token,
  })
}

pub fn logout_body(req: &LogoutRequest, refresh_token: &str) -> Value {
  json!({
    "client_type": req.session.client_type,
    "client_address": req.session.client_address,
    "native_refresh_token": refresh_token,
    "all_sessions": req.all_sessions,
  })
}

/// `{ client_type, client_address, native_refresh_token }`, or `{}` without a
/// source proof.
pub fn source_proof_body(source: Option<(&SourceProof, &str)>) -> Obj {
  let mut body = Obj::new();
  if let Some((proof, token)) = source {
    body.insert("client_type".into(), json!(proof.client_type));
    body.insert("client_address".into(), json!(proof.client_address));
    body.insert("native_refresh_token".into(), json!(token));
  }
  body
}

pub fn share_body(req: &ShareRequest, source: Obj) -> Value {
  let mut body = Obj::new();
  body.insert("target_client_type".into(), json!(req.target_client_type));
  if let Some(setup) = &req.encrypted_device_setup {
    body.insert("encrypted_device_setup".into(), json!(setup));
  }
  body.extend(source);
  Value::Object(body)
}

pub fn redeem_body(req: &RedeemRequest) -> Value {
  json!({
    "connection_share_code": req.connection_share_code,
    "target_client_type": req.target_client_type,
  })
}

// ---------------------------------------------------------------------------
// Responses

/// `NativeSessionLoginResponse` (login, refresh and redeem).
pub fn is_session_response(value: &Value) -> bool {
  let Some(r) = obj(value) else {
    return false;
  };
  let setup_ok = match r.get("encrypted_device_setup") {
    None | Some(Value::Null) => true,
    Some(v) => is_encrypted_connection_device_setup(v),
  };
  is_client_type(r.get("client_type"))
    && is_string(r, "address")
    && string_or_null(r, "role")
    && is_string(r, "access_token")
    && is_string(r, "access_token_expires_at")
    && is_string(r, "native_refresh_token")
    && is_string(r, "refresh_token_expires_at")
    && setup_ok
}

pub fn is_share_response(value: &Value) -> bool {
  let Some(r) = obj(value) else {
    return false;
  };
  is_string(r, "connection_share_code")
    && is_string(r, "expires_at")
    && is_string(r, "address")
    && string_or_null(r, "role")
    && is_client_type(r.get("target_client_type"))
    && is_string(r, "deep_link_path")
}

pub fn is_legacy_share_response(value: &Value) -> bool {
  let Some(r) = obj(value) else {
    return false;
  };
  is_string(r, "refresh_token")
    && is_string(r, "address")
    && string_or_null(r, "role")
    && is_string(r, "deep_link_path")
}

/// Field of a response already validated by one of the checks above.
pub fn field<'a>(value: &'a Value, key: &str) -> &'a str {
  value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Electron's `address.trim().toLowerCase()` comparison.
pub fn same_address(a: &str, b: &str) -> bool {
  a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// `sanitizeNativeSessionResponse`: every field the API returned, with
/// `native_refresh_token` replaced by "".
pub fn sanitize_session_response(mut value: Value) -> Value {
  if let Some(r) = value.as_object_mut() {
    r.insert("native_refresh_token".into(), json!(""));
  }
  value
}

/// Plain-data API failure (`shared/native-auth-result.ts` NativeAuthFailure).
pub fn api_failure(status: u16, message: &str, retry_after: Option<&str>) -> Value {
  let mut failure = json!({
    "kind": "native-auth-api-error",
    "status": status,
    "message": message,
  });
  if let Some(retry_after) = retry_after.filter(|r| !r.is_empty()) {
    failure["retryAfter"] = json!(retry_after);
  }
  failure
}
