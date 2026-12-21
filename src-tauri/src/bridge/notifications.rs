// OWNER: bridge-misc
//
// window.notifications (bridge-js/23-notifications.js): showNotification and
// setBadge, like Electron's `notifications:show` / `notifications:set-badge`.
//
// - Notifications are native: Windows toasts (WinRT, `windows` crate) and
//   macOS user notifications (Notification Center). Clicking one restores and
//   focuses the main window and emits `notification-navigate` with
//   `{ path, targetAddress, targetProfileId, targetProfileHandle }`, which the
//   page receives through `window.api.onNotificationNavigate`. Each
//   notification is shown once per (target address, id), as in Electron.
//   Linux: the desktop's org.freedesktop.Notifications service
//   over the session bus (module `linux`), clicks as on macOS. Other
//   platforms: not shown (logged).
// - Windows clicks use protocol activation: the toast's launch URL is
//   `<scheme>://notification?id=<n>`, `n` 128 random bits in lower-case hex,
//   new for every toast. Windows opens it for a click on the banner and on
//   the toast in Action Center; the second launch hands it to the running
//   instance (deeplink.rs), which looks up the click target kept here under
//   `n`. An in-process `Activated` handler alone is not enough: an unpackaged
//   app without a COM activator gets no event for a toast clicked in Action
//   Center, so those clicks did nothing. Action Center keeps toasts across
//   restarts, and other programs and web pages can open links: random ids
//   mean an old toast, a replayed or a guessed link matches nothing, and an
//   id this instance did not show opens `/notifications`.
// - Before each toast the app checks that its scheme still opens this
//   program (an older 6529 Core may have taken `core6529://` back since
//   start-up) and registers it again if not (deeplink::ensure_registered).
// - The picture (`pfp`) is a remote URL; native notifications need a local
//   file, so it is not shown (Electron could not show URLs either).
// - Badge: macOS dock badge (as Electron). Windows has no badge count
//   (Electron's setBadgeCount is a no-op there); a red taskbar overlay with
//   the count is shown instead. Linux: Unity launcher count where supported.
//
// Windows app identity: toasts need an AppUserModelID registered by a Start
// menu shortcut. Release builds use the bundle identifier (`io.6529.desktop`,
// which Tauri's installers set on their shortcut); debug builds borrow
// PowerShell's id so toasts appear without an installer.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

pub const NAVIGATE_EVENT: &str = "notification-navigate";
pub const DEFAULT_NOTIFICATION_PATH: &str = "/notifications";
const MAX_TITLE_CHARS: usize = 256;
const MAX_BODY_CHARS: usize = 1024;
const MAX_REMEMBERED: usize = 5000;

/// Optional context sent with a notification (Electron's
/// NotificationNavigationContext).
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavigationContext {
  #[serde(default)]
  pub target_address: Option<String>,
  #[serde(default)]
  pub target_profile_id: Option<String>,
  #[serde(default)]
  pub target_profile_handle: Option<String>,
}

/// The in-app path a click opens: a path on the app's own origin, else
/// `/notifications` (port of Electron's getNotificationRedirectPath).
pub fn redirect_path(raw: Option<&str>) -> String {
  let Some(path) = raw.map(str::trim) else {
    return DEFAULT_NOTIFICATION_PATH.into();
  };
  if !path.starts_with('/')
    || path.starts_with("//")
    || path.contains('\\')
    || path.chars().any(|c| (c as u32) < 32 || c as u32 == 127)
  {
    return DEFAULT_NOTIFICATION_PATH.into();
  }
  path.into()
}

/// What the page receives when a notification is clicked.
pub fn navigate_payload(redirect: Option<&str>, ctx: &NavigationContext) -> Value {
  json!({
    "path": redirect_path(redirect),
    "targetAddress": ctx.target_address,
    "targetProfileId": ctx.target_profile_id,
    "targetProfileHandle": ctx.target_profile_handle,
  })
}

/// Dedup key: `<lowercase target address>:<id>` or `<id>`.
pub fn notification_key(id: &Value, ctx: &NavigationContext) -> String {
  let id = match id {
    Value::String(s) => s.clone(),
    other => other.to_string(),
  };
  let address = ctx
    .target_address
    .as_deref()
    .map(|a| a.trim().to_lowercase())
    .unwrap_or_default();
  if address.is_empty() {
    id
  } else {
    format!("{address}:{id}")
  }
}

fn truncate(s: &str, max: usize) -> String {
  if s.chars().count() <= max {
    s.to_string()
  } else {
    let mut t: String = s.chars().take(max - 1).collect();
    t.push('…');
    t
  }
}

/// Remembers which notifications were shown (bounded).
#[derive(Default)]
pub struct Shown {
  order: VecDeque<String>,
  keys: HashSet<String>,
}

impl Shown {
  /// True the first time `key` is seen.
  pub fn first_time(&mut self, key: String) -> bool {
    if self.keys.contains(&key) {
      return false;
    }
    if self.order.len() >= MAX_REMEMBERED {
      if let Some(old) = self.order.pop_front() {
        self.keys.remove(&old);
      }
    }
    self.keys.insert(key.clone());
    self.order.push_back(key);
    true
  }
}

/// Click targets of shown notifications, by the id in their launch URL
/// (bounded; the oldest are forgotten first).
#[derive(Default)]
pub struct Clicks {
  order: VecDeque<String>,
  payloads: HashMap<String, Value>,
}

/// Length of a click id: 128 bits in lower-case hex.
pub const CLICK_ID_LEN: usize = 32;

/// A new click id: 16 bytes from the OS random source, lower-case hex.
pub fn random_click_id() -> String {
  use chacha20poly1305::aead::rand_core::RngCore;
  let mut bytes = [0u8; CLICK_ID_LEN / 2];
  chacha20poly1305::aead::OsRng.fill_bytes(&mut bytes);
  bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// True for the shape `random_click_id` makes.
pub fn is_click_id(id: &str) -> bool {
  id.len() == CLICK_ID_LEN && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Clicks {
  /// Keeps `payload` under a new random id and returns that id.
  pub fn remember(&mut self, payload: Value) -> String {
    self.remember_as(random_click_id(), payload)
  }

  /// Keeps `payload` under `id` (tests choose the id).
  fn remember_as(&mut self, id: String, payload: Value) -> String {
    if self.order.len() >= MAX_REMEMBERED {
      if let Some(old) = self.order.pop_front() {
        self.payloads.remove(&old);
      }
    }
    self.order.push_back(id.clone());
    self.payloads.insert(id.clone(), payload);
    id
  }

  /// The click target kept under `id`, if this instance showed it. A toast
  /// can be clicked more than once (banner, then Action Center), so it stays.
  pub fn get(&self, id: &str) -> Option<Value> {
    self.payloads.get(id).cloned()
  }

  /// What a click on `id` opens: its target, else the notifications page.
  pub fn resolve(&self, id: &str) -> Value {
    self
      .get(id)
      .unwrap_or_else(|| navigate_payload(None, &NavigationContext::default()))
  }
}

/// The launch URL of a toast whose click target is kept under `id`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn launch_url(scheme: &str, id: &str) -> String {
  format!("{scheme}://notification?id={id}")
}

/// What a notification click link opens: the target kept under `id`, else
/// (an id this instance never showed) the notifications page.
pub fn click_payload<R: tauri::Runtime>(app: &AppHandle<R>, id: &str) -> Value {
  match app.try_state::<NotificationState>() {
    Some(state) => state
      .clicks
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .resolve(id),
    None => Clicks::default().resolve(id),
  }
}

#[cfg_attr(not(any(windows, target_os = "linux", test)), allow(dead_code))]
fn xml_escape(s: &str) -> String {
  let mut out = String::with_capacity(s.len());
  for c in s.chars() {
    match c {
      '&' => out.push_str("&amp;"),
      '<' => out.push_str("&lt;"),
      '>' => out.push_str("&gt;"),
      '"' => out.push_str("&quot;"),
      '\'' => out.push_str("&apos;"),
      // Not allowed in XML 1.0: the toast would not load.
      c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
      c => out.push(c),
    }
  }
  out
}

/// A generic toast: title, body and a protocol launch URL.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn toast_xml(title: &str, body: &str, launch: &str) -> String {
  format!(
    "<toast launch=\"{}\" activationType=\"protocol\"><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
    xml_escape(launch),
    xml_escape(title),
    xml_escape(body)
  )
}

pub struct NotificationState {
  shown: Mutex<Shown>,
  pending: Mutex<HashSet<String>>,
  clicks: Mutex<Clicks>,
  badge: Mutex<u32>,
}

/// Start-up work for this module. Called once from `bridge::setup`.
pub fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  app.manage(NotificationState {
    shown: Mutex::new(Shown::default()),
    pending: Mutex::default(),
    clicks: Mutex::new(Clicks::default()),
    badge: Mutex::new(0),
  });
  #[cfg(target_os = "macos")]
  {
    // Fails harmlessly when the app is not bundled (dev runs).
    let _ = mac_notification_sys::set_application(&app.config().identifier);
    mac::install(app)?;
  }
  Ok(())
}

/// macOS and Linux: brings the main window forward and tells the page to open
/// `payload.path`. (Windows clicks arrive as links, through deeplink.rs.)
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn on_click(app: &AppHandle, payload: Value) {
  use tauri::Emitter;
  if let Some(window) = crate::main_window(app) {
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
  }
  let _ = app.emit(NAVIGATE_EVENT, payload);
}

/// `window.notifications.showNotification(id, pfp, title, body, redirectPath,
/// navigationContext)`.
#[tauri::command]
pub fn notifications_show(
  app: AppHandle,
  id: Value,
  title: Option<String>,
  body: Option<String>,
  redirect_path: Option<String>,
  navigation_context: Option<NavigationContext>,
) -> Result<(), String> {
  let ctx = navigation_context.unwrap_or_default();
  let key = notification_key(&id, &ctx);
  if key.len() > 512
    || redirect_path.as_ref().is_some_and(|p| p.len() > 4096)
    || [
      &ctx.target_address,
      &ctx.target_profile_handle,
      &ctx.target_profile_id,
    ]
    .iter()
    .any(|v| v.as_ref().is_some_and(|s| s.len() > 256))
  {
    return Err("Notification details are too long".into());
  }
  let Some(delivery) = Delivery::reserve(&app, key)? else {
    return Ok(());
  };
  let title = truncate(title.as_deref().unwrap_or(""), MAX_TITLE_CHARS);
  let body = truncate(body.as_deref().unwrap_or(""), MAX_BODY_CHARS);
  let payload = navigate_payload(redirect_path.as_deref(), &ctx);
  show_native(&app, &title, &body, payload, delivery)
}

// Each queued request owns a slot until delivery. Dropping a failed request
// releases its key, including when a notification worker exits.
struct Delivery {
  app: AppHandle,
  key: String,
}

impl Delivery {
  fn reserve(app: &AppHandle, key: String) -> Result<Option<Self>, String> {
    let state = app.state::<NotificationState>();
    let mut pending = state
      .pending
      .lock()
      .map_err(|_| "notifications unavailable")?;
    if pending.contains(&key)
      || state
        .shown
        .lock()
        .map_err(|_| "notifications unavailable")?
        .keys
        .contains(&key)
    {
      return Ok(None);
    }
    if pending.len() >= 32 {
      return Err("Too many pending notifications".into());
    }
    pending.insert(key.clone());
    Ok(Some(Self {
      app: app.clone(),
      key,
    }))
  }

  fn delivered(&self) {
    self
      .app
      .state::<NotificationState>()
      .shown
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .first_time(self.key.clone());
  }
}

impl Drop for Delivery {
  fn drop(&mut self) {
    self
      .app
      .state::<NotificationState>()
      .pending
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .remove(&self.key);
  }
}

/// PowerShell's AppUserModelID, for debug builds without an installer.
#[cfg(windows)]
const POWERSHELL_APP_ID: &str =
  "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe";

#[cfg(windows)]
fn show_native(
  app: &AppHandle,
  title: &str,
  body: &str,
  payload: Value,
  delivery: Delivery,
) -> Result<(), String> {
  use windows::core::HSTRING;
  use windows::Data::Xml::Dom::XmlDocument;
  use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};

  let app_id = if cfg!(debug_assertions) {
    POWERSHELL_APP_ID.to_string()
  } else {
    app.config().identifier.clone()
  };
  let id = app
    .state::<NotificationState>()
    .clicks
    .lock()
    .map_err(|_| "notifications unavailable")?
    .remember(payload);
  crate::deeplink::ensure_registered(app);
  let launch = launch_url(&crate::deeplink::scheme(app), &id);
  let fail = |e: windows::core::Error| format!("could not show notification: {e}");
  let doc = XmlDocument::new().map_err(fail)?;
  doc
    .LoadXml(&HSTRING::from(toast_xml(title, body, &launch)))
    .map_err(fail)?;
  let toast = ToastNotification::CreateToastNotification(&doc).map_err(fail)?;
  ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id))
    .and_then(|notifier| notifier.Show(&toast))
    .map_err(fail)?;
  delivery.delivered();
  Ok(())
}

#[cfg(target_os = "macos")]
fn show_native(
  app: &AppHandle,
  title: &str,
  body: &str,
  payload: Value,
  delivery: Delivery,
) -> Result<(), String> {
  let id = app
    .state::<NotificationState>()
    .clicks
    .lock()
    .map_err(|_| "notifications unavailable")?
    .remember(payload);
  let (title, body) = (title.to_string(), body.to_string());
  app
    .run_on_main_thread(move || {
      mac::show(&id, &title, &body);
      // Notification Center now owns the banner. An unanswered banner
      // consumes neither a delivery slot nor a waiting thread.
      delivery.delivered();
    })
    .map_err(|_| "Could not queue the notification".into())
}

// Keep the existing NSUserNotification API and app identity. A single
// delegate receives clicks for all banners through the bounded click map.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
mod mac {
  use objc2::rc::Retained;
  use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
  use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
  use objc2_foundation::{
    NSString, NSUserNotification, NSUserNotificationCenter, NSUserNotificationCenterDelegate,
  };
  use tauri::AppHandle;

  define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "Desktop6529NotificationDelegate"]
    #[ivars = AppHandle]
    struct NotificationDelegate;

    unsafe impl NSObjectProtocol for NotificationDelegate {}

    unsafe impl NSUserNotificationCenterDelegate for NotificationDelegate {
      #[unsafe(method(userNotificationCenter:shouldPresentNotification:))]
      fn should_present(
        &self,
        _center: &NSUserNotificationCenter,
        _note: &NSUserNotification,
      ) -> bool {
        true
      }

      #[unsafe(method(userNotificationCenter:didActivateNotification:))]
      fn activated(&self, center: &NSUserNotificationCenter, note: &NSUserNotification) {
        if let Some(id) = note.identifier() {
          let app = self.ivars();
          super::on_click(app, super::click_payload(app, &id.to_string()));
          center.removeDeliveredNotification(note);
        }
      }
    }
  );

  pub(super) fn install(app: &AppHandle) -> Result<(), &'static str> {
    let mtm = MainThreadMarker::new().ok_or("Notification setup requires the main thread")?;
    let delegate = mtm.alloc::<NotificationDelegate>().set_ivars(app.clone());
    // SAFETY: NSObject's designated initializer, on the main thread.
    let delegate: Retained<NotificationDelegate> = unsafe { msg_send![super(delegate), init] };
    let center = NSUserNotificationCenter::defaultUserNotificationCenter();
    // SAFETY: the property is unretained. Keep this one delegate alive
    // for the life of the process, as for the WebKit navigation delegate.
    unsafe { center.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
    std::mem::forget(delegate);
    Ok(())
  }

  pub(super) fn show(id: &str, title: &str, body: &str) {
    let note = NSUserNotification::new();
    note.setIdentifier(Some(&NSString::from_str(id)));
    note.setTitle(Some(&NSString::from_str(title)));
    note.setInformativeText(Some(&NSString::from_str(body)));
    NSUserNotificationCenter::defaultUserNotificationCenter().deliverNotification(&note);
  }
}

#[cfg(target_os = "linux")]
fn show_native(
  app: &AppHandle,
  title: &str,
  body: &str,
  payload: Value,
  delivery: Delivery,
) -> Result<(), String> {
  linux::show(
    app,
    linux::Request {
      delivery,
      title: title.to_string(),
      body: body.to_string(),
      payload,
    },
  )
}

/// Linux: the desktop's notification service,
/// `org.freedesktop.Notifications` on the session bus (GNOME Shell, KDE
/// Plasma, dunst, mako, ...), from one thread that owns the bus connection.
/// A click on the notification (its `default` action) runs the macOS click
/// handler: the window comes forward and the page gets `notification-navigate`.
/// The last [`linux::KEEP`] notifications answer clicks; a closed one is
/// forgotten. No notification service (a bare window manager): logged, as
/// before.
#[cfg(target_os = "linux")]
mod linux {
  use std::collections::VecDeque;
  use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
  use std::sync::{Arc, Mutex, OnceLock};
  use std::time::Duration;

  use dbus::arg::PropMap;
  use dbus::blocking::Connection;
  use dbus::message::MatchRule;
  use serde_json::Value;
  use tauri::AppHandle;

  use crate::web_server::log_host;

  const DEST: &str = "org.freedesktop.Notifications";
  const PATH: &str = "/org/freedesktop/Notifications";
  /// Notifications whose click is still answered (the oldest go first).
  pub const KEEP: usize = 200;

  pub struct Request {
    pub(super) delivery: super::Delivery,
    pub title: String,
    pub body: String,
    pub payload: Value,
  }

  type Shown = Arc<Mutex<VecDeque<(u32, Value)>>>;

  static SENDER: OnceLock<Mutex<Option<Sender<Request>>>> = OnceLock::new();

  /// Hands the notification to the notification thread (started on first use,
  /// and again if it ended).
  pub fn show(app: &AppHandle, request: Request) -> Result<(), String> {
    let slot = SENDER.get_or_init(|| Mutex::new(None));
    let mut sender = slot.lock().map_err(|_| "notifications unavailable")?;
    let request = match sender.as_ref() {
      Some(tx) => match tx.send(request) {
        Ok(()) => return Ok(()),
        // The thread ended (no session bus at the time, say): start it again.
        Err(mpsc::SendError(request)) => request,
      },
      None => request,
    };
    let tx = start(app)?;
    tx.send(request)
      .map_err(|_| "notifications: the notification thread ended".to_string())?;
    *sender = Some(tx);
    Ok(())
  }

  fn start(app: &AppHandle) -> Result<Sender<Request>, String> {
    let (tx, rx) = mpsc::channel();
    let thread_app = app.clone();
    std::thread::Builder::new()
      .name("notifications".into())
      .spawn(move || {
        if let Err(err) = run(&thread_app, rx) {
          log_host(&thread_app, &format!("notifications: {err}"));
        }
      })
      .map_err(|e| format!("notifications: {e}"))?;
    Ok(tx)
  }

  fn run(app: &AppHandle, rx: Receiver<Request>) -> Result<(), String> {
    let conn = Connection::new_session().map_err(|e| format!("no session bus: {e}"))?;
    let shown: Shown = Arc::default();
    let (clicks, click_app) = (shown.clone(), app.clone());
    conn
      .add_match(
        MatchRule::new_signal(DEST, "ActionInvoked"),
        move |(id, action): (u32, String), _: &Connection, _: &dbus::Message| {
          if action == "default" {
            if let Some(payload) = take(&clicks, id) {
              super::on_click(&click_app, payload);
            }
          }
          true
        },
      )
      .map_err(|e| format!("listening for clicks: {e}"))?;
    let closed = shown.clone();
    conn
      .add_match(
        MatchRule::new_signal(DEST, "NotificationClosed"),
        move |(id, _reason): (u32, u32), _: &Connection, _: &dbus::Message| {
          take(&closed, id);
          true
        },
      )
      .map_err(|e| format!("listening for closed notifications: {e}"))?;
    let app_name = app.package_info().name.clone();
    loop {
      loop {
        match rx.try_recv() {
          Ok(request) => match notify(&conn, &app_name, &request)
            .or_else(|_| notify(&conn, &app_name, &request))
          {
            Ok(id) => {
              request.delivery.delivered();
              remember(&shown, id, request.payload)
            }
            Err(err) => log_host(app, &format!("could not show notification: {err}")),
          },
          Err(TryRecvError::Empty) => break,
          Err(TryRecvError::Disconnected) => return Ok(()),
        }
      }
      conn
        .process(Duration::from_millis(250))
        .map_err(|e| format!("session bus: {e}"))?;
    }
  }

  fn notify(conn: &Connection, app_name: &str, request: &Request) -> Result<u32, dbus::Error> {
    let proxy = conn.with_proxy(DEST, PATH, Duration::from_secs(5));
    // The body may be read as markup (the server's `body-markup`): escape it.
    let body = super::xml_escape(&request.body);
    let (id,): (u32,) = proxy.method_call(
      DEST,
      "Notify",
      (
        app_name,
        0u32,
        "",
        request.title.as_str(),
        body.as_str(),
        vec!["default", "Open"],
        PropMap::new(),
        -1i32,
      ),
    )?;
    Ok(id)
  }

  pub(super) fn remember(shown: &Shown, id: u32, payload: Value) {
    if let Ok(mut list) = shown.lock() {
      list.retain(|(old, _)| *old != id);
      list.push_back((id, payload));
      while list.len() > KEEP {
        list.pop_front();
      }
    }
  }

  pub(super) fn take(shown: &Shown, id: u32) -> Option<Value> {
    let mut list = shown.lock().ok()?;
    let at = list.iter().position(|(old, _)| *old == id)?;
    list.remove(at).map(|(_, payload)| payload)
  }

  #[cfg(test)]
  mod tests {
    use super::*;

    #[test]
    fn clicks_answer_the_last_notifications_once() {
      let shown: Shown = Arc::default();
      for id in 1..=(KEEP as u32 + 5) {
        remember(&shown, id, Value::from(id));
      }
      // The oldest five are forgotten.
      assert_eq!(take(&shown, 3), None);
      assert_eq!(take(&shown, 6), Some(Value::from(6)));
      // Answered once.
      assert_eq!(take(&shown, 6), None);
      // A reused id replaces the old entry.
      remember(&shown, 7, Value::from("again"));
      assert_eq!(take(&shown, 7), Some(Value::from("again")));
      assert_eq!(take(&shown, 7), None);
    }
  }
}

#[cfg(all(not(windows), not(target_os = "macos"), not(target_os = "linux")))]
fn show_native(app: &AppHandle, _title: &str, _body: &str, _payload: Value) -> Result<(), String> {
  crate::web_server::log_host(
    app,
    "native notifications are not implemented on this platform",
  );
  Ok(())
}

/// `window.notifications.setBadge(count)`.
#[tauri::command]
pub fn notifications_set_badge(app: AppHandle, count: u32) -> Result<(), String> {
  let state = app.state::<NotificationState>();
  {
    let mut current = state.badge.lock().map_err(|_| "badge unavailable")?;
    if *current == count {
      return Ok(());
    }
    *current = count;
  }
  let Some(window) = crate::main_window(&app) else {
    return Ok(());
  };
  #[cfg(windows)]
  {
    let result = if count == 0 {
      window.set_overlay_icon(None)
    } else {
      let rgba = badge_rgba(count);
      window.set_overlay_icon(Some(tauri::image::Image::new_owned(
        rgba, BADGE_SIZE, BADGE_SIZE,
      )))
    };
    result.map_err(|e| e.to_string())
  }
  #[cfg(not(windows))]
  {
    window
      .set_badge_count(if count == 0 { None } else { Some(count as i64) })
      .map_err(|e| e.to_string())
  }
}

/// Side of the square overlay icon, in pixels.
pub const BADGE_SIZE: u32 = 32;

/// 3x5 bitmap digits; bit 2 is the left column.
const DIGITS: [[u8; 5]; 10] = [
  [0b111, 0b101, 0b101, 0b101, 0b111], // 0
  [0b010, 0b110, 0b010, 0b010, 0b111], // 1
  [0b111, 0b001, 0b111, 0b100, 0b111], // 2
  [0b111, 0b001, 0b111, 0b001, 0b111], // 3
  [0b101, 0b101, 0b111, 0b001, 0b001], // 4
  [0b111, 0b100, 0b111, 0b001, 0b111], // 5
  [0b111, 0b100, 0b111, 0b101, 0b111], // 6
  [0b111, 0b001, 0b010, 0b010, 0b010], // 7
  [0b111, 0b101, 0b111, 0b101, 0b111], // 8
  [0b111, 0b101, 0b111, 0b001, 0b111], // 9
];
const PLUS: [u8; 5] = [0b000, 0b010, 0b111, 0b010, 0b000];

/// The overlay: a red disc with the count in white ("9+" above nine).
/// RGBA, BADGE_SIZE x BADGE_SIZE.
pub fn badge_rgba(count: u32) -> Vec<u8> {
  let size = BADGE_SIZE as i32;
  let mut px = vec![0u8; (size * size * 4) as usize];
  let center = (size as f32 - 1.0) / 2.0;
  let radius = size as f32 / 2.0;
  for y in 0..size {
    for x in 0..size {
      let d = ((x as f32 - center).powi(2) + (y as f32 - center).powi(2)).sqrt();
      // One pixel of anti-aliasing at the edge.
      let alpha = (radius - d).clamp(0.0, 1.0);
      if alpha > 0.0 {
        let i = ((y * size + x) * 4) as usize;
        px[i..i + 4].copy_from_slice(&[0xe5, 0x24, 0x24, (alpha * 255.0) as u8]);
      }
    }
  }
  let glyphs: Vec<[u8; 5]> = if count > 9 {
    vec![DIGITS[9], PLUS]
  } else {
    vec![DIGITS[count as usize]]
  };
  let scale = if glyphs.len() == 1 { 4 } else { 3 };
  let gap = scale;
  let width = glyphs.len() as i32 * 3 * scale + (glyphs.len() as i32 - 1) * gap;
  let height = 5 * scale;
  let (ox, oy) = ((size - width) / 2, (size - height) / 2);
  for (g, glyph) in glyphs.iter().enumerate() {
    let gx = ox + g as i32 * (3 * scale + gap);
    for (row, bits) in glyph.iter().enumerate() {
      for col in 0..3 {
        if bits & (0b100 >> col) == 0 {
          continue;
        }
        for dy in 0..scale {
          for dx in 0..scale {
            let x = gx + col * scale + dx;
            let y = oy + row as i32 * scale + dy;
            let i = ((y * size + x) * 4) as usize;
            px[i..i + 4].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
          }
        }
      }
    }
  }
  px
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn redirect_paths() {
    assert_eq!(redirect_path(Some("/waves/abc?x=1")), "/waves/abc?x=1");
    assert_eq!(redirect_path(Some("  /my-stream  ")), "/my-stream");
    for bad in [
      "",
      "https://evil.example/",
      "//evil.example/x",
      "/a\\b",
      "/a\nb",
      "/a\u{7f}",
      "javascript:alert(1)",
    ] {
      assert_eq!(
        redirect_path(Some(bad)),
        DEFAULT_NOTIFICATION_PATH,
        "{bad:?}"
      );
    }
    assert_eq!(redirect_path(None), DEFAULT_NOTIFICATION_PATH);
  }

  #[test]
  fn payload_and_key() {
    let ctx = NavigationContext {
      target_address: Some(" 0xAbC ".into()),
      target_profile_id: Some("p1".into()),
      target_profile_handle: None,
    };
    let p = navigate_payload(Some("/x"), &ctx);
    assert_eq!(p["path"], "/x");
    assert_eq!(p["targetProfileId"], "p1");
    assert!(p["targetProfileHandle"].is_null());
    assert_eq!(notification_key(&json!(42), &ctx), "0xabc:42");
    assert_eq!(
      notification_key(&json!(42), &NavigationContext::default()),
      "42"
    );
    assert_eq!(
      notification_key(&json!("7"), &NavigationContext::default()),
      "7"
    );
  }

  #[test]
  fn dedup_is_bounded() {
    let mut s = Shown::default();
    assert!(s.first_time("a".into()));
    assert!(!s.first_time("a".into()));
    for i in 0..MAX_REMEMBERED {
      s.first_time(format!("k{i}"));
    }
    assert_eq!(s.order.len(), MAX_REMEMBERED);
    assert!(s.first_time("a".into()), "oldest key was forgotten");
  }

  #[test]
  fn clicks_are_kept_by_id_and_bounded() {
    let mut c = Clicks::default();
    let first = c.remember(json!({"path": "/waves/a"}));
    let second = c.remember(json!({"path": "/waves/b"}));
    assert_ne!(first, second);
    assert_eq!(c.get(&first).unwrap()["path"], "/waves/a");
    // Clicked twice (banner, then Action Center): still there.
    assert_eq!(c.get(&first).unwrap()["path"], "/waves/a");
    for i in 0..MAX_REMEMBERED {
      c.remember(json!({ "path": format!("/{i}") }));
    }
    assert!(c.get(&first).is_none(), "oldest forgotten");
    assert_eq!(c.payloads.len(), MAX_REMEMBERED);
    assert_eq!(c.order.len(), MAX_REMEMBERED);
  }

  #[test]
  fn click_ids_are_random_128_bit_hex() {
    let ids: HashSet<String> = (0..1000).map(|_| random_click_id()).collect();
    assert_eq!(ids.len(), 1000, "no repeats");
    for id in &ids {
      assert!(is_click_id(id), "{id}");
    }
    // Not counters: neither the first ids of a launch nor sequential.
    for guess in ["1", "2", "00000000000000000000000000000001"] {
      assert!(!ids.contains(guess));
    }
    assert!(!is_click_id("0123456789ABCDEF0123456789abcdef"));
    assert!(!is_click_id("0123456789abcdef0123456789abcde"));
    assert!(!is_click_id("0123456789abcdef0123456789abcdeg"));
  }

  // Review finding 1: after a restart, an old Action Center toast (or a
  // replayed / guessed link) must not open another post or profile.
  #[test]
  fn stale_replayed_or_guessed_ids_open_the_notifications_page() {
    let before_restart = {
      let mut c = Clicks::default();
      c.remember(json!({"path": "/waves/old", "targetAddress": "0xa"}))
    };
    let mut after_restart = Clicks::default();
    let fresh = after_restart.remember(json!({"path": "/waves/new", "targetAddress": "0xb"}));
    assert_ne!(fresh, before_restart);
    let fallback = after_restart.resolve(&before_restart);
    assert_eq!(fallback["path"], DEFAULT_NOTIFICATION_PATH);
    assert!(fallback["targetAddress"].is_null());
    assert!(fallback["targetProfileId"].is_null());
    // Review finding 2: predictable values match nothing.
    for guess in [
      "1",
      "17",
      &"0".repeat(CLICK_ID_LEN),
      &"f".repeat(CLICK_ID_LEN),
    ] {
      assert_eq!(
        after_restart.resolve(guess)["path"],
        DEFAULT_NOTIFICATION_PATH
      );
    }
    assert_eq!(after_restart.resolve(&fresh)["path"], "/waves/new");
    assert_eq!(after_restart.resolve(&fresh)["targetAddress"], "0xb");
  }

  #[test]
  fn remember_as_keeps_the_given_id() {
    let mut c = Clicks::default();
    let id = c.remember_as("a".repeat(CLICK_ID_LEN), json!({"path": "/x"}));
    assert_eq!(c.resolve(&id)["path"], "/x");
  }

  #[test]
  fn launch_url_is_a_notification_link() {
    let id = random_click_id();
    let url = launch_url("core6529", &id);
    assert_eq!(url, format!("core6529://notification?id={id}"));
    assert_eq!(
      crate::deeplink::parse(&url, "core6529"),
      Ok(crate::deeplink::DeepLink::NotificationClick(id))
    );
  }

  #[test]
  fn toast_xml_uses_protocol_activation_and_escapes() {
    let xml = toast_xml(
      "a <b> & \"c\"",
      "it's\u{1}\nok",
      "localcore6529://notification?id=3",
    );
    assert!(xml.starts_with(
      "<toast launch=\"localcore6529://notification?id=3\" activationType=\"protocol\">"
    ));
    assert!(xml.contains("<text>a &lt;b&gt; &amp; &quot;c&quot;</text>"));
    assert!(xml.contains("<text>it&apos;s\nok</text>"));
    assert!(!xml.contains('\u{1}'));
  }

  #[test]
  fn truncates_by_chars() {
    assert_eq!(truncate("abc", 5), "abc");
    assert_eq!(truncate("ééééé", 3), "éé…");
  }

  #[test]
  fn badge_pixels() {
    for count in [1, 7, 9, 10, 250] {
      let px = badge_rgba(count);
      assert_eq!(px.len(), (BADGE_SIZE * BADGE_SIZE * 4) as usize);
      let white = px
        .chunks(4)
        .filter(|p| p == &[0xff, 0xff, 0xff, 0xff])
        .count();
      assert!(white > 20, "{count}: digits drawn");
      // Corners are transparent, the center row is opaque.
      assert_eq!(px[3], 0);
      let mid = ((BADGE_SIZE / 2 * BADGE_SIZE + 1) * 4 + 3) as usize;
      assert!(px[mid] > 0);
    }
  }
}
