// OWNER: titlebar.
//
// One integrated title bar, when the page asks for it (docs/titlebar.md).
//
// The page may draw the title strip at the top of the window and let the host
// make it the window's caption ("overlay" mode):
// - macOS: transparent, title-less title bar over full-size content; the
//   system traffic lights sit over the strip at their standard place (the
//   strip is the standard 28 pt title-bar height there). WKWebView has no
//   `app-region`, so the strip's drag and double-click go through two small
//   commands (`window_chrome_start_drag`, `window_chrome_title_bar_double_click`).
// - Windows: the system frame stays (shadow, rounded corners, Aero Snap,
//   resize borders, system menu, animations), but its caption is removed with
//   a `WM_NCCALCSIZE` subclass, and the host draws the minimise / maximise /
//   close buttons itself in a child window at the top right, answering
//   `HTMINBUTTON`/`HTMAXBUTTON`/`HTCLOSE` so Windows 11 Snap Layouts work
//   (`windows.rs`). The strip's drag region is the page's own CSS
//   `-webkit-app-region: drag`, which WebView2 turns into real caption
//   windows (`HTCAPTION`: drag, Aero Snap, double-click, system menu).
//
// The overlay is opt-in. A page that does not ask for it gets the ordinary
// system title bar ("native" mode), so a web bundle without the strip is
// never covered by window controls and always has a caption to drag:
// - An app-origin document opts in with
//   `<meta name="6529-desktop-titlebar" content="1">` in its server-rendered
//   head. The page script sees it as soon as the head is parsed and asks the
//   host to check (`window_chrome_page_ready`); the host reads the meta from
//   the main frame itself (`eval` runs only there), so a frame cannot switch
//   the title bar. Every finished page load is checked again.
// - The 6529-core fork bundle (BUILD.json `core_repository` = 6529-core) has
//   no meta; the host knows it at start and treats its pages as opted in (the
//   fork shim).
// - The built-in pages (Starting..., error) follow the window's current mode.
// - The window starts in the last mode the app ended in (`window-titlebar` in
//   the app data dir; the fork bundle always starts in overlay; first run
//   otherwise: native), so a normal start does not switch at all.
// - A switch on Windows keeps the page's area where it is on screen (the
//   window grows or shrinks at the top by the caption height), so the page
//   is neither resized nor moved. macOS switches the title bar in place.
// - Linux: native always.
//
// The page learns the platform and metrics before its first paint: a second
// initialization script (`window-chrome.js`, top-level documents of the app
// origin and the built-in pages only) installs CSS variables and
// `data-desktop-*` attributes, and `window.api.getWindowChrome()` /
// `onWindowChromeChange` (bridge-js/27-window-chrome.js) expose the same
// state. The host pushes changes (mode, maximised, full screen, focus,
// measured insets) with `eval` into the main frame.

pub mod geometry;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime, Url, WebviewWindow, WebviewWindowBuilder, WindowEvent};

use geometry::{MAC_STRIP_HEIGHT, STRIP_BACKGROUND, STRIP_HEIGHT};

/// The page script template (`__STATES__`, `__INITIAL_MODE__` and
/// `__FORK_SHIM__` are replaced).
const SCRIPT_TEMPLATE: &str = include_str!("window-chrome.js");

/// The `name` of the meta element a page puts in its head to opt in
/// (`content="1"`).
pub const OPT_IN_META: &str = "6529-desktop-titlebar";

/// Who draws the title bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
  /// The page's strip is the caption; the host adds the window controls.
  Overlay,
  /// The ordinary system title bar above the page.
  Native,
}

impl Mode {
  pub fn as_str(self) -> &'static str {
    match self {
      Mode::Overlay => "overlay",
      Mode::Native => "native",
    }
  }

  pub fn parse(s: &str) -> Option<Mode> {
    match s.trim() {
      "overlay" => Some(Mode::Overlay),
      "native" => Some(Mode::Native),
      _ => None,
    }
  }
}

/// Window chrome as the page sees it. Also the payload of
/// `window.api.getWindowChrome()` (see docs/titlebar.md for the contract).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChromeState {
  /// "windows" | "macos" | "linux".
  pub platform: &'static str,
  /// "overlay": the page's strip is the title bar. "native": the system draws
  /// a title bar above the page; the page shows no strip.
  pub style: &'static str,
  /// Strip height in CSS px (0 when native).
  pub height: f64,
  /// Room to keep free at each end of the strip for the window controls, in
  /// CSS px (0 in full screen and when native).
  pub insets: Insets,
  /// Which end the window controls are on: "left" (macOS), "right"
  /// (Windows) or "none".
  pub controls: &'static str,
  /// How the strip is dragged: "app-region" (CSS `-webkit-app-region: drag`,
  /// handled by WebView2), "script" (`data-desktop-drag-region`, handled by
  /// the page script through host commands) or "none" (native).
  pub drag: &'static str,
  /// Strip colour the host's own controls are drawn on.
  pub background: &'static str,
  pub maximized: bool,
  pub fullscreen: bool,
  pub focused: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Insets {
  pub left: f64,
  pub right: f64,
}

fn default_mac_inset_left() -> f64 {
  geometry::mac_inset_left(
    geometry::MAC_DEFAULT_CLOSE_X,
    geometry::MAC_BUTTON_SPACING,
    geometry::MAC_BUTTON_WIDTH,
  )
}

/// Pure: the state for `os` in `mode` given the window's flags.
pub fn state_for(
  os: &str,
  mode: Mode,
  maximized: bool,
  fullscreen: bool,
  focused: bool,
  mac_left: f64,
) -> ChromeState {
  let overlay = mode == Mode::Overlay && matches!(os, "windows" | "macos");
  let platform = match os {
    "windows" => "windows",
    "macos" => "macos",
    _ => "linux",
  };
  let (controls, drag, height, left, right) = match (platform, overlay) {
    ("windows", true) => (
      "right",
      "app-region",
      STRIP_HEIGHT,
      0.0,
      geometry::WINDOWS_INSET_RIGHT,
    ),
    ("macos", true) => ("left", "script", MAC_STRIP_HEIGHT, mac_left, 0.0),
    _ => ("none", "none", 0.0, 0.0, 0.0),
  };
  let (left, right) = if fullscreen {
    (0.0, 0.0)
  } else {
    (left, right)
  };
  ChromeState {
    platform,
    style: if overlay { "overlay" } else { "native" },
    height,
    insets: Insets { left, right },
    controls: if fullscreen { "none" } else { controls },
    drag,
    background: STRIP_BACKGROUND,
    maximized,
    fullscreen,
    focused,
  }
}

/// The version text the website's title strip shows, drawn before first
/// paint through `--desktop-app-version` (docs/titlebar.md): the app version,
/// plus the environment outside production ("0.1.0 local"). Only characters
/// that are safe inside a CSS string are kept.
pub fn version_label(version: &str, environment: &str) -> String {
  let raw = if environment == "production" || environment.is_empty() {
    version.to_string()
  } else {
    format!("{version} {environment}")
  };
  raw
    .chars()
    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-' | '_' | ' '))
    .take(64)
    .collect()
}

/// The initialization script. `initial`: the mode the window starts in;
/// `fork_shim`: app-origin documents count as opted in (fork bundle);
/// `version`: [`version_label`].
pub fn init_script(
  os: &str,
  initial: Mode,
  fork_shim: bool,
  mac_left: f64,
  version: &str,
) -> String {
  let states = serde_json::json!({
    "overlay": state_for(os, Mode::Overlay, false, false, true, mac_left),
    "native": state_for(os, Mode::Native, false, false, true, mac_left),
  });
  SCRIPT_TEMPLATE
    .replace("__STATES__", &states.to_string())
    .replace("__INITIAL_MODE__", &format!("\"{}\"", initial.as_str()))
    .replace("__FORK_SHIM__", if fork_shim { "true" } else { "false" })
    .replace(
      "__APP_VERSION__",
      &serde_json::Value::String(version_label(version, "production")).to_string(),
    )
}

/// Pure: the web bundle is the 6529-core fork (its BUILD.json names it).
pub fn is_fork_bundle(build_json: &str) -> bool {
  serde_json::from_str::<serde_json::Value>(build_json)
    .ok()
    .and_then(|v| {
      v.get("core_repository")
        .and_then(|r| r.as_str())
        .map(str::to_owned)
    })
    .is_some_and(|repo| repo == "6529-core" || repo.ends_with("/6529-core"))
}

/// Pure: the mode the window starts in.
pub fn starting_mode(fork: bool, remembered: Option<Mode>, os: &str) -> Mode {
  if !matches!(os, "windows" | "macos") {
    return Mode::Native;
  }
  if fork {
    return Mode::Overlay;
  }
  remembered.unwrap_or(Mode::Native)
}

/// Pure: the mode an app-origin document asks for; `None` for any other
/// document (the built-in pages follow the window's current mode).
pub fn mode_for_document(meta: bool, fork: bool, at_app_origin: bool) -> Option<Mode> {
  if !at_app_origin {
    return None;
  }
  Some(if meta || fork {
    Mode::Overlay
  } else {
    Mode::Native
  })
}

/// When the host looks at a document: early (the page asked, while it may
/// still be loading), once its load has finished, or again a moment after
/// that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
  Early,
  Loaded,
  Settled,
}

/// How long after a finished load without the meta the host looks again
/// before it drops to native.
const SETTLE_DELAY: std::time::Duration = std::time::Duration::from_millis(1500);

/// What a check leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
  Switch(Mode),
  /// Look again after [`SETTLE_DELAY`].
  Recheck,
  Stay,
}

/// The decision for a check. A document can gain the meta after `<body>` and
/// even after its load event: Next.js renders a 404 or error page on the
/// client from its error shell, and React then puts the layout's head (with
/// the meta) in place. So "no meta" never switches to native early, and after
/// the load only when a second look a moment later agrees.
pub fn decide_check(check: Check, meta: bool, fork: bool, at_app_origin: bool) -> Decision {
  match (mode_for_document(meta, fork, at_app_origin), check) {
    (None, _) => Decision::Stay,
    (Some(Mode::Native), Check::Early) => Decision::Stay,
    (Some(Mode::Native), Check::Loaded) => Decision::Recheck,
    (Some(mode), _) => Decision::Switch(mode),
  }
}

/// Host-side state, managed by the app.
struct Chrome {
  mode: Mutex<Mode>,
  fork: bool,
  mode_file: Option<PathBuf>,
  /// The last state pushed to the current document.
  pushed: Mutex<Option<ChromeState>>,
}

fn fork_bundle(app: &AppHandle) -> bool {
  crate::web_server::locate(app)
    .ok()
    .and_then(|p| std::fs::read_to_string(p.web_dir.join("BUILD.json")).ok())
    .is_some_and(|json| is_fork_bundle(&json))
}

/// Decides the starting mode and applies it to the main window's builder.
/// The window must be built hidden and shown by [`install`], so the first
/// frame on screen already has its final frame (no caption flash).
pub fn configure<'a, R: Runtime, M: Manager<R>>(
  app: &AppHandle,
  builder: WebviewWindowBuilder<'a, R, M>,
) -> WebviewWindowBuilder<'a, R, M> {
  let mode_file = app
    .path()
    .app_data_dir()
    .ok()
    .map(|d| d.join("window-titlebar"));
  let remembered = mode_file
    .as_ref()
    .and_then(|f| std::fs::read_to_string(f).ok())
    .and_then(|s| Mode::parse(&s));
  let fork = fork_bundle(app);
  let mode = starting_mode(fork, remembered, std::env::consts::OS);
  crate::web_server::log_host(
    app,
    &format!(
      "window chrome: starting in {} mode (fork bundle: {fork}, remembered: {:?})",
      mode.as_str(),
      remembered.map(Mode::as_str)
    ),
  );
  app.manage(Chrome {
    mode: Mutex::new(mode),
    fork,
    mode_file,
    pushed: Mutex::new(None),
  });
  let version = version_label(
    &app.package_info().version.to_string(),
    crate::bridge::info::environment(),
  );
  let builder = builder.initialization_script(init_script(
    std::env::consts::OS,
    mode,
    fork,
    default_mac_inset_left(),
    &version,
  ));
  #[cfg(target_os = "macos")]
  let builder = macos::configure(builder, mode == Mode::Overlay);
  builder
}

fn mode(app: &AppHandle) -> Mode {
  app
    .try_state::<Chrome>()
    .and_then(|c| c.mode.lock().ok().map(|m| *m))
    .unwrap_or(Mode::Native)
}

/// Finishes the frame on the built (still hidden) main window, shows it and
/// starts following its state. Call once, on the main thread, right after
/// building the window (and after [`configure`]).
pub fn install(app: &AppHandle, window: &WebviewWindow) {
  #[cfg(windows)]
  windows::install(app, window, mode(app) == Mode::Overlay);
  #[cfg(target_os = "macos")]
  macos::install(app, window);
  if let Err(err) = window.show() {
    crate::web_server::log_host(app, &format!("window chrome: show failed: {err}"));
  }
  let follow = window.clone();
  window.on_window_event(move |event| match event {
    WindowEvent::Resized(_)
    | WindowEvent::Focused(_)
    | WindowEvent::ScaleFactorChanged { .. }
    | WindowEvent::Moved(_) => push_if_changed(&follow),
    _ => {}
  });
}

/// After a page load: checks the page's opt-in and re-sends the full state
/// (each document starts from the state baked into the initialization
/// script).
pub fn on_page_loaded(window: &WebviewWindow) {
  #[cfg(target_os = "macos")]
  macos::remeasure(window);
  if let Some(chrome) = window.app_handle().try_state::<Chrome>() {
    if let Ok(mut last) = chrome.pushed.lock() {
      *last = None;
    }
  }
  check_page(window, Check::Loaded);
}

/// Reads the opt-in from the main frame's document (never from a frame:
/// `eval` runs in the main frame only).
const PROBE_JS: &str = "JSON.stringify({meta: !!document.querySelector('meta[name=\"6529-desktop-titlebar\"][content=\"1\"]'), origin: location.origin})";

#[derive(Deserialize)]
struct Probe {
  meta: bool,
  origin: String,
}

fn check_page(window: &WebviewWindow, check: Check) {
  let w = window.clone();
  let result = window.eval_with_callback(PROBE_JS, move |raw| {
    let probe = serde_json::from_str::<String>(&raw)
      .ok()
      .and_then(|json| serde_json::from_str::<Probe>(&json).ok());
    let app = w.app_handle().clone();
    let Some(probe) = probe else {
      return push_if_changed(&w);
    };
    let fork = app.try_state::<Chrome>().is_some_and(|c| c.fork);
    let port = crate::web_server::port(&app);
    let at_app = Url::parse(&probe.origin).is_ok_and(|u| crate::window::is_app_url(&u, port));
    match decide_check(check, probe.meta, fork, at_app) {
      Decision::Switch(m) => set_mode(&w, m),
      Decision::Stay => push_if_changed(&w),
      Decision::Recheck => {
        push_if_changed(&w);
        let later = w.clone();
        let _ = std::thread::Builder::new()
          .name("window-chrome-settle".into())
          .spawn(move || {
            std::thread::sleep(SETTLE_DELAY);
            check_page(&later, Check::Settled);
          });
      }
    }
  });
  if result.is_err() {
    push_if_changed(window);
  }
}

/// Switches the frame (if needed), remembers the mode and tells the page.
fn set_mode(window: &WebviewWindow, new: Mode) {
  let app = window.app_handle().clone();
  let Some(chrome) = app.try_state::<Chrome>() else {
    return;
  };
  if !matches!(std::env::consts::OS, "windows" | "macos") {
    return push_if_changed(window);
  }
  let changed = match chrome.mode.lock() {
    Ok(mut m) if *m != new => {
      *m = new;
      true
    }
    _ => false,
  };
  if !changed {
    return push_if_changed(window);
  }
  crate::web_server::log_host(
    &app,
    &format!("window chrome: switching to {} mode", new.as_str()),
  );
  if let Some(file) = &chrome.mode_file {
    let _ = std::fs::write(file, new.as_str());
  }
  let w = window.clone();
  let _ = window.run_on_main_thread(move || {
    #[cfg(windows)]
    windows::set_integrated(&w, new == Mode::Overlay);
    #[cfg(target_os = "macos")]
    macos::set_overlay(&w, new == Mode::Overlay);
    push_if_changed(&w);
  });
}

/// Asks the host to read the page's opt-in now (the page script calls it as
/// soon as the document's head is parsed). The decision comes from the main
/// frame's document, whoever calls.
#[tauri::command]
pub fn window_chrome_page_ready(webview_window: WebviewWindow) {
  check_page(&webview_window, Check::Early);
}

/// Measured insets override the defaults (macOS: the traffic lights' real
/// frames).
static MEASURED_MAC_LEFT: Mutex<Option<f64>> = Mutex::new(None);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn set_measured_mac_left(left: f64) {
  if let Ok(mut v) = MEASURED_MAC_LEFT.lock() {
    *v = Some(left);
  }
}

fn current_state(window: &WebviewWindow) -> ChromeState {
  let mac_left = MEASURED_MAC_LEFT
    .lock()
    .ok()
    .and_then(|v| *v)
    .unwrap_or_else(default_mac_inset_left);
  state_for(
    std::env::consts::OS,
    mode(window.app_handle()),
    window.is_maximized().unwrap_or(false),
    window.is_fullscreen().unwrap_or(false),
    window.is_focused().unwrap_or(true),
    mac_left,
  )
}

fn push_if_changed(window: &WebviewWindow) {
  let state = current_state(window);
  let Some(chrome) = window.app_handle().try_state::<Chrome>() else {
    return;
  };
  let Ok(mut last) = chrome.pushed.lock() else {
    return;
  };
  if last.as_ref() == Some(&state) {
    return;
  }
  *last = Some(state.clone());
  drop(last);
  let json = serde_json::to_string(&state).expect("chrome state serialises");
  if cfg!(debug_assertions) {
    crate::web_server::log_host(window.app_handle(), &format!("window chrome: state {json}"));
  }
  let _ = window.eval(format!(
    "window.__6529DesktopWindowChrome&&window.__6529DesktopWindowChrome._update({json})"
  ));
}

/// Starts a system window drag from the strip (macOS overlay mode; on
/// Windows WebView2's `app-region` handles it).
#[tauri::command]
pub fn window_chrome_start_drag(window: tauri::Window) -> Result<(), String> {
  window.start_dragging().map_err(|e| e.to_string())
}

/// A double-click on the strip: on macOS what the user chose in System
/// Settings > Desktop & Dock ("Double-click a window's title bar to"); on
/// other platforms maximise/restore.
#[tauri::command]
pub fn window_chrome_title_bar_double_click(window: tauri::Window) -> Result<(), String> {
  #[cfg(target_os = "macos")]
  {
    macos::title_bar_double_click(&window)
  }
  #[cfg(not(target_os = "macos"))]
  {
    let result = if window.is_maximized().unwrap_or(false) {
      window.unmaximize()
    } else {
      window.maximize()
    };
    result.map_err(|e| e.to_string())
  }
}

/// What a double-click on the title bar does on macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DoubleClickAction {
  Zoom,
  Minimize,
  Nothing,
}

/// Pure: the macOS double-click action from the user's defaults
/// (`AppleActionOnDoubleClick`: "Maximize" / "Fill" (macOS 15) / "Minimize" /
/// "None"; older systems only have the `AppleMiniaturizeOnDoubleClick` bool).
/// Zooming a window with no custom standard frame fills the screen, so
/// "Fill" and "Maximize" both zoom.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn mac_double_click_action(action: Option<&str>, miniaturize: bool) -> DoubleClickAction {
  match action {
    Some("Minimize") => DoubleClickAction::Minimize,
    Some("None") | Some("Do Nothing") => DoubleClickAction::Nothing,
    Some(_) => DoubleClickAction::Zoom,
    None if miniaturize => DoubleClickAction::Minimize,
    None => DoubleClickAction::Zoom,
  }
}

/// The capability that lets the built-in pages (`Starting...`, the error
/// page) drag the window by their strip on macOS in overlay mode. They are
/// the app's own files; they get the window-chrome commands and nothing else.
pub const BUILTIN_PAGES_CAPABILITY: &str =
  include_str!("../../capabilities-runtime/builtin-pages.json");

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn windows_overlay_state() {
    let s = state_for("windows", Mode::Overlay, false, false, true, 68.0);
    assert_eq!(s.platform, "windows");
    assert_eq!(s.style, "overlay");
    assert_eq!(s.height, 34.0);
    assert_eq!(
      s.insets,
      Insets {
        left: 0.0,
        right: 138.0
      }
    );
    assert_eq!(s.controls, "right");
    assert_eq!(s.drag, "app-region");
    let full = state_for("windows", Mode::Overlay, false, true, true, 68.0);
    assert_eq!(
      full.insets,
      Insets {
        left: 0.0,
        right: 0.0
      }
    );
    assert_eq!(full.controls, "none");
  }

  #[test]
  fn native_state_has_no_strip() {
    for os in ["windows", "macos", "linux"] {
      let s = state_for(os, Mode::Native, true, false, true, 68.0);
      assert_eq!(s.style, "native", "{os}");
      assert_eq!(s.height, 0.0);
      assert_eq!(
        s.insets,
        Insets {
          left: 0.0,
          right: 0.0
        }
      );
      assert_eq!(s.controls, "none");
      assert_eq!(s.drag, "none");
      assert!(s.maximized);
    }
  }

  #[test]
  fn macos_overlay_state() {
    let s = state_for("macos", Mode::Overlay, false, false, false, 68.0);
    assert_eq!(s.height, 28.0);
    assert_eq!(
      s.insets,
      Insets {
        left: 68.0,
        right: 0.0
      }
    );
    assert_eq!(s.controls, "left");
    assert_eq!(s.drag, "script");
    assert!(!s.focused);
    // Full screen hides the traffic lights: the padding collapses.
    let full = state_for("macos", Mode::Overlay, false, true, true, 68.0);
    assert_eq!(full.insets.left, 0.0);
    assert_eq!(full.height, 28.0);
  }

  #[test]
  fn linux_is_always_native() {
    let s = state_for("linux", Mode::Overlay, false, false, true, 68.0);
    assert_eq!(s.style, "native");
    assert_eq!(s.platform, "linux");
    assert_eq!(
      starting_mode(true, Some(Mode::Overlay), "linux"),
      Mode::Native
    );
  }

  #[test]
  fn starting_mode_rules() {
    assert_eq!(starting_mode(true, None, "windows"), Mode::Overlay);
    assert_eq!(
      starting_mode(true, Some(Mode::Native), "windows"),
      Mode::Overlay
    );
    assert_eq!(starting_mode(false, None, "windows"), Mode::Native);
    assert_eq!(
      starting_mode(false, Some(Mode::Overlay), "macos"),
      Mode::Overlay
    );
    assert_eq!(
      starting_mode(false, Some(Mode::Native), "macos"),
      Mode::Native
    );
    assert_eq!(Mode::parse("overlay\n"), Some(Mode::Overlay));
    assert_eq!(Mode::parse("x"), None);
  }

  #[test]
  fn opt_in_rules() {
    assert_eq!(mode_for_document(true, false, true), Some(Mode::Overlay));
    assert_eq!(mode_for_document(false, true, true), Some(Mode::Overlay));
    assert_eq!(mode_for_document(false, false, true), Some(Mode::Native));
    // Built-in pages (and anything not at the app origin) never switch.
    assert_eq!(mode_for_document(true, true, false), None);
  }

  #[test]
  fn version_label_for_the_strip() {
    assert_eq!(version_label("0.1.0", "production"), "0.1.0");
    assert_eq!(version_label("0.1.0", "local"), "0.1.0 local");
    assert_eq!(version_label("1.4.0", "staging"), "1.4.0 staging");
    // Nothing that could end the CSS string or the script.
    assert_eq!(version_label("1\"; x", r"a\b</script>"), "1 x abscript");
  }

  #[test]
  fn early_checks_never_switch_to_native() {
    // The page asks while it may still be loading, and a client-rendered 404
    // gets its meta after the load: only a second look after the load may
    // drop to native.
    use Decision::*;
    assert_eq!(decide_check(Check::Early, false, false, true), Stay);
    assert_eq!(decide_check(Check::Loaded, false, false, true), Recheck);
    assert_eq!(
      decide_check(Check::Settled, false, false, true),
      Switch(Mode::Native)
    );
    for check in [Check::Early, Check::Loaded, Check::Settled] {
      assert_eq!(
        decide_check(check, true, false, true),
        Switch(Mode::Overlay)
      );
      assert_eq!(
        decide_check(check, false, true, true),
        Switch(Mode::Overlay)
      );
      assert_eq!(decide_check(check, true, false, false), Stay);
      assert_eq!(decide_check(check, false, false, false), Stay);
    }
  }

  #[test]
  fn fork_bundle_detection() {
    assert!(is_fork_bundle(
      r#"{"core_repository":"6529-Collections/6529-core","website_commit":"x"}"#
    ));
    assert!(!is_fork_bundle(
      r#"{"source":"website","website_repository":"6529-Collections/6529seize-frontend"}"#
    ));
    assert!(!is_fork_bundle(
      r#"{"core_repository":"6529-Collections/not-6529-core-x"}"#
    ));
    assert!(!is_fork_bundle("not json"));
  }

  #[test]
  fn script_embeds_both_states_and_guards_frames_and_origins() {
    let script = init_script("windows", Mode::Native, false, 68.0, "0.1.0 local");
    assert!(!script.contains("__STATES__") && !script.contains("__INITIAL_MODE__"));
    assert!(!script.contains("__APP_VERSION__"));
    assert!(script.contains("var appVersion = \"0.1.0 local\";"));
    assert!(!script.contains("__FORK_SHIM__"));
    assert!(script.contains("\"overlay\":{"));
    assert!(script.contains("\"insets\":{\"left\":0.0,\"right\":138.0}"));
    assert!(script.contains("var initialMode = \"native\";"));
    assert!(script.contains("var forkShim = false;"));
    assert!(script.contains(OPT_IN_META));
    let frame_guard = script.find("window.top !== window.self").unwrap();
    let origin_guard = script.find("tauri.localhost").unwrap();
    let first_effect = script.find("defineProperty").unwrap();
    assert!(frame_guard < first_effect && origin_guard < first_effect);
  }

  #[test]
  fn probe_reads_the_documented_meta() {
    assert!(PROBE_JS.contains(&format!("meta[name=\"{OPT_IN_META}\"][content=\"1\"]")));
  }

  #[test]
  fn mac_double_click_follows_the_system_setting() {
    use DoubleClickAction::*;
    assert_eq!(mac_double_click_action(None, false), Zoom);
    assert_eq!(mac_double_click_action(None, true), Minimize);
    assert_eq!(mac_double_click_action(Some("Maximize"), true), Zoom);
    assert_eq!(mac_double_click_action(Some("Fill"), false), Zoom);
    assert_eq!(mac_double_click_action(Some("Minimize"), false), Minimize);
    assert_eq!(mac_double_click_action(Some("None"), false), Nothing);
  }

  #[test]
  fn builtin_capability_grants_only_window_chrome() {
    use std::str::FromStr;
    use tauri::utils::acl::capability::CapabilityFile;
    let CapabilityFile::Capability(cap) =
      CapabilityFile::from_str(BUILTIN_PAGES_CAPABILITY).unwrap()
    else {
      panic!("one capability expected");
    };
    assert!(cap.local);
    assert!(cap.remote.is_none());
    assert_eq!(cap.windows, [crate::window::MAIN_LABEL]);
    let ids: Vec<String> = cap
      .permissions
      .iter()
      .map(|p| p.identifier().get().to_string())
      .collect();
    assert_eq!(ids, ["window-chrome"]);
  }
}
