// OWNER: titlebar.
//
// Pure geometry for the integrated title bar: no OS calls, so it is unit
// tested on every platform. Lengths are CSS px (= DIP at 100 % page zoom)
// unless a name says `px` (physical pixels).

/// Height of the title strip the page draws at the top of the window.
/// Matches the web UI's `CORE_TITLEBAR_HEIGHT_PX`, which its layouts already
/// reserve; the host owns the value from now on (`--desktop-titlebar-height`).
pub const STRIP_HEIGHT: f64 = 34.0;
/// The hairline the page draws along the bottom of the strip. The Windows
/// caption buttons stop above it so the line runs the full width.
pub const STRIP_BORDER: f64 = 1.0;
/// Colour of the strip (and of the Windows caption buttons' background).
pub const STRIP_BACKGROUND: &str = "#000000";
/// Windows 10/11 caption button width (all DPIs scale from 46 DIP).
pub const CAPTION_BUTTON_WIDTH: f64 = 46.0;
/// Minimise, maximise/restore, close.
pub const CAPTION_BUTTON_COUNT: i32 = 3;
/// Width of the top corner zones that resize diagonally.
pub const RESIZE_CORNER: f64 = 16.0;
/// Room the Windows caption buttons take at the right of the strip.
pub const WINDOWS_INSET_RIGHT: f64 = CAPTION_BUTTON_WIDTH * CAPTION_BUTTON_COUNT as f64;

/// macOS strip height: the standard title bar's 28 pt, so the system traffic
/// lights sit centred on it at their own place in both title-bar modes (the
/// app does not move them: a custom inset would misplace them as soon as the
/// window switches to the ordinary title bar).
pub const MAC_STRIP_HEIGHT: f64 = 28.0;
/// macOS 12-15 standard window buttons: the close button's left edge (an
/// estimate until measured at run time), 14 pt wide frames, 20 pt apart.
pub const MAC_DEFAULT_CLOSE_X: f64 = 7.0;
pub const MAC_BUTTON_WIDTH: f64 = 14.0;
pub const MAC_BUTTON_SPACING: f64 = 20.0;

/// Content padding the page keeps at the left of the strip on macOS so
/// nothing sits under the traffic lights: the buttons plus the same gap on
/// both sides.
pub fn mac_inset_left(close_x: f64, spacing: f64, button_width: f64) -> f64 {
  (close_x + 2.0 * spacing + button_width + close_x).ceil()
}

/// A rectangle in physical pixels, `right`/`bottom` exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
  pub left: i32,
  pub top: i32,
  pub right: i32,
  pub bottom: i32,
}

impl Rect {
  pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
    Self {
      left,
      top,
      right,
      bottom,
    }
  }
  pub fn width(&self) -> i32 {
    self.right - self.left
  }
  pub fn height(&self) -> i32 {
    self.bottom - self.top
  }
  pub fn contains(&self, x: i32, y: i32) -> bool {
    x >= self.left && x < self.right && y >= self.top && y < self.bottom
  }
  pub fn is_empty(&self) -> bool {
    self.width() <= 0 || self.height() <= 0
  }
}

/// What a point in the window's client area is, for `WM_NCHITTEST`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
  /// The page (including its drag region, which WebView2 handles).
  Client,
  Top,
  TopLeft,
  TopRight,
  Minimize,
  Maximize,
  Close,
}

/// The three Windows caption buttons, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
  Minimize,
  Maximize,
  Close,
}

impl Button {
  pub const ALL: [Button; 3] = [Button::Minimize, Button::Maximize, Button::Close];

  pub fn index(self) -> i32 {
    match self {
      Button::Minimize => 0,
      Button::Maximize => 1,
      Button::Close => 2,
    }
  }

  pub fn hit(self) -> Hit {
    match self {
      Button::Minimize => Hit::Minimize,
      Button::Maximize => Hit::Maximize,
      Button::Close => Hit::Close,
    }
  }

  pub fn from_hit(hit: Hit) -> Option<Button> {
    match hit {
      Hit::Minimize => Some(Button::Minimize),
      Hit::Maximize => Some(Button::Maximize),
      Hit::Close => Some(Button::Close),
      _ => None,
    }
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameState {
  Normal,
  Maximized,
  Fullscreen,
}

/// Where the Windows caption buttons and the top resize band go inside the
/// client area, which (with the caption removed) starts at the window's top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptionGeometry {
  /// Client width in physical pixels.
  pub client_width: i32,
  /// DPI / 96.
  pub scale: f64,
  pub state: FrameState,
  /// Height of the top resize band in physical pixels (normal state only).
  pub resize_band: i32,
}

impl CaptionGeometry {
  pub fn px(&self, len: f64) -> i32 {
    (len * self.scale).round() as i32
  }

  pub fn button_width(&self) -> i32 {
    self.px(CAPTION_BUTTON_WIDTH).max(1)
  }

  /// The caption buttons, flush with the top-right corner; `None` in full
  /// screen (no window controls there, as on every Windows app).
  pub fn buttons(&self) -> Option<Rect> {
    if self.state == FrameState::Fullscreen {
      return None;
    }
    let width = self.button_width() * CAPTION_BUTTON_COUNT;
    let height = self.px(STRIP_HEIGHT - STRIP_BORDER).max(1);
    let left = (self.client_width - width).max(0);
    let rect = Rect::new(left, 0, self.client_width, height);
    (!rect.is_empty()).then_some(rect)
  }

  pub fn button_rect(&self, button: Button) -> Option<Rect> {
    let all = self.buttons()?;
    let w = self.button_width();
    let left = all.left + button.index() * w;
    let right = if button == Button::Close {
      all.right
    } else {
      left + w
    };
    Some(Rect::new(left, all.top, right, all.bottom))
  }

  /// The invisible top resize band left of the buttons (the buttons answer
  /// the band themselves above their own area). Only in the normal state: a
  /// maximised or full-screen window does not resize from its top edge.
  pub fn band(&self) -> Option<Rect> {
    if self.state != FrameState::Normal || self.resize_band <= 0 {
      return None;
    }
    let right = self.buttons().map_or(self.client_width, |b| b.left);
    let rect = Rect::new(0, 0, right, self.resize_band);
    (!rect.is_empty()).then_some(rect)
  }

  /// Hit test for a point in client coordinates (physical pixels).
  pub fn hit_test(&self, x: i32, y: i32) -> Hit {
    if x < 0 || y < 0 || x >= self.client_width {
      return Hit::Client;
    }
    if self.state == FrameState::Normal && y < self.resize_band {
      let corner = self.px(RESIZE_CORNER);
      return if x < corner {
        Hit::TopLeft
      } else if x >= self.client_width - corner {
        Hit::TopRight
      } else {
        Hit::Top
      };
    }
    for button in Button::ALL {
      if self.button_rect(button).is_some_and(|r| r.contains(x, y)) {
        return button.hit();
      }
    }
    Hit::Client
  }
}

/// Height of the top resize band: the system's sizing frame (as for the
/// invisible side borders) minus the visible 1-DIP border, which on a normal
/// window lies inside the band. Measured on Windows 11 at 150 %: a standard
/// window resizes from its top 9 px, and 5 + 6 - 2 = 9.
pub fn resize_band(size_frame: i32, padded_border: i32, scale: f64) -> i32 {
  let border = (scale.round() as i32).max(1);
  (size_frame + padded_border - border).max(1)
}

/// `WM_NCCALCSIZE`: the client rectangle with the caption removed.
/// `window` is the proposed window rectangle, `default_client` what
/// `DefWindowProc` computed for it (side and bottom frames kept, so the
/// system keeps drawing the shadow and handling side/bottom resizing).
/// - normal: the client starts at the window's top (plus `top_border`, the
///   1 px Windows 10 needs to draw its top frame line);
/// - maximised: the window hangs off the monitor by the frame thickness on
///   every side, so the top is inset by the same amount as the left
///   (otherwise the strip would be cut off).
pub fn client_rect(window: Rect, default_client: Rect, state: FrameState, top_border: i32) -> Rect {
  match state {
    FrameState::Fullscreen => default_client,
    FrameState::Maximized => Rect {
      top: window.top + (default_client.left - window.left).max(0),
      ..default_client
    },
    FrameState::Normal => Rect {
      top: window.top + top_border.max(0),
      ..default_client
    },
  }
}

/// Height the system caption adds at the top compared with overlay mode: the
/// whole top frame (`-AdjustWindowRectExForDpi(..).top`) minus what overlay
/// keeps (the 1 px top line on Windows 10).
pub fn caption_delta(top_frame: i32, top_border: i32) -> i32 {
  (top_frame - top_border).max(0)
}

/// The window rectangle that keeps the client area (the page) in the same
/// place on screen when the caption is removed (`to_overlay`) or added back:
/// the window's top moves by `delta`. `None`: leave the window as it is
/// (maximised or full screen, or no room above the work area's top).
pub fn keep_client_in_place(
  window: Rect,
  delta: i32,
  to_overlay: bool,
  state: FrameState,
  work: Option<Rect>,
) -> Option<Rect> {
  if state != FrameState::Normal || delta <= 0 {
    return None;
  }
  if to_overlay {
    return Some(Rect {
      top: window.top + delta,
      ..window
    });
  }
  let top = window.top - delta;
  if work.is_some_and(|w| top < w.top) {
    return None;
  }
  Some(Rect { top, ..window })
}

/// Edges of a monitor that host an auto-hide taskbar: left, top, right, bottom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AutoHideEdges {
  pub left: bool,
  pub top: bool,
  pub right: bool,
  pub bottom: bool,
}

/// Pixels a maximised window leaves free on an auto-hide taskbar's edge, so
/// the taskbar can still be revealed (a client covering the whole monitor
/// reads as full screen and keeps it hidden).
pub const AUTOHIDE_GAP: i32 = 2;

/// Pulls a maximised client rectangle back from monitor edges that host an
/// auto-hide taskbar.
pub fn leave_room_for_autohide(client: Rect, monitor: Rect, edges: AutoHideEdges) -> Rect {
  let mut r = client;
  if edges.left && r.left <= monitor.left {
    r.left = monitor.left + AUTOHIDE_GAP;
  }
  if edges.top && r.top <= monitor.top {
    r.top = monitor.top + AUTOHIDE_GAP;
  }
  if edges.right && r.right >= monitor.right {
    r.right = monitor.right - AUTOHIDE_GAP;
  }
  if edges.bottom && r.bottom >= monitor.bottom {
    r.bottom = monitor.bottom - AUTOHIDE_GAP;
  }
  r
}

#[cfg(test)]
mod tests {
  use super::*;

  fn geo(width: i32, scale: f64, state: FrameState) -> CaptionGeometry {
    CaptionGeometry {
      client_width: width,
      scale,
      state,
      resize_band: resize_band(
        if scale > 1.4 { 5 } else { 4 },
        (4.0 * scale).round() as i32,
        scale,
      ),
    }
  }

  #[test]
  fn buttons_at_100_percent() {
    let g = geo(1280, 1.0, FrameState::Normal);
    assert_eq!(g.buttons(), Some(Rect::new(1280 - 138, 0, 1280, 33)));
    assert_eq!(
      g.button_rect(Button::Minimize),
      Some(Rect::new(1142, 0, 1188, 33))
    );
    assert_eq!(
      g.button_rect(Button::Maximize),
      Some(Rect::new(1188, 0, 1234, 33))
    );
    assert_eq!(
      g.button_rect(Button::Close),
      Some(Rect::new(1234, 0, 1280, 33))
    );
  }

  #[test]
  fn buttons_at_150_percent_end_at_the_right_edge() {
    let g = geo(1920, 1.5, FrameState::Normal);
    // 46 * 1.5 = 69 px per button, (34 - 1) * 1.5 = 49.5 -> 50 px tall.
    assert_eq!(g.buttons(), Some(Rect::new(1920 - 207, 0, 1920, 50)));
    let close = g.button_rect(Button::Close).unwrap();
    assert_eq!(close.right, 1920);
    assert_eq!(close.width(), 69);
  }

  #[test]
  fn buttons_at_125_percent_round_like_the_system() {
    let g = geo(1600, 1.25, FrameState::Normal);
    // 57.5 rounds to 58 per button; close takes whatever is left of 3 * 58.
    let all = g.buttons().unwrap();
    assert_eq!(all.width(), 174);
    assert_eq!(all.height(), 41);
    assert_eq!(g.button_rect(Button::Close).unwrap().right, 1600);
  }

  #[test]
  fn no_controls_in_full_screen() {
    let g = geo(1920, 1.0, FrameState::Fullscreen);
    assert_eq!(g.buttons(), None);
    assert_eq!(g.band(), None);
    assert_eq!(g.hit_test(1919, 0), Hit::Client);
    assert_eq!(g.hit_test(5, 0), Hit::Client);
  }

  #[test]
  fn top_band_only_when_normal() {
    let normal = geo(1280, 1.0, FrameState::Normal);
    assert_eq!(normal.resize_band, 7);
    assert_eq!(normal.band(), Some(Rect::new(0, 0, 1142, 7)));
    let maxed = geo(1280, 1.0, FrameState::Maximized);
    assert_eq!(maxed.band(), None);
    // Fitts: maximised, the very top pixel of the close button is the button.
    assert_eq!(maxed.hit_test(1279, 0), Hit::Close);
    assert_eq!(maxed.hit_test(600, 0), Hit::Client);
  }

  #[test]
  fn hit_test_regions() {
    let g = geo(1280, 1.0, FrameState::Normal);
    assert_eq!(g.hit_test(600, 0), Hit::Top);
    assert_eq!(g.hit_test(600, 6), Hit::Top);
    assert_eq!(g.hit_test(600, 7), Hit::Client);
    assert_eq!(g.hit_test(3, 2), Hit::TopLeft);
    assert_eq!(g.hit_test(1278, 2), Hit::TopRight);
    // Below the band, the buttons.
    assert_eq!(g.hit_test(1150, 10), Hit::Minimize);
    assert_eq!(g.hit_test(1200, 20), Hit::Maximize);
    assert_eq!(g.hit_test(1270, 32), Hit::Close);
    // The strip's hairline row and everything below belong to the page.
    assert_eq!(g.hit_test(1270, 33), Hit::Client);
    assert_eq!(g.hit_test(1270, 400), Hit::Client);
    // Left of the buttons in the strip: the page (its drag region).
    assert_eq!(g.hit_test(1141, 20), Hit::Client);
    // Outside the client area.
    assert_eq!(g.hit_test(-1, 2), Hit::Client);
    assert_eq!(g.hit_test(1280, 2), Hit::Client);
  }

  #[test]
  fn band_matches_a_standard_window_at_150_percent() {
    // Measured on Windows 11 (build 26100): GetSystemMetricsForDpi at 144
    // dpi gives SM_CYSIZEFRAME 5 and SM_CXPADDEDBORDER 6, and a standard
    // captioned window answers HTTOP for its top 9 px.
    assert_eq!(resize_band(5, 6, 1.5), 9);
    assert_eq!(resize_band(4, 4, 1.0), 7);
    assert_eq!(resize_band(5, 8, 2.0), 11);
    assert_eq!(resize_band(0, 0, 1.0), 1);
  }

  #[test]
  fn narrow_window_keeps_buttons_inside() {
    let g = geo(100, 1.0, FrameState::Normal);
    let all = g.buttons().unwrap();
    assert_eq!(all.left, 0);
    assert_eq!(all.right, 100);
    assert_eq!(g.band(), None);
  }

  #[test]
  fn client_rect_normal_removes_the_caption() {
    let window = Rect::new(100, 50, 1380, 900);
    let default_client = Rect::new(108, 81, 1372, 892);
    assert_eq!(
      client_rect(window, default_client, FrameState::Normal, 0),
      Rect::new(108, 50, 1372, 892)
    );
    // Windows 10 keeps a 1 px top frame line.
    assert_eq!(
      client_rect(window, default_client, FrameState::Normal, 1).top,
      51
    );
  }

  #[test]
  fn client_rect_maximized_is_inset_by_the_frame() {
    // A maximised window on a 1920x1040 work area hangs 11 px off each edge.
    let window = Rect::new(-11, -11, 1931, 1051);
    let default_client = Rect::new(0, 34, 1920, 1040);
    assert_eq!(
      client_rect(window, default_client, FrameState::Maximized, 1),
      Rect::new(0, 0, 1920, 1040)
    );
  }

  #[test]
  fn client_rect_full_screen_is_untouched() {
    let window = Rect::new(0, 0, 1920, 1080);
    assert_eq!(
      client_rect(window, window, FrameState::Fullscreen, 1),
      window
    );
  }

  #[test]
  fn autohide_taskbar_keeps_a_gap() {
    let monitor = Rect::new(0, 0, 1920, 1080);
    let client = Rect::new(0, 0, 1920, 1080);
    let none = leave_room_for_autohide(client, monitor, AutoHideEdges::default());
    assert_eq!(none, client);
    let bottom = AutoHideEdges {
      bottom: true,
      ..Default::default()
    };
    assert_eq!(
      leave_room_for_autohide(client, monitor, bottom),
      Rect::new(0, 0, 1920, 1078)
    );
    let left_top = AutoHideEdges {
      left: true,
      top: true,
      ..Default::default()
    };
    assert_eq!(
      leave_room_for_autohide(client, monitor, left_top),
      Rect::new(2, 2, 1920, 1080)
    );
    // A second monitor at x >= 1920 is judged by its own edges.
    let m2 = Rect::new(1920, 0, 3840, 1080);
    let c2 = Rect::new(1920, 0, 3840, 1040);
    let right = AutoHideEdges {
      right: true,
      ..Default::default()
    };
    assert_eq!(
      leave_room_for_autohide(c2, m2, right),
      Rect::new(1920, 0, 3838, 1040)
    );
  }

  #[test]
  fn caption_switch_keeps_the_page_in_place() {
    // Windows 11 at 150 %: a captioned window's client starts 45 px below
    // its top (measured); overlay keeps none of that.
    assert_eq!(caption_delta(45, 0), 45);
    assert_eq!(caption_delta(31, 1), 30);
    assert_eq!(caption_delta(0, 1), 0);
    let work = Some(Rect::new(0, 0, 2400, 1528));
    let w = Rect::new(100, 200, 1500, 1100);
    // To native: the window grows upwards by the caption.
    assert_eq!(
      keep_client_in_place(w, 45, false, FrameState::Normal, work),
      Some(Rect::new(100, 155, 1500, 1100))
    );
    // To overlay: it shrinks from the top.
    assert_eq!(
      keep_client_in_place(
        Rect::new(100, 155, 1500, 1100),
        45,
        true,
        FrameState::Normal,
        work
      ),
      Some(w)
    );
    // No room above the work area: keep the window (the page gets shorter).
    assert_eq!(
      keep_client_in_place(
        Rect::new(0, 20, 1500, 900),
        45,
        false,
        FrameState::Normal,
        work
      ),
      None
    );
    assert_eq!(
      keep_client_in_place(w, 45, false, FrameState::Maximized, work),
      None
    );
    assert_eq!(
      keep_client_in_place(w, 45, true, FrameState::Fullscreen, work),
      None
    );
  }

  #[test]
  fn mac_insets() {
    // 7 + 2 * 20 + 14 + 7 = 68
    assert_eq!(
      mac_inset_left(MAC_DEFAULT_CLOSE_X, MAC_BUTTON_SPACING, MAC_BUTTON_WIDTH),
      68.0
    );
    assert_eq!(mac_inset_left(13.0, 20.0, 14.0), 80.0);
    assert_eq!(mac_inset_left(12.5, 20.0, 14.0), 79.0);
  }

  #[test]
  fn windows_inset_right_is_three_buttons() {
    assert_eq!(WINDOWS_INSET_RIGHT, 138.0);
  }
}
