// The main window opens where it was last: size, place and maximised state.
//
// - Windows: whenever the window moves or resizes, the host records its outer
//   rectangle and whether it is maximised. While it is maximised or minimised
//   the rectangle is the normal (restored) one from `GetWindowPlacement`;
//   otherwise it is the window's own rectangle, so a snapped window comes
//   back where it was. The record is written to
//   `<app data>/window-placement.json` when the window closes and when the
//   app exits. At the next start, on the hidden window and before the
//   integrated title bar is installed, the rectangle is applied if it still
//   overlaps a screen's work area (fitted into that area), else the window
//   opens as on a first run (fitted size, centred). The outer rectangle is
//   what is kept because the title bar removes the caption after the window
//   is built: a saved inner size would grow by the caption height every run.
//   The rectangle is in physical pixels: if the display scale of the same
//   screen changes between runs, the window keeps its size in pixels, so it
//   looks larger or smaller (Windows' own window placement does the same).
// - macOS: AppKit's own frame autosave (`setFrameUsingName:` then
//   `setFrameAutosaveName:`): AppKit saves the frame in the app's defaults on
//   every change and fits it to the current screens. A window that was
//   zoomed comes back at the zoomed size.
// - Linux: not remembered yet.

// Recording and fitting run on Windows only (macOS has AppKit's autosave).
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewWindow};

const FILE_NAME: &str = "window-placement.json";

/// How far (logical px) a restored window may reach past a work area's edges
/// unchanged: Windows draws its resize borders outside the visible frame.
const SLACK: f64 = 12.0;

/// The window's last outer rectangle, physical px in screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
  pub x: i32,
  pub y: i32,
  pub width: i32,
  pub height: i32,
  #[serde(default)]
  pub maximized: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
  pub x: i32,
  pub y: i32,
  pub width: i32,
  pub height: i32,
}

impl Placement {
  pub fn rect(&self) -> Rect {
    Rect {
      x: self.x,
      y: self.y,
      width: self.width,
      height: self.height,
    }
  }
}

/// A screen's work area, and how far a window may reach past its edges.
#[derive(Clone, Copy, Debug)]
pub struct Area {
  pub rect: Rect,
  pub slack: i32,
}

fn overlap(a: Rect, b: Rect) -> i64 {
  let w = (i64::from(a.x) + i64::from(a.width)).min(i64::from(b.x) + i64::from(b.width))
    - i64::from(a.x.max(b.x));
  let h = (i64::from(a.y) + i64::from(a.height)).min(i64::from(b.y) + i64::from(b.height))
    - i64::from(a.y.max(b.y));
  w.max(0) * h.max(0)
}

/// Where a saved rectangle goes on the current screens. Unchanged while the
/// screens' work areas still cover it (it may span screens; up to the slack
/// may hang past their edges). Otherwise into the work area it overlaps
/// most, shrunk to fit and moved inside it (within that area's slack).
/// `None` when it overlaps no work area.
pub fn fit(saved: Rect, areas: &[Area]) -> Option<Rect> {
  if saved.width <= 0 || saved.height <= 0 {
    return None;
  }
  let s = areas.iter().map(|a| a.slack.max(0)).max().unwrap_or(0);
  let visible = Rect {
    x: saved.x + s,
    y: saved.y + s,
    width: saved.width - 2 * s,
    height: saved.height - 2 * s,
  };
  if visible.width > 0 && visible.height > 0 {
    // Work areas do not overlap one another, so the sum is the covered part.
    let covered: i64 = areas.iter().map(|a| overlap(visible, a.rect)).sum();
    if covered >= i64::from(visible.width) * i64::from(visible.height) {
      return Some(saved);
    }
  }
  let best = areas
    .iter()
    .filter(|a| a.rect.width > 0 && a.rect.height > 0)
    .max_by_key(|a| overlap(saved, a.rect))?;
  if overlap(saved, best.rect) == 0 {
    return None;
  }
  let (a, s) = (best.rect, best.slack.max(0));
  let width = saved.width.min(a.width + 2 * s);
  let height = saved.height.min(a.height + 2 * s);
  Some(Rect {
    x: saved.x.clamp(a.x - s, a.x + a.width + s - width),
    y: saved.y.clamp(a.y - s, a.y + a.height + s - height),
    width,
    height,
  })
}

/// A saved placement, if the file holds a sane one.
pub fn parse(json: &str) -> Option<Placement> {
  let p: Placement = serde_json::from_str(json).ok()?;
  let sane = (1..=100_000).contains(&p.width)
    && (1..=100_000).contains(&p.height)
    && (-1_000_000..=1_000_000).contains(&p.x)
    && (-1_000_000..=1_000_000).contains(&p.y);
  sane.then_some(p)
}

/// Writes `json` next to `file` first, then moves it into place.
fn write_atomically(file: &Path, json: &str) -> std::io::Result<()> {
  let tmp = file.with_extension("json.tmp");
  std::fs::write(&tmp, json)?;
  std::fs::rename(&tmp, file)
}

/// The macOS frame autosave name (one main window per app identifier).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn autosave_name(identifier: &str) -> String {
  format!("{identifier} main window")
}

/// The latest placement (Windows) and what the file holds.
struct Recorder {
  file: Option<PathBuf>,
  last: Mutex<Option<Placement>>,
  written: Mutex<Option<Placement>>,
}

/// Puts the built, still hidden main window where it was last and starts
/// following it. Call before `window_chrome::install` shows the window.
pub fn install(app: &AppHandle, window: &WebviewWindow) {
  #[cfg(windows)]
  win::install(app, window);
  #[cfg(target_os = "macos")]
  macos::autosave(app, window);
  #[cfg(not(any(windows, target_os = "macos")))]
  let _ = (app, window);
}

/// Writes the latest placement if it changed. Called when the main window
/// closes and when the app exits; does nothing where AppKit keeps the frame
/// (macOS) or nothing is kept (Linux).
pub fn save(app: &AppHandle) {
  let Some(recorder) = app.try_state::<Recorder>() else {
    return;
  };
  let last = *recorder.last.lock().unwrap_or_else(|e| e.into_inner());
  let mut written = recorder.written.lock().unwrap_or_else(|e| e.into_inner());
  let (Some(last), Some(file)) = (last, recorder.file.as_ref()) else {
    return;
  };
  if *written == Some(last) {
    return;
  }
  let json = serde_json::to_string(&last).expect("placement serialises");
  match write_atomically(file, &json) {
    Ok(()) => *written = Some(last),
    Err(err) => {
      crate::web_server::log_host(app, &format!("window placement: could not save: {err}"))
    }
  }
}

#[cfg(windows)]
mod win {
  use std::sync::Mutex;

  use tauri::{AppHandle, Manager, WebviewWindow, WindowEvent};
  use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
  use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
  };
  use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, GetWindowRect, IsIconic, IsZoomed, SetWindowPos, SWP_NOACTIVATE,
    SWP_NOOWNERZORDER, SWP_NOZORDER, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
  };

  use super::{fit, parse, Area, Placement, Recorder, Rect, FILE_NAME, SLACK};

  pub fn install(app: &AppHandle, window: &WebviewWindow) {
    let file = app.path().app_data_dir().ok().map(|d| d.join(FILE_NAME));
    let saved = file
      .as_ref()
      .and_then(|f| std::fs::read_to_string(f).ok())
      .and_then(|s| parse(&s));
    match saved {
      Some(p) => restore(app, window, p),
      None => crate::web_server::log_host(app, "window placement: none saved; first-run size"),
    }
    app.manage(Recorder {
      file,
      last: Mutex::new(None),
      written: Mutex::new(saved),
    });
    let follow = window.clone();
    window.on_window_event(move |event| match event {
      WindowEvent::Moved(_) | WindowEvent::Resized(_) => record(&follow),
      WindowEvent::CloseRequested { .. } => {
        record(&follow);
        super::save(follow.app_handle());
      }
      _ => {}
    });
  }

  fn restore(app: &AppHandle, window: &WebviewWindow, saved: Placement) {
    let areas: Vec<Area> = window
      .available_monitors()
      .unwrap_or_default()
      .iter()
      .map(|m| {
        let work = m.work_area();
        Area {
          rect: Rect {
            x: work.position.x,
            y: work.position.y,
            width: i32::try_from(work.size.width).unwrap_or(i32::MAX),
            height: i32::try_from(work.size.height).unwrap_or(i32::MAX),
          },
          slack: (SLACK * m.scale_factor()).round() as i32,
        }
      })
      .collect();
    let Some(r) = fit(saved.rect(), &areas) else {
      return crate::web_server::log_host(
        app,
        "window placement: the saved place is on no current screen; first-run size",
      );
    };
    let Ok(hwnd) = window.hwnd().map(|h| h.0 as HWND) else {
      return;
    };
    // Twice: if the first move crosses to a screen with another DPI, the
    // DPI change resizes the window; the second call lands exactly.
    for _ in 0..2 {
      // SAFETY: the app's own (hidden) main window, on its thread; no
      // SWP_SHOWWINDOW, so it stays hidden.
      unsafe {
        SetWindowPos(
          hwnd,
          std::ptr::null_mut(),
          r.x,
          r.y,
          r.width,
          r.height,
          SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        )
      };
    }
    // On a hidden window this only marks it: it is shown maximised.
    if saved.maximized {
      let _ = window.maximize();
    }
    crate::web_server::log_host(
      app,
      &format!(
        "window placement: restored {}x{}{}{}",
        r.width,
        r.height,
        if saved.maximized { ", maximised" } else { "" },
        if r == saved.rect() {
          ""
        } else {
          " (fitted to the screen)"
        }
      ),
    );
  }

  fn record(window: &WebviewWindow) {
    let Some(p) = current(window) else {
      return;
    };
    if let Some(recorder) = window.app_handle().try_state::<Recorder>() {
      *recorder.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
    }
  }

  fn to_rect(r: RECT) -> Rect {
    Rect {
      x: r.left,
      y: r.top,
      width: r.right - r.left,
      height: r.bottom - r.top,
    }
  }

  /// The window's placement now: its own rectangle in the normal state, the
  /// normal rectangle while maximised or minimised.
  fn current(window: &WebviewWindow) -> Option<Placement> {
    let hwnd = window.hwnd().ok()?.0 as HWND;
    // SAFETY: plain Win32 queries on the app's own window, with structures
    // sized as the calls require.
    unsafe {
      let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
      wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
      if GetWindowPlacement(hwnd, &mut wp) == 0 {
        return None;
      }
      let minimized = IsIconic(hwnd) != 0;
      let maximized = if minimized {
        wp.flags & WPF_RESTORETOMAXIMIZED != 0
      } else {
        IsZoomed(hwnd) != 0
      };
      let rect = if minimized || maximized {
        // Workspace coordinates: relative to the primary screen's work area.
        let (dx, dy) = workspace_offset();
        let r = to_rect(wp.rcNormalPosition);
        Rect {
          x: r.x + dx,
          y: r.y + dy,
          ..r
        }
      } else {
        let mut r: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut r) == 0 {
          return None;
        }
        to_rect(r)
      };
      (rect.width > 0 && rect.height > 0).then_some(Placement {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
        maximized,
      })
    }
  }

  /// Where workspace coordinates start in screen coordinates: the primary
  /// screen's work area corner (a taskbar on the left or top moves it).
  unsafe fn workspace_offset() -> (i32, i32) {
    unsafe {
      let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
      let mut info: MONITORINFO = std::mem::zeroed();
      info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
      if GetMonitorInfoW(monitor, &mut info) == 0 {
        return (0, 0);
      }
      (
        info.rcWork.left - info.rcMonitor.left,
        info.rcWork.top - info.rcMonitor.top,
      )
    }
  }
}

#[cfg(target_os = "macos")]
mod macos {
  use objc2_app_kit::NSWindow;
  use objc2_foundation::NSString;
  use tauri::{AppHandle, WebviewWindow};

  /// Restores the frame AppKit saved under the window's autosave name (fitted
  /// to the current screens) and keeps saving it there.
  pub fn autosave(app: &AppHandle, window: &WebviewWindow) {
    // SAFETY: Tauri's NSWindow pointer, used here on the main thread (setup).
    let ns: Option<&NSWindow> = window
      .ns_window()
      .ok()
      .and_then(|ptr| unsafe { ptr.cast::<NSWindow>().as_ref() });
    let Some(ns) = ns else {
      return crate::web_server::log_host(app, "window placement: no NSWindow");
    };
    let name = NSString::from_str(&super::autosave_name(&app.config().identifier));
    let restored = ns.setFrameUsingName(&name);
    let saving = ns.setFrameAutosaveName(&name);
    crate::web_server::log_host(
      app,
      &format!("window placement: AppKit frame autosave (restored: {restored}, saving: {saving})"),
    );
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn r(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect {
      x,
      y,
      width,
      height,
    }
  }

  fn area(x: i32, y: i32, width: i32, height: i32, slack: i32) -> Area {
    Area {
      rect: r(x, y, width, height),
      slack,
    }
  }

  #[test]
  fn a_window_on_a_screen_stays_where_it_was() {
    let screens = [area(0, 0, 2560, 1392, 18)];
    assert_eq!(
      fit(r(300, 200, 1280, 840), &screens),
      Some(r(300, 200, 1280, 840))
    );
    // Resize borders just past the edges (a window filling the work area).
    assert_eq!(
      fit(r(-11, 0, 2582, 1403), &screens),
      Some(r(-11, 0, 2582, 1403))
    );
  }

  #[test]
  fn a_window_partly_off_its_screen_is_moved_and_shrunk_into_it() {
    let screens = [area(0, 0, 1920, 1032, 12)];
    // Hanging off the right and bottom edges.
    assert_eq!(
      fit(r(1500, 900, 1280, 840), &screens),
      Some(r(652, 204, 1280, 840))
    );
    // Above the top: the title bar comes back on screen.
    assert_eq!(
      fit(r(100, -400, 1280, 840), &screens),
      Some(r(100, -12, 1280, 840))
    );
    // Larger than the screen (saved on a bigger one).
    assert_eq!(
      fit(r(0, 0, 2560, 1400), &screens),
      Some(r(-12, -12, 1944, 1056))
    );
  }

  #[test]
  fn the_screen_with_most_of_the_window_wins() {
    // Primary 1920 wide at 0; second screen 2560 wide to its right, at 150 %.
    let screens = [area(0, 0, 1920, 1032, 12), area(1920, 0, 2560, 1392, 18)];
    // Mostly on the second screen: stays there.
    assert_eq!(
      fit(r(1800, 100, 1600, 900), &screens),
      Some(r(1800, 100, 1600, 900))
    );
    // The second screen is gone: the window comes onto the first.
    assert_eq!(
      fit(r(2200, 100, 1600, 900), &screens[..1]),
      None,
      "no overlap with the remaining screen: first-run size"
    );
    assert_eq!(
      fit(r(1700, 100, 1600, 900), &screens[..1]),
      Some(r(332, 100, 1600, 900))
    );
  }

  #[test]
  fn nothing_to_fit() {
    let screens = [area(0, 0, 1920, 1032, 12)];
    assert_eq!(fit(r(5000, 5000, 800, 600), &screens), None);
    assert_eq!(fit(r(0, 0, 0, 600), &screens), None);
    assert_eq!(fit(r(0, 0, 800, 600), &[]), None);
    assert_eq!(fit(r(0, 0, 800, 600), &[area(0, 0, 0, 0, 12)]), None);
  }

  #[test]
  fn the_file_round_trips_and_rejects_nonsense() {
    let p = Placement {
      x: -1280,
      y: 40,
      width: 1600,
      height: 900,
      maximized: true,
    };
    let json = serde_json::to_string(&p).unwrap();
    assert_eq!(parse(&json), Some(p));
    assert_eq!(
      parse(r#"{"x":1,"y":2,"width":800,"height":600}"#),
      Some(Placement {
        x: 1,
        y: 2,
        width: 800,
        height: 600,
        maximized: false
      })
    );
    for bad in [
      "",
      "{}",
      "null",
      r#"{"x":1,"y":2,"width":0,"height":600}"#,
      r#"{"x":1,"y":2,"width":800,"height":-5}"#,
      r#"{"x":9000000,"y":2,"width":800,"height":600}"#,
      r#"{"x":1.5,"y":2,"width":800,"height":600}"#,
    ] {
      assert_eq!(parse(bad), None, "{bad}");
    }
  }

  #[test]
  fn writes_replace_the_file() {
    let dir = std::env::temp_dir().join(format!("desktop-placement-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(FILE_NAME);
    write_atomically(&file, "one").unwrap();
    write_atomically(&file, "two").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "two");
    assert!(!file.with_extension("json.tmp").exists());
    std::fs::remove_dir_all(&dir).unwrap();
  }

  #[test]
  fn autosave_name_is_per_identifier() {
    assert_eq!(
      autosave_name("io.6529.desktop"),
      "io.6529.desktop main window"
    );
  }

  /// The main window is placed before the title bar shows it, and the record
  /// is written at exit.
  #[test]
  fn main_window_and_exit_are_wired() {
    let window = include_str!("../window.rs");
    let install = ["placement::", "install(app, &window);"].concat();
    let chrome = ["window_chrome::", "install(app, &window);"].concat();
    let at = window.find(&install).expect("placement installed");
    assert!(at < window.find(&chrome).unwrap(), "placed before shown");
    let lib = include_str!("../lib.rs");
    assert!(lib.contains(&["window::placement::", "save(app);"].concat()));
  }
}
