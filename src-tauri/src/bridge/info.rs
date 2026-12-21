// OWNER: bridge-misc
//
// window.api.getInfo (bridge-js/21-api-info-external.js): what Electron's
// `get-info` returns, minus local file paths (home, app, user data, logs,
// database, crash dumps). Those served Electron-only screens (logs viewer,
// local DB) that 6529 Desktop does not have, and anything running in the page
// can read this. IPFS is not part of 6529 Desktop: `ipfsStatus` is
// "disabled" and the ports are null, which the website treats as "use the
// remote gateway and upload through the API".
//
// Build-time overrides (set by the web-bundle / packaging lanes):
//   DESKTOP_APP_ENVIRONMENT  production | staging | local (default: production
//                            for release builds, local for debug builds)
//   DESKTOP_BACKEND_TARGET   live | test (default: live)
//
// The deep-link scheme comes from the deep-link plugin config in the Tauri
// config: `localcore6529` in tauri.conf.json (dev and unsigned builds),
// `core6529` only in the production config. Reporting `core6529` from a dev
// build would send wallet return links to an installed Electron app.

use serde_json::{json, Value};
use tauri::AppHandle;

/// Scheme of dev and unsigned builds, and the fallback when the config has
/// no usable deep-link scheme.
pub const LOCAL_SCHEME: &str = "localcore6529";
/// Schemes a build may answer to (as Electron's CORE_SCHEMES).
pub const KNOWN_SCHEMES: [&str; 3] = ["localcore6529", "stagingcore6529", "core6529"];

/// The single known scheme in `plugins.deep-link.desktop.schemes`, else
/// [`LOCAL_SCHEME`]. Same reading as the deeplinks lane's
/// `scheme_from_plugin_config`.
pub fn scheme_from_plugin_config(config: Option<&Value>) -> String {
  let Some(desktop) = config.and_then(|c| c.get("desktop")) else {
    return LOCAL_SCHEME.into();
  };
  let protocols: Vec<&Value> = match desktop {
    Value::Array(list) => list.iter().collect(),
    other => vec![other],
  };
  let schemes: Vec<&str> = protocols
    .iter()
    .filter_map(|p| p.get("schemes")?.as_array())
    .flatten()
    .filter_map(Value::as_str)
    .collect();
  match schemes.as_slice() {
    [one] if KNOWN_SCHEMES.contains(one) => (*one).to_string(),
    _ => LOCAL_SCHEME.into(),
  }
}

/// The deep-link scheme the website builds return links with
/// (`<scheme>://connector?...`).
pub fn scheme(app: &AppHandle) -> String {
  crate::deeplink::scheme(app)
}

/// production, staging or local, like Electron's `environment`.
pub fn environment() -> &'static str {
  match option_env!("DESKTOP_APP_ENVIRONMENT") {
    Some(s) if !s.trim().is_empty() => s,
    _ if cfg!(debug_assertions) => "local",
    _ => "production",
  }
}

/// live or test, like Electron's `backend_target`.
pub fn backend_target() -> &'static str {
  match option_env!("DESKTOP_BACKEND_TARGET") {
    Some("test") => "test",
    _ => "live",
  }
}

/// Node-style platform names, as Electron reports `process.platform`.
pub fn node_platform(os: &str) -> &str {
  match os {
    "windows" => "win32",
    "macos" => "darwin",
    other => other,
  }
}

/// Node-style architecture names, as Electron reports `process.arch`.
pub fn node_arch(arch: &str) -> &str {
  match arch {
    "x86_64" => "x64",
    "x86" => "ia32",
    "aarch64" => "arm64",
    other => other,
  }
}

/// False on Linux (D252: Linux ships without calls, the call buttons hidden).
/// True elsewhere means only that the host does not rule calls out: no call
/// has been made in any build yet, and calls on macOS also need camera and
/// microphone usage strings and entitlements the app does not have yet.
pub const SUPPORTS_CALLS: bool = !cfg!(target_os = "linux");

/// The getInfo payload. Pure, for tests.
pub fn info_payload(
  app_version: &str,
  port: u16,
  scheme: &str,
  webview_version: Option<String>,
) -> Value {
  json!({
    "app_name": "6529 Desktop",
    "app_version": app_version,
    "shell": "tauri",
    "tauri_version": tauri::VERSION,
    "webview_version": webview_version,
    "environment": environment(),
    "backend_target": backend_target(),
    "scheme": scheme,
    "os": node_platform(std::env::consts::OS),
    "arch": node_arch(std::env::consts::ARCH),
    "port": port,
    // auto-update: true only in builds that install their own updates
    // (Cargo feature auto-install, production packaging).
    "supportsInAppUpdates": crate::bridge::updater::supports_in_app_updates(),
    // wallet-forwarding: window.desktopWallet forwards signature requests
    // to the system browser (docs/wallet-forwarding.md). The website enables
    // its browser-wallet connector only when this is true.
    "supportsWalletForwarding": true,
    // Linux (D252): calls need the webview's WebRTC, which the
    // WebKitGTK bundled on Linux is not expected to have (dev/fake-web/
    // media.html reports it); Linux ships without calls. The website has no
    // call controls yet; any it adds must hide when this is false. Camera
    // and microphone requests are denied there too (WebKitGTK's default; wry
    // sets no handler).
    "supportsCalls": SUPPORTS_CALLS,
    "ipfsStatus": "disabled",
    "ipfsPort": Value::Null,
    "ipfsRpcPort": Value::Null,
    "ipfsSwarmPort": Value::Null,
  })
}

/// `window.api.getInfo()`.
#[tauri::command]
pub fn app_get_info(app: AppHandle) -> Value {
  info_payload(
    &app.package_info().version.to_string(),
    crate::web_server::port(&app),
    &scheme(&app),
    tauri::webview_version().ok(),
  )
}

/// Start-up work for this module. Called once from `bridge::setup`.
pub fn setup(_app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn payload_shape() {
    let v = info_payload("0.1.0", 5963, "localcore6529", Some("142.0".into()));
    assert_eq!(v["port"], 5963);
    assert_eq!(v["scheme"], "localcore6529");
    assert_eq!(v["app_version"], "0.1.0");
    assert_eq!(
      v["supportsInAppUpdates"],
      cfg!(all(
        feature = "auto-install",
        any(windows, target_os = "macos")
      ))
    );
    assert_eq!(v["supportsWalletForwarding"], true);
    assert_eq!(v["supportsCalls"], !cfg!(target_os = "linux"));
    assert_eq!(v["ipfsStatus"], "disabled");
    assert!(v["ipfsPort"].is_null());
    assert!(v["ipfsRpcPort"].is_null());
    assert!(v["ipfsSwarmPort"].is_null());
    assert!(["production", "staging", "local"].contains(&v["environment"].as_str().unwrap()));
    assert_eq!(v["backend_target"], "live");
    // No local paths reach the page.
    for key in [
      "home_dir",
      "app_path",
      "user_data_path",
      "logs_path",
      "database_path",
    ] {
      assert!(v.get(key).is_none(), "{key}");
    }
  }

  #[test]
  fn scheme_from_config() {
    let cfg = |v: Value| scheme_from_plugin_config(Some(&v));
    assert_eq!(
      cfg(json!({"desktop": {"schemes": ["localcore6529"]}})),
      "localcore6529"
    );
    assert_eq!(
      cfg(json!({"desktop": [{"schemes": ["core6529"]}]})),
      "core6529"
    );
    // Anything unexpected falls back to the dev scheme, never to core6529.
    assert_eq!(cfg(json!({"desktop": {"schemes": ["evil"]}})), LOCAL_SCHEME);
    assert_eq!(
      cfg(json!({"desktop": {"schemes": ["core6529", "localcore6529"]}})),
      LOCAL_SCHEME
    );
    assert_eq!(cfg(json!({})), LOCAL_SCHEME);
    assert_eq!(scheme_from_plugin_config(None), LOCAL_SCHEME);
  }

  #[test]
  fn dev_build_reports_dev_scheme() {
    // The dev config (tauri.conf.json) is what debug and unsigned builds use.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json");
    let dev: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let scheme = scheme_from_plugin_config(dev["plugins"].get("deep-link"));
    assert_eq!(scheme, LOCAL_SCHEME);
    let v = info_payload("0.1.0", 1, &scheme, None);
    assert_eq!(v["scheme"], "localcore6529");
  }

  #[test]
  fn node_names() {
    assert_eq!(node_platform("windows"), "win32");
    assert_eq!(node_platform("macos"), "darwin");
    assert_eq!(node_platform("linux"), "linux");
    assert_eq!(node_arch("x86_64"), "x64");
    assert_eq!(node_arch("aarch64"), "arm64");
  }
}
