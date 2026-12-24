// OWNER: scaffold (this file); submodules belong to the lanes named in them.
//
// The bridge: the `window.*` objects the website calls (`api`, `nativeAuth`,
// `store`, `notifications`, `updater`, seed-wallet stubs), defined by an
// initialization script on top of Tauri commands.
//
// One mechanism for every lane:
// 1. JS: add `bridge-js/NN-<name>.js`. All files are concatenated at build
//    time in name order into `INIT_SCRIPT` (see build_support/bridge_script.rs).
//    Use the `invoke(cmd, args)` and `listen(event, handler)` helpers from
//    `bridge-js/00-core.js`. Only define your own `window.*` object.
// 2. Rust: write `#[tauri::command]` functions in your module, then list each
//    command in build.rs `APP_COMMANDS`, in lib.rs `generate_handler!`, and
//    as `allow-<name-with-dashes>` in your `permissions/<lane>.toml` set.
// 3. Access: capabilities/main-window.json grants those sets only to the main
//    window and only at http://localhost:*. Navigation is pinned to the app's
//    own port (window.rs), so in practice that is http://localhost:<port>.
//
// Anything running in the page (including third-party scripts the website
// loads) can call these commands, so never return secrets such as refresh
// tokens or private keys to the page.

pub mod auth;
mod confirmation;
pub mod external;
pub mod info;
pub mod nav;
pub mod notifications;
pub mod seed_stubs;
pub mod store;
pub mod updater;
pub mod wallet;

use tauri::AppHandle;

/// The concatenated `bridge-js/*.js`, injected into the main window's main
/// frame before the page's own scripts run. It installs nothing in frames
/// (WebView2 injects it into every frame; WKWebView into the main frame only).
pub const INIT_SCRIPT: &str = include_str!(concat!(env!("OUT_DIR"), "/bridge.js"));

/// Smoke test for the bridge mechanism: proves a command answers at the app
/// origin. JS: `invoke("desktop_ping")`.
#[tauri::command]
pub fn desktop_ping(app: AppHandle) -> serde_json::Value {
  let info = app.package_info();
  serde_json::json!({
    "name": info.name,
    "version": info.version.to_string(),
    "port": crate::web_server::port(&app),
  })
}

/// Calls every bridge module's setup. Lanes put start-up work in their own
/// module's `setup`, not here.
pub fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  auth::setup(app)?;
  store::setup(app)?;
  info::setup(app)?;
  external::setup(app)?;
  nav::setup(app)?;
  notifications::setup(app)?;
  updater::setup(app)?;
  seed_stubs::setup(app)?;
  // wallet-forwarding: the per-start request-signing key, before the web
  // server starts (it gets the key's address).
  wallet::setup(app)?;
  Ok(())
}

#[cfg(test)]
#[path = "../../build_support/bridge_script.rs"]
mod bridge_script;

#[cfg(test)]
mod tests {
  use super::bridge_script::{concat_bridge_sources, read_bridge_dir};

  #[test]
  fn concatenates_in_given_order_with_isolation() {
    let files = vec![
      ("00-core.js".to_string(), "var invoke = 1;\n\n".to_string()),
      ("10-x.js".to_string(), "const x = invoke;".to_string()),
    ];
    let out = concat_bridge_sources(&files);
    let core = out.find("var invoke = 1;").unwrap();
    let x = out.find("const x = invoke;").unwrap();
    assert!(core < x);
    assert!(out.starts_with("// 6529 Desktop bridge."));
    assert!(out.contains("window.location.hostname !== \"localhost\") return;"));
    // Frames get nothing, and that check runs before any bridge file.
    let frame_guard = out.find("if (window.top !== window.self) return;").unwrap();
    assert!(frame_guard < core);
    assert_eq!(out.matches("try {").count(), 2);
    assert!(out.contains("bridge-js/10-x.js failed"));
    assert!(out.trim_end().ends_with("})();"));
  }

  #[test]
  fn reads_only_js_files_sorted() {
    let dir = std::env::temp_dir().join(format!("desktop-6529-bridge-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("sub.js")).unwrap();
    std::fs::write(dir.join("20-b.js"), "b").unwrap();
    std::fs::write(dir.join("00-a.js"), "a").unwrap();
    std::fs::write(dir.join("notes.md"), "x").unwrap();
    let names: Vec<_> = read_bridge_dir(&dir)
      .unwrap()
      .into_iter()
      .map(|f| f.0)
      .collect();
    assert_eq!(names, ["00-a.js", "20-b.js"]);
    std::fs::remove_dir_all(&dir).unwrap();
  }

  #[test]
  fn real_script_defines_window_api() {
    assert!(super::INIT_SCRIPT.contains("bridge-js/00-core.js"));
    assert!(super::INIT_SCRIPT.contains("window.api = {};"));
  }
}
