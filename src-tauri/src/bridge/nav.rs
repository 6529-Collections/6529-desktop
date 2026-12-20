// OWNER: bridge-misc
//
// window.api navigation for the custom title bar: goBack, goForward,
// getNavigationState, on/offNavigationStateChange, plus on/offOpenSearch
// (Ctrl/Cmd+F, as Electron's window shortcut).
//
// All of it lives in the page (bridge-js/22-nav.js), on the browser's
// Navigation API (`navigation.canGoBack/canGoForward/back()/forward()` and
// its `currententrychange` event). That sees both full page loads and the
// website's client-side (pushState) navigations, which is what Electron's
// `did-navigate` + `did-navigate-in-page` covered, and it only counts entries
// on the app's own origin, so the built-in start page is never a "back"
// target. No host commands are needed. Where the Navigation API is missing
// (older WKWebView), the script falls back to `history.length` for "back"
// and reports no "forward".
//
// The deep-link half of window.api (onNavigate/offNavigate, navigationReady,
// onWalletConnection) belongs to the deeplinks lane (deeplink.rs); 22-nav.js
// only installs placeholders for them so the title bar never throws.

use tauri::AppHandle;

/// Start-up work for this module. Called once from `bridge::setup`.
pub fn setup(_app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  Ok(())
}
