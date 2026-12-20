// Page zoom, as Classic had it (Ctrl/Cmd + `=` / `-` / `0`).
//
// - Windows: WebView2's own zoom (`zoom_hotkeys_enabled`): Ctrl + `=` / `-` /
//   `0`, Ctrl + wheel, touchpad and touch pinch. WebView2 keeps a zoom the
//   person chose for the current document only (a full load, such as the
//   title strip's Refresh, returns to 100 %), and it is not remembered between
//   runs: a zoom the host sets becomes WebView2's Ctrl+0 target, so
//   remembering it would need zoom driven by the host (a page key hook and an
//   app command), which is not done.
// - macOS: Tauri's zoom-key polyfill (used off Windows) calls a plugin command
//   the page is not granted, so zoom is driven from Rust instead: Actual Size
//   (Cmd+0), Zoom In (Cmd+=) and Zoom Out (Cmd+-) in Tauri's default View menu
//   set WKWebView's page zoom in Chromium's steps (50-300 %). Page zoom holds
//   across navigations; the level is kept in `<app data>/window-zoom` and set
//   again at start. A trackpad pinch magnifies, as in Safari
//   (`allowsMagnification`).
// - Linux: no zoom yet.
//
// The integrated title bar's buttons (Windows) and traffic lights (macOS) do
// not zoom with the page (docs/titlebar.md, known gaps).

use std::path::PathBuf;
use std::sync::Mutex;

use tauri::menu::{MenuEvent, MenuItem, MenuItemKind, PredefinedMenuItem};
use tauri::{AppHandle, Manager, Runtime, WebviewWindow, WebviewWindowBuilder};

/// Chromium's zoom steps from 50 % to 300 % (what WebView2 also steps
/// through on Windows, within this range).
pub const STEPS: [f64; 13] = [
  0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0,
];

const FILE_NAME: &str = "window-zoom";
const ACTUAL_SIZE_ID: &str = "desktop-zoom-actual-size";
const ZOOM_IN_ID: &str = "desktop-zoom-in";
const ZOOM_OUT_ID: &str = "desktop-zoom-out";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
  In,
  Out,
  Reset,
}

/// The next level from `level`: the closest step above or below it (at the
/// ends it stays), or 100 % for `Reset`.
pub fn next(level: f64, step: Step) -> f64 {
  const EPS: f64 = 0.001;
  match step {
    Step::Reset => 1.0,
    Step::In => STEPS
      .iter()
      .copied()
      .find(|&s| s > level + EPS)
      .unwrap_or(STEPS[STEPS.len() - 1]),
    Step::Out => STEPS
      .iter()
      .rev()
      .copied()
      .find(|&s| s < level - EPS)
      .unwrap_or(STEPS[0]),
  }
}

/// A remembered level, if the file holds one within the steps' range.
pub fn parse(text: &str) -> Option<f64> {
  text
    .trim()
    .parse::<f64>()
    .ok()
    .filter(|z| z.is_finite() && (STEPS[0]..=STEPS[STEPS.len() - 1]).contains(z))
}

/// The menu item that a menu event id stands for.
fn step_for_menu_id(id: &str) -> Option<Step> {
  match id {
    ACTUAL_SIZE_ID => Some(Step::Reset),
    ZOOM_IN_ID => Some(Step::In),
    ZOOM_OUT_ID => Some(Step::Out),
    _ => None,
  }
}

/// The main window's zoom on macOS, and where it is kept.
struct Zoom {
  level: Mutex<f64>,
  file: Option<PathBuf>,
}

/// WebView2's zoom keys, Ctrl + wheel and pinch on Windows. Elsewhere this
/// stays off: Tauri would inject its polyfill script (see the module
/// comment).
pub fn configure<'a, R: Runtime, M: Manager<R>>(
  builder: WebviewWindowBuilder<'a, R, M>,
) -> WebviewWindowBuilder<'a, R, M> {
  builder.zoom_hotkeys_enabled(cfg!(windows))
}

/// macOS: sets the remembered zoom on the built main window, adds the zoom
/// items to the View menu and lets a trackpad pinch magnify. Logs and goes
/// on if any part fails. Does nothing on other systems.
pub fn install(app: &AppHandle, window: &WebviewWindow) {
  if !cfg!(target_os = "macos") {
    return;
  }
  let file = app.path().app_data_dir().ok().map(|d| d.join(FILE_NAME));
  let level = file
    .as_ref()
    .and_then(|f| std::fs::read_to_string(f).ok())
    .and_then(|s| parse(&s))
    .unwrap_or(1.0);
  app.manage(Zoom {
    level: Mutex::new(level),
    file,
  });
  if level != 1.0 {
    if let Err(err) = window.set_zoom(level) {
      crate::web_server::log_host(app, &format!("zoom: could not set {level}: {err}"));
    }
  }
  match add_menu_items(app) {
    Ok(true) => {}
    Ok(false) => crate::web_server::log_host(app, "zoom: no View menu; no zoom items"),
    Err(err) => crate::web_server::log_host(app, &format!("zoom: menu items: {err}")),
  }
  app.on_menu_event(on_menu_event);
  #[cfg(target_os = "macos")]
  allow_pinch(app, window);
}

/// Puts Actual Size, Zoom In, Zoom Out and a separator at the top of the
/// app menu's View submenu (Tauri's default macOS menu, built before setup).
/// `Ok(false)` when there is no such submenu.
fn add_menu_items(app: &AppHandle) -> tauri::Result<bool> {
  let Some(menu) = app.menu() else {
    return Ok(false);
  };
  for item in menu.items()? {
    let MenuItemKind::Submenu(view) = item else {
      continue;
    };
    // Tauri's default menu and these native labels are English. If the host
    // localizes the menu, assign a stable submenu ID before translating View.
    if view.text()? != "View" {
      continue;
    }
    let actual = MenuItem::with_id(
      app,
      ACTUAL_SIZE_ID,
      "Actual Size",
      true,
      Some("CmdOrCtrl+0"),
    )?;
    let zoom_in = MenuItem::with_id(app, ZOOM_IN_ID, "Zoom In", true, Some("CmdOrCtrl+="))?;
    let zoom_out = MenuItem::with_id(app, ZOOM_OUT_ID, "Zoom Out", true, Some("CmdOrCtrl+-"))?;
    let separator = PredefinedMenuItem::separator(app)?;
    view.insert_items(&[&actual, &zoom_in, &zoom_out, &separator], 0)?;
    return Ok(true);
  }
  Ok(false)
}

fn on_menu_event(app: &AppHandle, event: MenuEvent) {
  if let Some(step) = step_for_menu_id(event.id().0.as_str()) {
    apply(app, step);
  }
}

/// Moves the main window's zoom one step, sets it and remembers it.
fn apply(app: &AppHandle, step: Step) {
  let Some(zoom) = app.try_state::<Zoom>() else {
    return;
  };
  let level = {
    let mut current = zoom.level.lock().unwrap_or_else(|e| e.into_inner());
    *current = next(*current, step);
    *current
  };
  if let Some(window) = crate::main_window(app) {
    if let Err(err) = window.set_zoom(level) {
      crate::web_server::log_host(app, &format!("zoom: could not set {level}: {err}"));
    }
    // Actual Size also undoes a pinch.
    #[cfg(target_os = "macos")]
    if step == Step::Reset {
      // SAFETY: a plain property setter on the main thread.
      on_wk_webview(app, &window, "magnification", |w| unsafe {
        w.setMagnification(1.0)
      });
    }
  }
  if let Some(file) = &zoom.file {
    if let Err(err) = std::fs::write(file, format!("{level}")) {
      crate::web_server::log_host(app, &format!("zoom: could not remember the level: {err}"));
    }
  }
}

/// Trackpad pinch magnifies the page, as in Safari (WKWebView's default is
/// off).
#[cfg(target_os = "macos")]
fn allow_pinch(app: &AppHandle, window: &WebviewWindow) {
  // SAFETY: a plain property setter on the main thread.
  on_wk_webview(app, window, "pinch", |w| unsafe {
    w.setAllowsMagnification(true)
  });
}

/// Runs `f` with the main window's WKWebView, on the main thread; logs
/// `what` if that fails.
#[cfg(target_os = "macos")]
fn on_wk_webview(
  app: &AppHandle,
  window: &WebviewWindow,
  what: &str,
  f: fn(&objc2_web_kit::WKWebView),
) {
  use objc2_web_kit::WKWebView;
  let result = window.with_webview(move |platform| {
    // SAFETY: on macOS `inner()` is the live WKWebView; `with_webview` runs
    // this on the main thread.
    let webview: &WKWebView = unsafe { &*platform.inner().cast::<WKWebView>() };
    f(webview);
  });
  if let Err(err) = result {
    crate::web_server::log_host(app, &format!("zoom: {what}: {err}"));
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn steps_go_up_and_down_and_stop_at_the_ends() {
    assert_eq!(next(1.0, Step::In), 1.1);
    assert_eq!(next(1.0, Step::Out), 0.9);
    assert_eq!(next(2.5, Step::Reset), 1.0);
    assert_eq!(next(3.0, Step::In), 3.0);
    assert_eq!(next(0.5, Step::Out), 0.5);
    // A level between steps goes to the neighbouring step.
    assert_eq!(next(1.2, Step::In), 1.25);
    assert_eq!(next(1.2, Step::Out), 1.1);
    // Outside the range: back inside.
    assert_eq!(next(5.0, Step::Out), 3.0);
    assert_eq!(next(0.1, Step::In), 0.5);
    // Up all the way, then down all the way, through every step.
    let mut level = 1.0;
    let mut seen = vec![level];
    while next(level, Step::In) != level {
      level = next(level, Step::In);
      seen.push(level);
    }
    while next(level, Step::Out) != level {
      level = next(level, Step::Out);
      seen.push(level);
    }
    assert_eq!(seen.len(), 8 + 12);
    assert_eq!(level, 0.5);
  }

  #[test]
  fn remembered_levels() {
    assert_eq!(parse("1.25"), Some(1.25));
    assert_eq!(parse(" 0.5\n"), Some(0.5));
    assert_eq!(parse("3"), Some(3.0));
    for bad in ["", "abc", "0", "-1", "3.5", "NaN", "inf", "1.0x"] {
      assert_eq!(parse(bad), None, "{bad:?}");
    }
    for step in STEPS {
      assert_eq!(parse(&format!("{step}")), Some(step));
    }
  }

  #[test]
  fn menu_ids() {
    assert_eq!(step_for_menu_id(ACTUAL_SIZE_ID), Some(Step::Reset));
    assert_eq!(step_for_menu_id(ZOOM_IN_ID), Some(Step::In));
    assert_eq!(step_for_menu_id(ZOOM_OUT_ID), Some(Step::Out));
    assert_eq!(step_for_menu_id("quit"), None);
  }

  /// Zoom never comes from the page: no capability or permission set grants
  /// Tauri's web view commands (the zoom polyfill's `set_webview_zoom`).
  #[test]
  fn the_page_cannot_set_the_zoom() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let needles = [
      "set-webview-zoom",
      "set_webview_zoom",
      "core:webview",
      "core:default",
    ];
    let mut files = Vec::new();
    for dir in ["capabilities", "capabilities-runtime", "permissions"] {
      if let Ok(entries) = std::fs::read_dir(root.join(dir)) {
        files.extend(entries.map(|e| e.unwrap().path()).filter(|p| p.is_file()));
      }
    }
    assert!(files.len() >= 3, "capability files not found: {files:?}");
    for file in files {
      let text = std::fs::read_to_string(&file).unwrap();
      for needle in needles {
        assert!(!text.contains(needle), "{} grants {needle}", file.display());
      }
    }
  }

  /// The main window gets both halves: the builder setting (Windows) and the
  /// install after building (macOS).
  #[test]
  fn main_window_is_wired() {
    let window = include_str!("../window.rs");
    let configure = ["zoom::", "configure(builder)"].concat();
    let install = ["zoom::", "install(app, &window)"].concat();
    assert_eq!(window.matches(&configure).count(), 1);
    assert_eq!(window.matches(&install).count(), 1);
  }
}
