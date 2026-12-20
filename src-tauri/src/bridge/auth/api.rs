// OWNER: bridge-auth
//
// Native calls to the 6529 API for window.nativeAuth (Electron's
// `postNativeAuthApi`): POST `<API_ENDPOINT>/api/<endpoint>` with a JSON body,
// an optional `Authorization: Bearer <access token>`, no `Origin` header and a
// 30-second deadline. Failures keep the API status, its `error` text and
// `Retry-After`, never the raw body.
//
// The endpoint comes from the same place the web bundle reads it:
// `<web dir>/main/config/__PUBLIC_RUNTIME.json` `API_ENDPOINT` (Electron reads
// the same file from its app directory). `DESKTOP_API_ENDPOINT` overrides it
// (tests, local development); the default is production.

use std::io::Read as _;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use tauri::Url;

pub const DEFAULT_API_ENDPOINT: &str = "https://api.6529.io";
pub const ENV_API_ENDPOINT: &str = "DESKTOP_API_ENDPOINT";
pub const PUBLIC_RUNTIME_FILE: &str = "main/config/__PUBLIC_RUNTIME.json";
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Largest API response read into memory.
const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
  /// The API answered with a non-2xx status (Electron's `NativeAuthApiError`).
  Status {
    status: u16,
    message: String,
    retry_after: Option<String>,
  },
  /// The request did not complete (network, timeout, unreadable answer).
  Transport(String),
}

/// Where the API base URL came from (logged at start-up).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointSource {
  Env,
  RuntimeConfig,
  Default,
}

/// Picks the API base URL: env override, then the web bundle's public runtime
/// config, then production. Trailing slashes are removed. Only https, or http
/// to a loopback host, is accepted. A runtime config that targets the test
/// backend is refused: that backend needs a staging key, which 6529 Desktop
/// never holds.
pub fn resolve_endpoint(
  env_override: Option<&str>,
  runtime_config: Option<&str>,
) -> Result<(String, EndpointSource), String> {
  if let Some(raw) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
    return Ok((normalize_endpoint(raw)?, EndpointSource::Env));
  }
  if let Some(text) = runtime_config {
    let config: Value =
      serde_json::from_str(text).map_err(|e| format!("public runtime config is not JSON: {e}"))?;
    if config.get("BACKEND_TARGET").and_then(Value::as_str) == Some("test") {
      return Err("the web bundle targets the test backend, which needs a staging API key; 6529 Desktop does not hold one".into());
    }
    return match config.get("API_ENDPOINT").and_then(Value::as_str) {
      Some(raw) => Ok((normalize_endpoint(raw)?, EndpointSource::RuntimeConfig)),
      None => Err("API endpoint is not configured".into()),
    };
  }
  Ok((DEFAULT_API_ENDPOINT.to_owned(), EndpointSource::Default))
}

/// Reads `<web dir>/main/config/__PUBLIC_RUNTIME.json` if it exists.
pub fn read_runtime_config(web_dir: &Path) -> Option<String> {
  std::fs::read_to_string(web_dir.join(PUBLIC_RUNTIME_FILE)).ok()
}

pub fn normalize_endpoint(raw: &str) -> Result<String, String> {
  let trimmed = raw.trim().trim_end_matches('/');
  let url = Url::parse(trimmed).map_err(|_| "API endpoint is not a valid URL".to_owned())?;
  let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
  let ok_scheme = url.scheme() == "https" || (url.scheme() == "http" && loopback);
  if !ok_scheme || !url.username().is_empty() || url.password().is_some() {
    return Err("API endpoint must be https (or http on this computer)".into());
  }
  if url.query().is_some() || url.fragment().is_some() {
    return Err("API endpoint must not have a query or fragment".into());
  }
  Ok(trimmed.to_owned())
}

pub struct ApiClient {
  base: String,
  agent: ureq::Agent,
}

impl ApiClient {
  pub fn new(base: String) -> Self {
    let agent: ureq::Agent = ureq::Agent::config_builder()
      .timeout_global(Some(TIMEOUT))
      .http_status_as_error(false)
      // Tokens travel in the body: never re-send it to a redirect target.
      .max_redirects(0)
      .user_agent(concat!("6529-desktop/", env!("CARGO_PKG_VERSION")))
      .build()
      .into();
    Self { base, agent }
  }

  /// The API base URL, e.g. `https://api.6529.io` (also the storage namespace).
  pub fn base(&self) -> &str {
    &self.base
  }

  /// POST `<base>/api/<endpoint>`. Returns the parsed JSON body (or the text,
  /// or null when empty); with `parse_json = false`, null.
  pub fn post(
    &self,
    endpoint: &str,
    body: &Value,
    access_token: Option<&str>,
    parse_json: bool,
  ) -> Result<Value, ApiError> {
    let url = format!("{}/api/{endpoint}", self.base);
    let mut request = self
      .agent
      .post(&url)
      .header("Content-Type", "application/json");
    // Electron skips blank tokens but sends others unchanged.
    if let Some(token) = access_token.filter(|t| !t.trim().is_empty()) {
      request = request.header("Authorization", format!("Bearer {token}"));
    }
    let payload = serde_json::to_string(body).map_err(|e| ApiError::Transport(e.to_string()))?;
    let mut response = request.send(payload.as_str()).map_err(transport_error)?;

    let status = response.status();
    let retry_after = response
      .headers()
      .get("retry-after")
      .and_then(|v| v.to_str().ok())
      .map(str::to_owned);
    let mut text = String::new();
    response
      .body_mut()
      .as_reader()
      .take(MAX_RESPONSE_BYTES)
      .read_to_string(&mut text)
      .map_err(|_| {
        ApiError::Transport("Network error: could not read the native auth API response".into())
      })?;
    let parsed = if text.is_empty() {
      Value::Null
    } else {
      serde_json::from_str(&text).unwrap_or(Value::String(text))
    };
    if !status.is_success() {
      let message = parsed
        .get("error")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
          status
            .canonical_reason()
            .unwrap_or("Native auth API request failed")
            .to_owned()
        });
      return Err(ApiError::Status {
        status: status.as_u16(),
        message,
        retry_after,
      });
    }
    Ok(if parse_json { parsed } else { Value::Null })
  }
}

/// Transport failures, without URLs, bodies or headers.
fn transport_error(err: ureq::Error) -> ApiError {
  match err {
    ureq::Error::Timeout(_) => ApiError::Transport("Native auth API request timed out".into()),
    ureq::Error::Io(e) => ApiError::Transport(format!(
      "Network error: native auth API request failed ({})",
      e.kind()
    )),
    ureq::Error::HostNotFound => {
      ApiError::Transport("Network error: native auth API host not found".into())
    }
    ureq::Error::ConnectionFailed => {
      ApiError::Transport("Network error: could not connect to the native auth API".into())
    }
    ureq::Error::Tls(_) | ureq::Error::Rustls(_) => {
      ApiError::Transport("Network error: TLS failure talking to the native auth API".into())
    }
    _ => ApiError::Transport("Network error: native auth API request failed".into()),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn endpoint_precedence_and_normalisation() {
    assert_eq!(
      resolve_endpoint(None, None).unwrap(),
      ("https://api.6529.io".to_owned(), EndpointSource::Default)
    );
    let config = r#"{"API_ENDPOINT":"https://api.6529.io/","BACKEND_TARGET":"live"}"#;
    assert_eq!(
      resolve_endpoint(None, Some(config)).unwrap(),
      (
        "https://api.6529.io".to_owned(),
        EndpointSource::RuntimeConfig
      )
    );
    assert_eq!(
      resolve_endpoint(Some("http://127.0.0.1:4100//"), Some(config)).unwrap(),
      ("http://127.0.0.1:4100".to_owned(), EndpointSource::Env)
    );
    assert_eq!(
      resolve_endpoint(Some("  "), None).unwrap().1,
      EndpointSource::Default
    );
  }

  #[test]
  fn endpoint_rejections() {
    for bad in [
      "http://api.6529.io",
      "ftp://x",
      "not a url",
      "https://u:p@api.6529.io",
      "https://api.6529.io/?x=1",
    ] {
      assert!(normalize_endpoint(bad).is_err(), "{bad}");
    }
    assert!(normalize_endpoint("http://localhost:1").is_ok());
    assert!(normalize_endpoint("http://[::1]:1").is_ok());
    assert!(resolve_endpoint(
      None,
      Some(r#"{"BACKEND_TARGET":"test","API_ENDPOINT":"https://api.staging.6529.io"}"#)
    )
    .is_err());
    assert_eq!(
      resolve_endpoint(None, Some("{}")).unwrap_err(),
      "API endpoint is not configured"
    );
  }
}
