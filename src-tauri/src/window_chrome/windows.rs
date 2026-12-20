// OWNER: titlebar.
//
// Windows: the page's strip becomes the window caption while the system frame
// stays (DWM shadow, Windows 11 rounded corners, Aero Snap, side and bottom
// resize borders, system menu, minimise/maximise animations, Win+arrows).
//
// - A subclass of the main window (in front of tao's) removes the caption in
//   `WM_NCCALCSIZE` (the client area starts at the window's top; maximised,
//   it starts below the part of the frame that hangs off the monitor, and it
//   leaves room for an auto-hide taskbar).
// - The minimise / maximise-restore / close buttons are drawn here, in a
//   child window over the top-right of the page, with the system's metrics
//   (46 x strip-height DIP, Segoe Fluent Icons / Segoe MDL2 Assets glyphs,
//   red close hover). It answers `WM_NCHITTEST` with `HTMINBUTTON`,
//   `HTMAXBUTTON` and `HTCLOSE`, which is what makes Windows 11 show Snap
//   Layouts on hovering maximise; clicks become `WM_SYSCOMMAND`s to the main
//   window, so the system animates them as for any window.
// - A second, unpainted-content child window covers the top resize band
//   (normal state only) and answers `HTTOP`/`HTTOPLEFT`/`HTTOPRIGHT`,
//   forwarding presses to the main window (the WebView2 child would otherwise
//   swallow the top edge). Its sizes follow the system's own frame metrics.
// - The rest of the strip is the page's: WebView2 turns the page's
//   `-webkit-app-region: drag` areas into in-process caption windows
//   (`HTCAPTION`), so dragging, Aero Snap by dragging, double-click to
//   maximise and the right-click system menu are the system's own, and the
//   page's buttons (`no-drag`) stay clickable.
//
// Everything here runs on the main (UI) thread: `install` is called from
// setup, and the window procedures run there.

use std::cell::Cell;
use std::ptr::null_mut;

use tauri::{AppHandle, WebviewWindow};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
  DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows_sys::Win32::Graphics::Gdi::{
  BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush,
  DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetMonitorInfoW, InvalidateRect,
  MonitorFromWindow, ScreenToClient, SelectObject, SetBkMode, SetTextColor, ANTIALIASED_QUALITY,
  CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE,
  DT_VCENTER, FW_NORMAL, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS,
  PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
  AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
  TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{
  DefSubclassProc, GetWindowSubclass, SHAppBarMessage, SetWindowSubclass, ABE_BOTTOM, ABE_LEFT,
  ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  CreateWindowExW, DefWindowProcW, EnableMenuItem, GetClientRect, GetSystemMenu, GetSystemMetrics,
  GetWindowLongPtrW, IsZoomed, LoadCursorW, PostMessageW, RegisterClassExW, SendMessageW,
  SetForegroundWindow, SetMenuDefaultItem, SetWindowLongPtrW, SetWindowPos, TrackPopupMenu,
  CREATESTRUCTW, CS_DBLCLKS, GWLP_USERDATA, GWL_STYLE, HTCLIENT, HTCLOSE, HTMAXBUTTON, HTMINBUTTON,
  HTNOWHERE, HTTOP, HTTOPLEFT, HTTOPRIGHT, HWND_TOP, IDC_ARROW, MF_BYCOMMAND, MF_ENABLED,
  MF_GRAYED, NCCALCSIZE_PARAMS, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_MOVE, SC_RESTORE, SC_SIZE,
  SM_CXPADDEDBORDER, SM_CYSIZEFRAME, SM_MENUDROPALIGNMENT, SWP_FRAMECHANGED, SWP_HIDEWINDOW,
  SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
  TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON, WM_DPICHANGED, WM_ERASEBKGND,
  WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCCREATE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDBLCLK,
  WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_NCRBUTTONDOWN,
  WM_NCRBUTTONUP, WM_PAINT, WM_SETTINGCHANGE, WM_SIZE, WM_STYLECHANGED, WM_SYSCOMMAND,
  WM_THEMECHANGED, WM_WINDOWPOSCHANGED, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_CLIPSIBLINGS,
};

use windows_sys::Win32::UI::WindowsAndMessaging::{
  GetWindowRect, SetLayeredWindowAttributes, GWL_EXSTYLE, LWA_ALPHA, WS_EX_LAYERED,
  WS_EX_NOACTIVATE,
};

use super::geometry::{
  self, AutoHideEdges, Button, CaptionGeometry, FrameState, Hit, Rect, STRIP_BACKGROUND,
};

const SUBCLASS_ID: usize = 0x6529_7469; // "6529ti"
const BUTTONS_CLASS: &str = "Desktop6529CaptionButtons";
const BAND_CLASS: &str = "Desktop6529ResizeBand";

/// Shared by the main window's subclass and both child windows. Lives as
/// long as the main window (freed on its `WM_NCDESTROY`). All fields are
/// `Cell`s: the window procedures re-enter each other through SendMessage.
struct Chrome {
  parent: HWND,
  buttons: Cell<HWND>,
  band: Cell<HWND>,
  hover: Cell<Option<Button>>,
  pressed: Cell<Option<Button>>,
  tracking: Cell<bool>,
  active: Cell<bool>,
  win11: bool,
  font: Cell<(HFONT, u32)>,
  /// Overlay mode: caption removed, host buttons shown. Off: the ordinary
  /// system title bar (the page did not opt in).
  integrated: Cell<bool>,
}

fn wide(s: &str) -> Vec<u16> {
  s.encode_utf16().chain(std::iter::once(0)).collect()
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
  (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn parse_hex(color: &str) -> COLORREF {
  let hex = color.trim_start_matches('#');
  let v = u32::from_str_radix(hex, 16).unwrap_or(0);
  rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

fn to_rect(r: RECT) -> Rect {
  Rect::new(r.left, r.top, r.right, r.bottom)
}

fn from_rect(r: Rect) -> RECT {
  RECT {
    left: r.left,
    top: r.top,
    right: r.right,
    bottom: r.bottom,
  }
}

fn lparam_point(lp: LPARAM) -> POINT {
  POINT {
    x: (lp & 0xffff) as u16 as i16 as i32,
    y: ((lp >> 16) & 0xffff) as u16 as i16 as i32,
  }
}

fn hit_code(hit: Hit) -> u32 {
  match hit {
    Hit::Client => HTCLIENT,
    Hit::Top => HTTOP,
    Hit::TopLeft => HTTOPLEFT,
    Hit::TopRight => HTTOPRIGHT,
    Hit::Minimize => HTMINBUTTON,
    Hit::Maximize => HTMAXBUTTON,
    Hit::Close => HTCLOSE,
  }
}

fn button_from_code(code: usize) -> Option<Button> {
  match code as u32 {
    HTMINBUTTON => Some(Button::Minimize),
    HTMAXBUTTON => Some(Button::Maximize),
    HTCLOSE => Some(Button::Close),
    _ => None,
  }
}

fn is_resize_code(code: usize) -> bool {
  matches!(code as u32, HTTOP | HTTOPLEFT | HTTOPRIGHT)
}

unsafe fn has_caption(hwnd: HWND) -> bool {
  // tao drops WS_CAPTION in full screen.
  (GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_CAPTION) == WS_CAPTION
}

unsafe fn frame_state(hwnd: HWND) -> FrameState {
  if !has_caption(hwnd) {
    FrameState::Fullscreen
  } else if IsZoomed(hwnd) != 0 {
    FrameState::Maximized
  } else {
    FrameState::Normal
  }
}

unsafe fn dpi(hwnd: HWND) -> u32 {
  match GetDpiForWindow(hwnd) {
    0 => 96,
    d => d,
  }
}

unsafe fn caption_geometry(parent: HWND) -> CaptionGeometry {
  let mut rc: RECT = std::mem::zeroed();
  GetClientRect(parent, &mut rc);
  let dpi = dpi(parent);
  let scale = dpi as f64 / 96.0;
  CaptionGeometry {
    client_width: rc.right - rc.left,
    scale,
    state: frame_state(parent),
    resize_band: geometry::resize_band(
      GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi),
      GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi),
      scale,
    ),
  }
}

/// A screen point in the main window's client coordinates.
unsafe fn parent_point(parent: HWND, lp: LPARAM) -> POINT {
  let mut pt = lparam_point(lp);
  ScreenToClient(parent, &mut pt);
  pt
}

unsafe fn chrome_of<'a>(hwnd: HWND) -> Option<&'a Chrome> {
  let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Chrome;
  ptr.as_ref()
}

unsafe fn place(hwnd: HWND, rect: Option<Rect>) {
  if hwnd.is_null() {
    return;
  }
  match rect {
    Some(r) => {
      SetWindowPos(
        hwnd,
        HWND_TOP,
        r.left,
        r.top,
        r.width(),
        r.height(),
        SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
      );
    }
    None => {
      SetWindowPos(
        hwnd,
        null_mut(),
        0,
        0,
        0,
        0,
        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_HIDEWINDOW,
      );
    }
  }
}

unsafe fn layout(chrome: &Chrome) {
  if !chrome.integrated.get() {
    place(chrome.buttons.get(), None);
    place(chrome.band.get(), None);
    return;
  }
  let g = caption_geometry(chrome.parent);
  place(chrome.buttons.get(), g.buttons());
  place(chrome.band.get(), g.band());
  InvalidateRect(chrome.buttons.get(), null_mut(), 0);
}

unsafe fn monitor_autohide(hwnd: HWND) -> Option<(Rect, AutoHideEdges)> {
  let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
  let mut info: MONITORINFO = std::mem::zeroed();
  info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
  if GetMonitorInfoW(monitor, &mut info) == 0 {
    return None;
  }
  let edge = |e: u32| {
    let mut abd: APPBARDATA = std::mem::zeroed();
    abd.cbSize = std::mem::size_of::<APPBARDATA>() as u32;
    abd.uEdge = e;
    abd.rc = info.rcMonitor;
    !(SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut abd) as HWND).is_null()
  };
  Some((
    to_rect(info.rcMonitor),
    AutoHideEdges {
      left: edge(ABE_LEFT),
      top: edge(ABE_TOP),
      right: edge(ABE_RIGHT),
      bottom: edge(ABE_BOTTOM),
    },
  ))
}

/// The main window's subclass, in front of tao's.
unsafe extern "system" fn parent_proc(
  hwnd: HWND,
  msg: u32,
  wp: WPARAM,
  lp: LPARAM,
  _id: usize,
  data: usize,
) -> LRESULT {
  let chrome = &*(data as *const Chrome);
  match msg {
    WM_NCCALCSIZE if wp != 0 && chrome.integrated.get() && has_caption(hwnd) => {
      let params = &mut *(lp as *mut NCCALCSIZE_PARAMS);
      let window = to_rect(params.rgrc[0]);
      let result = DefSubclassProc(hwnd, msg, wp, lp);
      let state = frame_state(hwnd);
      // Windows 10 draws its 1 px top frame line in the non-client area.
      let top_border = if chrome.win11 { 0 } else { 1 };
      let mut client = geometry::client_rect(window, to_rect(params.rgrc[0]), state, top_border);
      if state == FrameState::Maximized {
        if let Some((monitor, edges)) = monitor_autohide(hwnd) {
          client = geometry::leave_room_for_autohide(client, monitor, edges);
        }
      }
      params.rgrc[0] = from_rect(client);
      result
    }
    WM_NCHITTEST if chrome.integrated.get() => {
      let result = DefSubclassProc(hwnd, msg, wp, lp);
      // DefWindowProc still reports the removed caption's parts; inside the
      // client area our geometry decides (side frames keep the system's).
      let pt = parent_point(hwnd, lp);
      let mut rc: RECT = std::mem::zeroed();
      GetClientRect(hwnd, &mut rc);
      if pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom {
        let hit = caption_geometry(hwnd).hit_test(pt.x, pt.y);
        return hit_code(hit) as LRESULT;
      }
      result
    }
    WM_NCACTIVATE => {
      chrome.active.set(wp != 0);
      InvalidateRect(chrome.buttons.get(), null_mut(), 0);
      DefSubclassProc(hwnd, msg, wp, lp)
    }
    WM_SIZE | WM_WINDOWPOSCHANGED | WM_DPICHANGED | WM_STYLECHANGED => {
      let result = DefSubclassProc(hwnd, msg, wp, lp);
      layout(chrome);
      result
    }
    WM_SETTINGCHANGE | WM_THEMECHANGED => {
      let result = DefSubclassProc(hwnd, msg, wp, lp);
      layout(chrome);
      result
    }
    WM_NCDESTROY => {
      let result = DefSubclassProc(hwnd, msg, wp, lp);
      let (font, _) = chrome.font.get();
      if !font.is_null() {
        DeleteObject(font);
      }
      drop(Box::from_raw(data as *mut Chrome));
      result
    }
    _ => DefSubclassProc(hwnd, msg, wp, lp),
  }
}

unsafe fn store_create_param(hwnd: HWND, lp: LPARAM) {
  let cs = &*(lp as *const CREATESTRUCTW);
  SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
}

unsafe fn track_leave(chrome: &Chrome, hwnd: HWND) {
  if chrome.tracking.get() {
    return;
  }
  let mut tme = TRACKMOUSEEVENT {
    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
    dwFlags: TME_LEAVE | TME_NONCLIENT,
    hwndTrack: hwnd,
    dwHoverTime: 0,
  };
  if TrackMouseEvent(&mut tme) != 0 {
    chrome.tracking.set(true);
  }
}

unsafe fn set_hover(chrome: &Chrome, hover: Option<Button>) {
  if chrome.hover.get() != hover {
    chrome.hover.set(hover);
    InvalidateRect(chrome.buttons.get(), null_mut(), 0);
  }
}

/// The system menu (Restore, Move, Size, Minimise, Maximise, Close) at a
/// screen point, as a right-click on a caption shows it.
unsafe fn show_system_menu(parent: HWND, x: i32, y: i32) {
  let menu = GetSystemMenu(parent, 0);
  if menu.is_null() {
    return;
  }
  let maxed = IsZoomed(parent) != 0;
  let set = |id: u32, enabled: bool| {
    EnableMenuItem(
      menu,
      id,
      MF_BYCOMMAND | if enabled { MF_ENABLED } else { MF_GRAYED },
    );
  };
  set(SC_RESTORE, maxed);
  set(SC_MOVE, !maxed);
  set(SC_SIZE, !maxed);
  set(SC_MINIMIZE, true);
  set(SC_MAXIMIZE, !maxed);
  set(SC_CLOSE, true);
  SetMenuDefaultItem(menu, SC_CLOSE, 0);
  let align = if GetSystemMetrics(SM_MENUDROPALIGNMENT) != 0 {
    TPM_RIGHTALIGN
  } else {
    TPM_LEFTALIGN
  };
  SetForegroundWindow(parent);
  let cmd = TrackPopupMenu(
    menu,
    TPM_RETURNCMD | TPM_RIGHTBUTTON | align,
    x,
    y,
    0,
    parent,
    null_mut(),
  );
  if cmd != 0 {
    PostMessageW(parent, WM_SYSCOMMAND, cmd as usize, 0);
  }
}

unsafe fn click(parent: HWND, button: Button) {
  let cmd = match button {
    Button::Minimize => SC_MINIMIZE,
    Button::Maximize if IsZoomed(parent) != 0 => SC_RESTORE,
    Button::Maximize => SC_MAXIMIZE,
    Button::Close => SC_CLOSE,
  };
  PostMessageW(parent, WM_SYSCOMMAND, cmd as usize, 0);
}

unsafe extern "system" fn buttons_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
  if msg == WM_NCCREATE {
    store_create_param(hwnd, lp);
    return DefWindowProcW(hwnd, msg, wp, lp);
  }
  let Some(chrome) = chrome_of(hwnd) else {
    return DefWindowProcW(hwnd, msg, wp, lp);
  };
  let parent = chrome.parent;
  match msg {
    WM_NCHITTEST => {
      let pt = parent_point(parent, lp);
      match caption_geometry(parent).hit_test(pt.x, pt.y) {
        Hit::Client => HTNOWHERE as LRESULT,
        hit => hit_code(hit) as LRESULT,
      }
    }
    WM_NCMOUSEMOVE => {
      track_leave(chrome, hwnd);
      let hover = button_from_code(wp);
      if chrome.pressed.get().is_some() && chrome.pressed.get() != hover {
        // Pressed and dragged off the button: show it released.
        set_hover(chrome, None);
      } else {
        set_hover(chrome, hover);
      }
      0
    }
    WM_NCMOUSELEAVE => {
      chrome.tracking.set(false);
      chrome.pressed.set(None);
      set_hover(chrome, None);
      0
    }
    WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {
      if is_resize_code(wp) {
        return SendMessageW(parent, WM_NCLBUTTONDOWN, wp, lp);
      }
      if let Some(button) = button_from_code(wp) {
        chrome.pressed.set(Some(button));
        chrome.hover.set(Some(button));
        InvalidateRect(hwnd, null_mut(), 0);
      }
      0
    }
    WM_NCLBUTTONUP => {
      let pressed = chrome.pressed.replace(None);
      InvalidateRect(hwnd, null_mut(), 0);
      if let (Some(p), Some(b)) = (pressed, button_from_code(wp)) {
        if p == b {
          click(parent, b);
        }
      }
      0
    }
    WM_NCRBUTTONDOWN => 0,
    WM_NCRBUTTONUP => {
      let pt = lparam_point(lp);
      show_system_menu(parent, pt.x, pt.y);
      0
    }
    WM_ERASEBKGND => 1,
    WM_PAINT => {
      paint_buttons(chrome, hwnd);
      0
    }
    _ => DefWindowProcW(hwnd, msg, wp, lp),
  }
}

unsafe extern "system" fn band_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
  if msg == WM_NCCREATE {
    store_create_param(hwnd, lp);
    return DefWindowProcW(hwnd, msg, wp, lp);
  }
  let Some(chrome) = chrome_of(hwnd) else {
    return DefWindowProcW(hwnd, msg, wp, lp);
  };
  let parent = chrome.parent;
  match msg {
    WM_NCHITTEST => {
      let pt = parent_point(parent, lp);
      match caption_geometry(parent).hit_test(pt.x, pt.y) {
        Hit::Client => HTNOWHERE as LRESULT,
        hit => hit_code(hit) as LRESULT,
      }
    }
    // Sizing from the top edge, and a double-click on it (which stretches
    // the window to the monitor's height), belong to the main window.
    WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if is_resize_code(wp) => {
      SendMessageW(parent, msg, wp, lp)
    }
    WM_ERASEBKGND => 1,
    WM_PAINT => {
      let mut ps: PAINTSTRUCT = std::mem::zeroed();
      let hdc = BeginPaint(hwnd, &mut ps);
      let brush = CreateSolidBrush(parse_hex(STRIP_BACKGROUND));
      FillRect(hdc, &ps.rcPaint, brush);
      DeleteObject(brush);
      EndPaint(hwnd, &ps);
      0
    }
    _ => DefWindowProcW(hwnd, msg, wp, lp),
  }
}

/// Windows 11 dark caption button colours (Windows 10 in brackets where it
/// differs), on the strip's black.
struct Palette {
  background: COLORREF,
  hover: COLORREF,
  pressed: COLORREF,
  close_hover: COLORREF,
  close_pressed: COLORREF,
  glyph: COLORREF,
  glyph_inactive: COLORREF,
  glyph_close_active: COLORREF,
}

fn palette(win11: bool) -> Palette {
  Palette {
    background: parse_hex(STRIP_BACKGROUND),
    // Subtle fills: white at ~12 % / ~8 % over black.
    hover: rgb(0x1f, 0x1f, 0x1f),
    pressed: rgb(0x16, 0x16, 0x16),
    close_hover: if win11 {
      rgb(0xc4, 0x2b, 0x1c)
    } else {
      rgb(0xe8, 0x11, 0x23)
    },
    close_pressed: if win11 {
      rgb(0xb0, 0x27, 0x19)
    } else {
      rgb(0xf1, 0x70, 0x7a)
    },
    glyph: rgb(0xff, 0xff, 0xff),
    // Inactive window: glyphs dim (TextFillColorTertiary, #FFFFFF at 54 %).
    glyph_inactive: rgb(0x8b, 0x8b, 0x8b),
    glyph_close_active: rgb(0xff, 0xff, 0xff),
  }
}

/// Segoe Fluent Icons (Windows 11) / Segoe MDL2 Assets (Windows 10), the
/// fonts the system draws its caption glyphs with.
fn glyph(button: Button, maximized: bool) -> u16 {
  match button {
    Button::Minimize => 0xE921,
    Button::Maximize if maximized => 0xE923,
    Button::Maximize => 0xE922,
    Button::Close => 0xE8BB,
  }
}

unsafe fn glyph_font(chrome: &Chrome, dpi: u32) -> HFONT {
  let (font, font_dpi) = chrome.font.get();
  if !font.is_null() && font_dpi == dpi {
    return font;
  }
  if !font.is_null() {
    DeleteObject(font);
  }
  let face = wide(if chrome.win11 {
    "Segoe Fluent Icons"
  } else {
    "Segoe MDL2 Assets"
  });
  let height = -((10.0 * dpi as f64 / 96.0).round() as i32);
  let font = CreateFontW(
    height,
    0,
    0,
    0,
    FW_NORMAL as i32,
    0,
    0,
    0,
    DEFAULT_CHARSET as u32,
    OUT_DEFAULT_PRECIS as u32,
    CLIP_DEFAULT_PRECIS as u32,
    ANTIALIASED_QUALITY as u32,
    DEFAULT_PITCH as u32,
    face.as_ptr(),
  );
  chrome.font.set((font, dpi));
  font
}

unsafe fn paint_buttons(chrome: &Chrome, hwnd: HWND) {
  let mut ps: PAINTSTRUCT = std::mem::zeroed();
  let hdc = BeginPaint(hwnd, &mut ps);
  let mut rc: RECT = std::mem::zeroed();
  GetClientRect(hwnd, &mut rc);
  let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
  if w > 0 && h > 0 {
    // Double-buffered: no flicker while hovering.
    let mem = CreateCompatibleDC(hdc);
    let bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem, bmp);
    let pal = palette(chrome.win11);
    let fill = |r: &RECT, color: COLORREF| {
      let brush = CreateSolidBrush(color);
      FillRect(mem, r, brush);
      DeleteObject(brush);
    };
    fill(&rc, pal.background);

    let parent = chrome.parent;
    let g = caption_geometry(parent);
    let origin = g.buttons().map_or(0, |b| b.left);
    let maximized = g.state == FrameState::Maximized;
    let font = glyph_font(chrome, dpi(parent));
    let old_font = SelectObject(mem, font);
    SetBkMode(mem, TRANSPARENT as i32);
    for button in Button::ALL {
      let Some(r) = g.button_rect(button) else {
        continue;
      };
      let mut r = from_rect(Rect::new(r.left - origin, 0, r.right - origin, h));
      let hovered = chrome.hover.get() == Some(button);
      let pressed = hovered && chrome.pressed.get() == Some(button);
      let is_close = button == Button::Close;
      let background = match (is_close, pressed, hovered) {
        (true, true, _) => Some(pal.close_pressed),
        (true, false, true) => Some(pal.close_hover),
        (false, true, _) => Some(pal.pressed),
        (false, false, true) => Some(pal.hover),
        _ => None,
      };
      if let Some(color) = background {
        fill(&r, color);
      }
      let color = if is_close && hovered {
        pal.glyph_close_active
      } else if chrome.active.get() || hovered {
        pal.glyph
      } else {
        pal.glyph_inactive
      };
      SetTextColor(mem, color);
      let text = [glyph(button, maximized)];
      DrawTextW(
        mem,
        text.as_ptr(),
        1,
        &mut r,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
      );
    }
    BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old_font);
    SelectObject(mem, old_bmp);
    DeleteObject(bmp);
    DeleteDC(mem);
  }
  EndPaint(hwnd, &ps);
}

unsafe fn register_class(
  name: &[u16],
  proc_: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
  dblclks: bool,
) {
  let class = WNDCLASSEXW {
    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
    style: if dblclks { CS_DBLCLKS } else { 0 },
    lpfnWndProc: Some(proc_),
    cbClsExtra: 0,
    cbWndExtra: 0,
    hInstance: GetModuleHandleW(null_mut()),
    hIcon: null_mut(),
    hCursor: LoadCursorW(null_mut(), IDC_ARROW),
    hbrBackground: null_mut(),
    lpszMenuName: null_mut(),
    lpszClassName: name.as_ptr(),
    hIconSm: null_mut(),
  };
  // A second registration (another window) fails harmlessly.
  RegisterClassExW(&class);
}

/// `layered`: a layered child window is composed by DWM as its own surface,
/// in z-order with WebView2's own layered presentation window
/// ("Intermediate D3D Window"). A plain child draws into the main window's
/// surface, which DWM composes under every layered child, so the page would
/// cover it. Layered child windows need Windows 8+ in the app manifest
/// (build.rs).
unsafe fn create_child(parent: HWND, class: &[u16], chrome: *const Chrome, layered: bool) -> HWND {
  let hwnd = CreateWindowExW(
    if layered {
      WS_EX_LAYERED | WS_EX_NOACTIVATE
    } else {
      WS_EX_NOACTIVATE
    },
    class.as_ptr(),
    null_mut(),
    WS_CHILD | WS_CLIPSIBLINGS,
    0,
    0,
    0,
    0,
    parent,
    null_mut(),
    GetModuleHandleW(null_mut()),
    chrome as *const core::ffi::c_void,
  );
  if layered && !hwnd.is_null() {
    SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
  }
  hwnd
}

/// Windows 11 is build 22000 and later.
fn is_windows_11() -> bool {
  windows_version::OsVersion::current().build >= 22000
}

/// Subclasses the (hidden, just built) main window and adds the caption
/// button and resize-band windows; with `integrated` the caption is removed
/// at once. Logs and leaves the system frame in place on failure.
pub fn install(app: &AppHandle, window: &WebviewWindow, integrated: bool) {
  let hwnd = match window.hwnd() {
    Ok(h) => h.0 as HWND,
    Err(err) => {
      crate::web_server::log_host(app, &format!("window chrome: no HWND: {err}"));
      return;
    }
  };
  let win11 = is_windows_11();
  unsafe {
    if win11 {
      let round = DWMWCP_ROUND;
      DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE as u32,
        &round as *const _ as *const core::ffi::c_void,
        std::mem::size_of_val(&round) as u32,
      );
    }
    let buttons_class = wide(BUTTONS_CLASS);
    let band_class = wide(BAND_CLASS);
    register_class(&buttons_class, buttons_proc, false);
    register_class(&band_class, band_proc, true);

    let chrome = Box::into_raw(Box::new(Chrome {
      parent: hwnd,
      buttons: Cell::new(null_mut()),
      band: Cell::new(null_mut()),
      hover: Cell::new(None),
      pressed: Cell::new(None),
      tracking: Cell::new(false),
      active: Cell::new(true),
      win11,
      font: Cell::new((null_mut(), 0)),
      integrated: Cell::new(integrated),
    }));
    if SetWindowSubclass(hwnd, Some(parent_proc), SUBCLASS_ID, chrome as usize) == 0 {
      drop(Box::from_raw(chrome));
      crate::web_server::log_host(
        app,
        "window chrome: subclass failed; keeping the system caption",
      );
      return;
    }
    let buttons = create_child(hwnd, &buttons_class, chrome, true);
    // The band draws nothing visible: under the page is right for it.
    let band = create_child(hwnd, &band_class, chrome, false);
    (*chrome).buttons.set(buttons);
    (*chrome).band.set(band);
    // Recompute the frame now that the subclass answers WM_NCCALCSIZE.
    SetWindowPos(
      hwnd,
      null_mut(),
      0,
      0,
      0,
      0,
      SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
    );
    layout(&*chrome);
    let g = caption_geometry(hwnd);
    crate::web_server::log_host(
      app,
      &format!(
        "window chrome: windows {}, {}; buttons {:?}, resize band {} px, scale {}",
        if win11 { "11" } else { "10" },
        if integrated {
          "caption removed (overlay)"
        } else {
          "system title bar (native)"
        },
        g.buttons(),
        g.resize_band,
        g.scale
      ),
    );
    if buttons.is_null() || band.is_null() {
      crate::web_server::log_host(
        app,
        "window chrome: a caption child window failed to create",
      );
    }
  }
}

/// Switches between overlay (`on`) and the ordinary system title bar at run
/// time. In the normal state the window grows or shrinks at the top by the
/// caption height, so the client area (the page) keeps its size and place on
/// screen and the page does not reflow; if that would push the window above
/// the monitor's work area, the window keeps its place and the page area
/// changes height instead. Maximised and snapped windows keep their frame.
/// Main thread only.
pub fn set_integrated(window: &WebviewWindow, on: bool) {
  let Ok(hwnd) = window.hwnd().map(|h| h.0 as HWND) else {
    return;
  };
  unsafe {
    let mut data = 0usize;
    if GetWindowSubclass(hwnd, Some(parent_proc), SUBCLASS_ID, &mut data) == 0 || data == 0 {
      return;
    }
    let chrome = &*(data as *const Chrome);
    if chrome.integrated.get() == on {
      return;
    }
    let state = frame_state(hwnd);
    let mut wr: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut wr);
    let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
    let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let mut frame: RECT = std::mem::zeroed();
    AdjustWindowRectExForDpi(&mut frame, style, 0, ex_style, dpi(hwnd));
    let top_border = if chrome.win11 { 0 } else { 1 };
    let delta = geometry::caption_delta(-frame.top, top_border);
    chrome.integrated.set(on);
    let work = work_area(hwnd);
    match geometry::keep_client_in_place(to_rect(wr), delta, on, state, work) {
      Some(r) => {
        SetWindowPos(
          hwnd,
          null_mut(),
          r.left,
          r.top,
          r.width(),
          r.height(),
          SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
      }
      None => {
        SetWindowPos(
          hwnd,
          null_mut(),
          0,
          0,
          0,
          0,
          SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
      }
    }
    layout(chrome);
  }
}

unsafe fn work_area(hwnd: HWND) -> Option<Rect> {
  let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
  let mut info: MONITORINFO = std::mem::zeroed();
  info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
  (GetMonitorInfoW(monitor, &mut info) != 0).then(|| to_rect(info.rcWork))
}
