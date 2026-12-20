// OWNER: scaffold, then orchestrator.

include!("build_support/bridge_script.rs");

/// Every app command the page may call. The app manifest makes each one
/// permission-gated (`allow-<name-with-dashes>`), so a command listed here is
/// still unreachable until a permission set in `permissions/` grants it.
/// Add your lane's commands under your lane's comment only.
const APP_COMMANDS: &[&str] = &[
  // scaffold
  "desktop_ping",
  // bridge-auth
  "native_auth_is_available",
  "native_auth_profiles_ready",
  "native_auth_restart_profile_restore",
  "native_auth_restore_profiles",
  "native_auth_save_profiles",
  "native_auth_remove_refresh_token",
  "native_auth_session_login",
  "native_auth_session_refresh",
  "native_auth_connection_share",
  "native_auth_legacy_desktop_connection_share",
  "native_auth_redeem_connection_share",
  "native_auth_session_logout",
  // bridge-misc
  "store_get",
  "store_set",
  "store_remove",
  "app_get_info",
  "app_open_external",
  "notifications_show",
  "notifications_set_badge",
  "updater_check",
  "updater_download",
  "updater_install",
  "updater_state",
  "updater_set_settings",
  "updater_set_busy",
  // deeplinks
  "deeplink_navigation_ready",
  // engine
  "engine_status",
  // titlebar
  "window_chrome_start_drag",
  "window_chrome_title_bar_double_click",
  "window_chrome_page_ready",
  // wallet-forwarding
  "wallet_request",
  "wallet_request_cancel",
  "wallet_request_reopen",
  "wallet_request_status",
  "wallet_capabilities",
];

fn main() {
  let files = read_bridge_dir(std::path::Path::new("bridge-js")).expect("read bridge-js/");
  for (name, _) in &files {
    println!("cargo:rerun-if-changed=bridge-js/{name}");
  }
  println!("cargo:rerun-if-changed=bridge-js");
  println!("cargo:rerun-if-changed=build_support/bridge_script.rs");
  println!("cargo:rerun-if-changed=src/window_chrome/window-chrome.js");
  let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
  std::fs::write(
    std::path::Path::new(&out_dir).join("bridge.js"),
    concat_bridge_sources(&files),
  )
  .expect("write bridge.js");

  // titlebar: the Windows app manifest declares Windows 8+ support, which
  // layered child windows (the caption buttons) require.
  println!("cargo:rerun-if-changed=windows-app-manifest.xml");
  let windows =
    tauri_build::WindowsAttributes::new().app_manifest(include_str!("windows-app-manifest.xml"));
  tauri_build::try_build(
    tauri_build::Attributes::new()
      .windows_attributes(windows)
      .app_manifest(tauri_build::AppManifest::new().commands(APP_COMMANDS)),
  )
  .expect("tauri build script failed");
}
