// OWNER: titlebar.
//
// macOS. Overlay mode: the page's strip under a transparent, title-less
// title bar (full-size content view). Native mode: the ordinary title bar
// above the page. The system traffic lights stay where AppKit puts them in
// both modes (the overlay strip is the standard 28 pt title-bar height, so
// they are centred on it); window shadow and rounded corners are the
// system's. The page keeps `--desktop-titlebar-inset-left` free for the
// buttons (measured here); in full screen the buttons hide and it is 0.

use objc2_app_kit::{NSWindow, NSWindowButton, NSWindowStyleMask, NSWindowTitleVisibility};
use objc2_foundation::{NSString, NSUserDefaults};
use tauri::{AppHandle, Manager, Runtime, TitleBarStyle, WebviewWindow, WebviewWindowBuilder};

use super::geometry::{mac_inset_left, MAC_STRIP_HEIGHT};
use super::{mac_double_click_action, DoubleClickAction};

pub fn configure<'a, R: Runtime, M: Manager<R>>(
  builder: WebviewWindowBuilder<'a, R, M>,
  overlay: bool,
) -> WebviewWindowBuilder<'a, R, M> {
  builder
    .title_bar_style(if overlay {
      TitleBarStyle::Overlay
    } else {
      TitleBarStyle::Visible
    })
    .hidden_title(overlay)
}

/// Switches the title bar between overlay and native in place (main
/// thread). Done on the NSWindow directly: Tauri 2.12's runtime switch to
/// `Visible` keeps the full-size content view, which would leave the page
/// under an opaque title bar.
pub fn set_overlay(window: &WebviewWindow, on: bool) {
  let Some(ns) = window.ns_window().ok().and_then(as_ns) else {
    return;
  };
  let mut mask = ns.styleMask();
  if on {
    mask |= NSWindowStyleMask::FullSizeContentView;
  } else {
    mask &= !NSWindowStyleMask::FullSizeContentView;
  }
  ns.setStyleMask(mask);
  ns.setTitlebarAppearsTransparent(on);
  ns.setTitleVisibility(if on {
    NSWindowTitleVisibility::Hidden
  } else {
    NSWindowTitleVisibility::Visible
  });
  measure(window.app_handle(), ns);
}

/// A standard window button's frame in points from the window's top-left.
#[derive(Debug)]
struct ButtonFrame {
  x: f64,
  top: f64,
  width: f64,
  height: f64,
  /// origin.y in its superview.
  local_y: f64,
}

fn button_frame(window: &NSWindow, kind: NSWindowButton) -> Option<ButtonFrame> {
  let button = window.standardWindowButton(kind)?;
  let in_window = button.convertRect_toView(button.bounds(), None);
  let window_height = window.frame().size.height;
  Some(ButtonFrame {
    x: in_window.origin.x,
    top: window_height - (in_window.origin.y + in_window.size.height),
    width: in_window.size.width,
    height: in_window.size.height,
    local_y: button.frame().origin.y,
  })
}

/// Logs where the traffic lights are and reports their real extent to the
/// page (`insets.left`). Main thread only.
fn measure(app: &AppHandle, window: &NSWindow) {
  let (Some(close), Some(mini), Some(zoom)) = (
    button_frame(window, NSWindowButton::CloseButton),
    button_frame(window, NSWindowButton::MiniaturizeButton),
    button_frame(window, NSWindowButton::ZoomButton),
  ) else {
    crate::web_server::log_host(app, "window chrome: macos: no standard window buttons");
    return;
  };
  let centre = close.top + close.height / 2.0;
  let spacing = mini.x - close.x;
  let inset = mac_inset_left(close.x, spacing, zoom.width);
  crate::web_server::log_host(
    app,
    &format!(
      "window chrome: macos traffic lights: close x={:.1} top={:.1} {:.1}x{:.1} (local y {:.1}), \
       spacing {:.1}, zoom right {:.1}; centre y {:.1} (strip centre {:.1}); inset-left {:.0}",
      close.x,
      close.top,
      close.width,
      close.height,
      close.local_y,
      spacing,
      zoom.x + zoom.width,
      centre,
      MAC_STRIP_HEIGHT / 2.0,
      inset
    ),
  );
  if inset.is_finite() && inset > 0.0 {
    super::set_measured_mac_left(inset);
  }
}

fn as_ns(ptr: *mut std::ffi::c_void) -> Option<&'static NSWindow> {
  // SAFETY: Tauri's NSWindow pointer, used on the main thread only; the
  // window outlives every call made here (it is the app's only window).
  unsafe { ptr.cast::<NSWindow>().as_ref() }
}

/// Called right after the window is built (main thread).
pub fn install(app: &AppHandle, window: &WebviewWindow) {
  if let Some(ns) = window.ns_window().ok().and_then(as_ns) {
    measure(app, ns);
  }
  snapshot::spawn_if_requested(app);
}

/// Measures again once a page has loaded.
pub fn remeasure(window: &WebviewWindow) {
  let w = window.clone();
  let app = window.app_handle().clone();
  let _ = window.run_on_main_thread(move || {
    if let Some(ns) = w.ns_window().ok().and_then(as_ns) {
      measure(&app, ns);
    }
  });
}

pub fn title_bar_double_click(window: &tauri::Window) -> Result<(), String> {
  let defaults = NSUserDefaults::standardUserDefaults();
  let action = defaults
    .stringForKey(&NSString::from_str("AppleActionOnDoubleClick"))
    .map(|s| s.to_string());
  let miniaturize = defaults.boolForKey(&NSString::from_str("AppleMiniaturizeOnDoubleClick"));
  let action = mac_double_click_action(action.as_deref(), miniaturize);
  let w = window.clone();
  window
    .run_on_main_thread(move || {
      let Some(ns) = w.ns_window().ok().and_then(as_ns) else {
        return;
      };
      // In full screen the title bar does nothing on double-click.
      if ns.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return;
      }
      match action {
        DoubleClickAction::Zoom => ns.zoom(None),
        DoubleClickAction::Minimize => ns.miniaturize(None),
        DoubleClickAction::Nothing => {}
      }
    })
    .map_err(|e| e.to_string())
}

/// Debug builds only: window snapshots taken inside the app, for machines
/// where screen capture is not available (a Mac reached over SSH without
/// Screen Recording permission, or with its console locked).
///
/// `DESKTOP_WINDOW_SNAPSHOT=<dir>`: the host watches `<dir>` for
/// `<name>.request` files. The file's text is an action run first
/// (`fullscreen-on`, `fullscreen-off`, `dblclick` = the strip's double-click
/// command invoked from the page, `size <w> <h>`, or `shot` = nothing), then the host writes
/// `<name>-frame.png` (the window's frame view drawn by AppKit: title bar and
/// traffic lights; the web content is blank there), `<name>-content.png`
/// (WKWebView's own snapshot of the page) and logs the window frame, the
/// traffic lights and the page's chrome state.
mod snapshot {
  use std::path::{Path, PathBuf};
  use std::time::Duration;

  use block2::RcBlock;
  use objc2::rc::Retained;
  use objc2::runtime::AnyObject;
  use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage, NSWindowStyleMask};
  use objc2_foundation::{NSDictionary, NSError, NSString};
  use objc2_web_kit::WKWebView;
  use tauri::{AppHandle, WebviewWindow};

  use crate::web_server::log_host;

  pub const ENV: &str = "DESKTOP_WINDOW_SNAPSHOT";

  const PAGE_STATE_JS: &str = "JSON.stringify({chrome: window.__6529DesktopWindowChrome && \
    window.__6529DesktopWindowChrome.get(), insetLeftVar: getComputedStyle(document.documentElement)\
    .getPropertyValue('--desktop-titlebar-inset-left'), window: document.documentElement\
    .getAttribute('data-desktop-window')})";

  pub fn spawn_if_requested(app: &AppHandle) {
    if !cfg!(debug_assertions) {
      return;
    }
    let Ok(dir) = std::env::var(ENV) else {
      return;
    };
    let dir = PathBuf::from(dir);
    let app = app.clone();
    let _ = std::thread::Builder::new()
      .name("window-snapshot".into())
      .spawn(move || loop {
        std::thread::sleep(Duration::from_millis(300));
        let Ok(entries) = std::fs::read_dir(&dir) else {
          continue;
        };
        let mut requests: Vec<PathBuf> = entries
          .flatten()
          .map(|e| e.path())
          .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("request"))
          .collect();
        requests.sort();
        for path in requests {
          let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
          let action = std::fs::read_to_string(&path).unwrap_or_default();
          let _ = std::fs::remove_file(&path);
          if let Some(window) = crate::main_window(&app) {
            handle(&app, &window, &dir, &name, action.trim());
          }
        }
      });
  }

  fn handle(app: &AppHandle, window: &WebviewWindow, dir: &Path, name: &str, action: &str) {
    match action {
      "fullscreen-on" => drop(window.set_fullscreen(true)),
      "fullscreen-off" => drop(window.set_fullscreen(false)),
      "dblclick" => drop(
        window.eval("window.__TAURI_INTERNALS__.invoke('window_chrome_title_bar_double_click')"),
      ),
      other => {
        // `size <w> <h>`: a logical inner size, centred.
        let parts: Vec<f64> = other
          .strip_prefix("size ")
          .unwrap_or("")
          .split_whitespace()
          .filter_map(|n| n.parse().ok())
          .collect();
        if let [w, h] = parts[..] {
          let _ = window.set_size(tauri::LogicalSize::new(w, h));
          let _ = window.center();
        }
      }
    }
    if !action.is_empty() && action != "shot" {
      // Let the animation finish.
      std::thread::sleep(Duration::from_millis(2000));
    }
    let page_app = app.clone();
    let page_name = name.to_owned();
    let _ = window.eval_with_callback(PAGE_STATE_JS, move |result| {
      log_host(
        &page_app,
        &format!("window snapshot {page_name}: page {result}"),
      )
    });
    let frame_path = dir.join(format!("{name}-frame.png"));
    let content_path = dir.join(format!("{name}-content.png"));
    let main_window = window.clone();
    let main_app = app.clone();
    let main_name = name.to_owned();
    let _ = window.run_on_main_thread(move || {
      let Some(ns) = main_window.ns_window().ok().and_then(super::as_ns) else {
        return;
      };
      let f = ns.frame();
      log_host(
        &main_app,
        &format!(
          "window snapshot {main_name}: window {:.0}x{:.0} at {:.0},{:.0}, full screen {}, zoomed {}",
          f.size.width,
          f.size.height,
          f.origin.x,
          f.origin.y,
          ns.styleMask().contains(NSWindowStyleMask::FullScreen),
          ns.isZoomed()
        ),
      );
      super::measure(&main_app, ns);
      // SAFETY: plain view-hierarchy read on the main thread.
      if let Some(theme) = ns.contentView().and_then(|v| unsafe { v.superview() }) {
        let rect = theme.bounds();
        if let Some(rep) = theme.bitmapImageRepForCachingDisplayInRect(rect) {
          theme.cacheDisplayInRect_toBitmapImageRep(rect, &rep);
          write_png(&rep, &frame_path);
        }
      }
    });
    let _ = window.with_webview(move |platform| {
      // SAFETY: on macOS `inner()` is the live WKWebView; main thread.
      let webview: &WKWebView = unsafe { &*platform.inner().cast::<WKWebView>() };
      let path = content_path.clone();
      let done = RcBlock::new(move |image: *mut NSImage, _error: *mut NSError| {
        // SAFETY: WebKit passes a valid image or nil.
        let Some(image) = (unsafe { image.as_ref() }) else {
          return;
        };
        if let Some(rep) = image
          .TIFFRepresentation()
          .and_then(|tiff| NSBitmapImageRep::imageRepWithData(&tiff))
        {
          write_png(&rep, &path);
        }
      });
      // SAFETY: main thread; WebKit copies the block.
      unsafe { webview.takeSnapshotWithConfiguration_completionHandler(None, &done) };
    });
  }

  fn write_png(rep: &NSBitmapImageRep, path: &Path) {
    let props: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::new();
    // SAFETY: an empty properties dictionary of the documented key type.
    let data =
      unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props) };
    if let Some(data) = data {
      data.writeToFile_atomically(&NSString::from_str(&path.to_string_lossy()), true);
    }
  }
}
