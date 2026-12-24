// OWNER: scaffold, then orchestrator (frames-and-signals lane: frame policy).
//
// The main window. It is built hidden, gets its integrated title bar
// (window_chrome: frame style decided before the first frame is on screen)
// and is shown at once, with a dark background (Tauri has no ready-to-show
// event and a hidden WebView2 may not paint). It starts on the built-in
// "Starting…" page and is pointed at http://localhost:<port>/ once the web
// server answers (see web_server.rs).
//
// Navigation policy (same on every platform):
// - Only a top-level navigation of the main window is checked. It may go to
//   the app origin or the built-in pages; other http(s) and mailto links open
//   in the system browser and the window stays where it is.
// - Sub-frame (iframe) navigations are left to the page: the website's CSP
//   `frame-src` decides what may be embedded. WebView2's NavigationStarting
//   only fires for the main frame, so on Windows the guard never sees frames.
//   WKWebView asks its navigation delegate about every frame, and wry passes
//   only the URL on, so on macOS a frame-aware delegate (`frames_macos`) sits
//   in front of wry's and answers sub-frame navigations itself.
//   WebKitGTK (Linux) asks about every frame too and its navigation actions
//   do not say which frame navigates, so on Linux the guard lets frame
//   content through (`linux_frame_passthrough`) and checks the top-level
//   document when its response arrives, where WebKitGTK does say whether it
//   is the main frame's (`frames_linux`).
// - New windows are denied: `window.open`/target=_blank to the app origin
//   loads in the main window, http(s)/mailto open in the system browser.
//
// The bridge belongs to the main window's top-level document at the exact app
// origin only (docs/frames.md): the bridge script installs nothing in frames,
// and the `main-window` capability is added at runtime with the exact origin.

use std::sync::{LazyLock, Mutex};

use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, Runtime, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::bridge;
use crate::window_chrome;

mod downloads;
pub(crate) mod placement;
mod zoom;

pub const MAIN_LABEL: &str = "main";
pub const TITLE: &str = "6529 Desktop";
/// #131316, the website's dark background.
pub const BACKGROUND: tauri::window::Color = tauri::window::Color(0x13, 0x13, 0x16, 0xff);

/// The bridge capability. Kept outside `capabilities/` so it is never enabled
/// statically with a wildcard port; see [`bridge_capability`].
const MAIN_WINDOW_CAPABILITY: &str = include_str!("../capabilities-runtime/main-window.json");

/// The main window's current top-level URL, as its page-load callbacks report
/// it.
///
/// The host never asks the web view for its URL (`Webview::url()`): on macOS
/// wry 0.57 unwraps `WKWebView.URL`, which is briefly nil while a navigation
/// swaps web content processes, and one early run crashed there. The URL
/// that wry hands to the page-load callback is read inside WebKit's own
/// commit/finish callbacks, when it is set. Same-document navigations
/// (`history.pushState`) do not update it; the callers (bridge commands, the
/// error page) only need the origin.
#[derive(Default)]
pub struct TopUrl(Mutex<Option<Url>>);

impl TopUrl {
  /// A main-frame document started or finished loading at `url`.
  pub fn page_load(&self, url: &Url) {
    *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(url.clone());
  }

  pub fn get(&self) -> Option<Url> {
    self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
  }

  /// True when the current document is on the app origin.
  pub fn is_app(&self, port: u16) -> bool {
    self.get().is_some_and(|url| is_app_url(&url, port))
  }
}

/// The main window's current top-level URL (see [`TopUrl`]); `None` before
/// the first page load.
pub fn current_url<R: Runtime>(app: &AppHandle<R>) -> Option<Url> {
  app.try_state::<TopUrl>().and_then(|t| t.get())
}

/// True when the main window currently shows a document on the app origin.
pub fn main_window_at_app<R: Runtime>(app: &AppHandle<R>) -> bool {
  let port = crate::web_server::port(app);
  app.try_state::<TopUrl>().is_some_and(|t| t.is_app(port))
}

/// The web server's origin as the page sees it.
pub fn app_origin_url(port: u16) -> Url {
  Url::parse(&format!("http://localhost:{port}/")).expect("valid localhost url")
}

/// True for http://localhost:<port>/..., the only origin the bridge serves.
pub fn is_app_url(url: &Url, port: u16) -> bool {
  url.scheme() == "http" && url.host_str() == Some("localhost") && url.port() == Some(port)
}

/// True for the origin Tauri uses for this platform's built-in pages.
pub fn is_builtin_url(url: &Url) -> bool {
  static BASE: LazyLock<Url> = LazyLock::new(default_builtin_base);
  url.scheme() == BASE.scheme() && url.host_str() == BASE.host_str() && url.port() == BASE.port()
}

/// Links that leave the app and open in the system browser or mail client.
pub fn is_external_url(url: &Url) -> bool {
  matches!(url.scheme(), "http" | "https" | "mailto")
}

/// Linux only: what frames load (http(s), `data:`, `blob:`, `about:blank`,
/// `about:srcdoc`), which the navigation guard lets through because
/// WebKitGTK asks it about frames too and cannot say which frame navigates.
/// A top-level document among them is stopped at its response
/// ([`main_frame_response`]). `file:`, custom schemes and `javascript:` stay
/// blocked in every frame.
pub fn linux_frame_passthrough(url: &Url) -> bool {
  match url.scheme() {
    "http" | "https" | "data" | "blob" => true,
    "about" => matches!(url.path(), "blank" | "srcdoc"),
    _ => false,
  }
}

/// Set once the Linux response guard is connected (`frames_linux::install`).
/// Until then, and for good if connecting it fails, the navigation guard
/// refuses what it would let through for frames (http(s), `data:`, `blob:`,
/// `about:blank`/`srcdoc`), and opens none of it in the browser: embeds from
/// other sites do not load, and no other site can load in the main window
/// either (fails closed).
static LINUX_RESPONSE_GUARD: std::sync::atomic::AtomicBool =
  std::sync::atomic::AtomicBool::new(false);

/// Whether the Linux response guard is in place.
pub fn linux_response_guard_ready() -> bool {
  LINUX_RESPONSE_GUARD.load(std::sync::atomic::Ordering::SeqCst)
}

/// What the Linux response guard does with the main frame's document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainFrameResponse {
  /// The app origin, a built-in page, or `about:blank` (a web view's empty
  /// document; never refused, so start-up cannot hang on it): load it.
  Allow,
  /// Another http(s) site: open it in the system browser, keep the page.
  OpenExternal,
  /// Anything else (`data:`, `blob:`, ...): keep the page.
  Block,
}

/// The Linux response guard's decision for a main-frame document at `url`:
/// the navigation policy above, applied where WebKitGTK knows the frame.
pub fn main_frame_response(url: &Url, port: u16) -> MainFrameResponse {
  if is_app_url(url, port) || is_builtin_url(url) || url.as_str() == "about:blank" {
    MainFrameResponse::Allow
  } else if matches!(url.scheme(), "http" | "https") {
    MainFrameResponse::OpenExternal
  } else {
    MainFrameResponse::Block
  }
}

/// `scheme://host` only, for logs (no path, query or credentials).
fn log_origin(url: &Url) -> String {
  format!("{}://{}", url.scheme(), url.host_str().unwrap_or(""))
}

fn open_external(app: &AppHandle, url: &Url) {
  if cfg!(debug_assertions) {
    crate::web_server::log_host(
      app,
      &format!("opening in the system browser: {}", log_origin(url)),
    );
  }
  // Linux inside the AppImage: without the image's environment.
  if let Err(err) = crate::bridge::external::open_with_system(app, url.as_str()) {
    crate::web_server::log_host(app, &format!("could not open external link: {err}"));
  }
}

/// The opener plugin, used by the host only (`open_external`), without its
/// page script.
///
/// By default the plugin injects a click handler into every page that calls
/// `preventDefault()` on any click on an http(s)/mailto/tel link with
/// `target=_blank` (or with Ctrl/Shift held) and invokes
/// `plugin:opener|open_url` instead. The page is never granted opener
/// permissions (AGENTS.md), so that call is refused and the click did
/// nothing: neither external nor same-origin `target=_blank` links opened.
/// Without the script such clicks reach the web view's new-window request,
/// which `on_new_window` handles like `window.open`: the app origin loads in
/// the main window, other http(s)/mailto links open in the system browser.
pub fn opener_plugin<R: Runtime>() -> impl tauri::plugin::Plugin<R> {
  tauri_plugin_opener::Builder::new()
    .open_js_links_on_click(false)
    .build()
}

/// The `main-window` capability with `remote.urls` set to the exact app
/// origin, so frames from any other origin (another localhost port included)
/// fail Tauri's ACL check for every app and plugin command.
pub fn bridge_capability(port: u16) -> Result<String, String> {
  let mut cap: serde_json::Value =
    serde_json::from_str(MAIN_WINDOW_CAPABILITY).map_err(|e| format!("main-window.json: {e}"))?;
  let origin = format!("http://localhost:{port}");
  let remote = cap
    .get_mut("remote")
    .and_then(|r| r.as_object_mut())
    .ok_or("main-window.json: remote is missing")?;
  remote.insert("urls".into(), serde_json::json!([origin]));
  Ok(cap.to_string())
}

/// Set by the first finished load of an app page (start-up timing log).
static FIRST_APP_PAGE_LOADED: std::sync::atomic::AtomicBool =
  std::sync::atomic::AtomicBool::new(false);

/// The first window size: 1280 x 840, or less on a smaller screen (seen at
/// 1024 x 768 in the macOS rehearsal: centred, the window began off the
/// screen's left edge; 840 is also taller than a 1366 x 768 laptop's).
/// At most 95 % of the primary screen's work area, in logical points.
fn fitted_size(app: &AppHandle) -> (f64, f64) {
  fit_within(
    1280.0,
    840.0,
    app.primary_monitor().ok().flatten().map(|m| {
      let s = m.scale_factor().max(0.1);
      let a = m.work_area().size;
      (f64::from(a.width) / s, f64::from(a.height) / s)
    }),
  )
}

/// `want` shrunk to 95 % of `area` (logical), never below the window's
/// minimum size; unchanged without a screen.
fn fit_within(w: f64, h: f64, area: Option<(f64, f64)>) -> (f64, f64) {
  match area {
    Some((aw, ah)) if aw > 0.0 && ah > 0.0 => (
      w.min((aw * 0.95).floor()).max(640.0),
      h.min((ah * 0.95).floor()).max(480.0),
    ),
    _ => (w, h),
  }
}

/// Builds the main window. Call once, from setup.
pub fn build_main_window(
  app: &AppHandle,
  port: u16,
) -> Result<WebviewWindow, Box<dyn std::error::Error>> {
  app.add_capability(bridge_capability(port)?)?;
  app.add_capability(window_chrome::BUILTIN_PAGES_CAPABILITY)?;
  app.manage(TopUrl::default());

  let nav_app = app.clone();
  let new_window_app = app.clone();
  let (width, height) = fitted_size(app);
  let builder = WebviewWindowBuilder::new(app, MAIN_LABEL, WebviewUrl::App("index.html".into()))
    .title(TITLE)
    .inner_size(width, height)
    .min_inner_size(640.0, 480.0)
    .center()
    // Shown by window_chrome::install once the frame is final.
    .visible(false)
    .background_color(BACKGROUND)
    // Dark system frame parts (Windows border/shadow tint, macOS traffic
    // lights and menus); the page is dark.
    .theme(Some(tauri::Theme::Dark))
    // Drag and drop belongs to the page (files into the composer, in-page
    // drags). Tauri's handler would take every drag: on Windows wry turns
    // off WebView2's external drops for it, and on macOS it answers each
    // drag without passing it to WKWebView. Nothing uses its events. A file
    // dropped outside a drop zone makes the web view navigate to `file:`,
    // which `on_navigation` refuses.
    .disable_drag_drop_handler()
    // Main frame only (WKUserScript forMainFrameOnly). WebView2 injects it
    // into every frame regardless; the script itself returns in frames.
    // Replace the compile-time origin check with one that also verifies the
    // port, so a frame from a different localhost service does not see the
    // bridge JS objects (defense-in-depth; the Tauri ACL already blocks
    // commands from other origins).
    .initialization_script(&bridge::INIT_SCRIPT.replace(
      "window.location.hostname !== \"localhost\") return;",
      &format!("window.location.hostname !== \"localhost\" || window.location.port !== \"{port}\") return;"),
    ))
    // Top-level navigations only (see the module comment).
    .on_navigation(move |url| {
      if is_app_url(url, port) || is_builtin_url(url) {
        return true;
      }
      // Linux: this is asked for frames as well, with no way to tell them
      // apart; the top-level document is checked at its response instead.
      // Until that check is connected, refuse (never open each embed in the
      // browser).
      if cfg!(target_os = "linux") && linux_frame_passthrough(url) {
        return linux_response_guard_ready();
      }
      if is_external_url(url) {
        open_external(&nav_app, url);
      }
      false
    })
    .on_new_window(move |url, _features| {
      if cfg!(debug_assertions) {
        crate::web_server::log_host(
          &new_window_app,
          &format!("new window request: {}", log_origin(&url)),
        );
      }
      if is_app_url(&url, port) {
        if let Some(window) = crate::main_window(&new_window_app) {
          if cfg!(target_os = "linux") {
            // WebKitGTK asks inside its `create` signal: load the page once
            // the signal has returned (navigate() from another thread goes
            // through the event loop), not from inside it.
            std::thread::spawn(move || {
              let _ = window.navigate(url);
            });
          } else {
            let _ = window.navigate(url);
          }
        }
      } else if is_external_url(&url) {
        open_external(&new_window_app, &url);
      }
      NewWindowResponse::Deny
    })
    // Tracks the top-level URL instead of reading it back (see `TopUrl`).
    .on_page_load(move |window, payload| {
      use crate::bridge::updater::{page_signal, PageSignal};
      if payload.event() == tauri::webview::PageLoadEvent::Started {
        page_signal(window.app_handle(), PageSignal::Started);
      } else if is_app_url(payload.url(), port) {
        page_signal(window.app_handle(), PageSignal::Loaded);
      }
      if let Some(top) = window.try_state::<TopUrl>() {
        top.page_load(payload.url());
      }
      #[cfg(target_os = "linux")]
      if payload.event() == tauri::webview::PageLoadEvent::Finished && is_builtin_url(payload.url())
      {
        crate::web_server::startup_page_loaded(window.app_handle());
      }
      if payload.event() == tauri::webview::PageLoadEvent::Finished
        && is_app_url(payload.url(), port)
        && !FIRST_APP_PAGE_LOADED.swap(true, std::sync::atomic::Ordering::Relaxed)
      {
        crate::web_server::log_startup(window.app_handle(), "first app page loaded");
      }
      // Each document starts from the resting chrome state baked into its
      // initialization script; send it the live one.
      if payload.event() == tauri::webview::PageLoadEvent::Finished {
        window_chrome::on_page_loaded(&window);
      }
    });
  // The integrated title bar (docs/titlebar.md).
  let builder = window_chrome::configure(app, builder);
  // Page zoom (window/zoom.rs).
  let builder = zoom::configure(builder);
  // macOS downloads to the Downloads folder (window/downloads.rs).
  let builder = downloads::configure(app, port, builder);
  let window = with_webview2_env_args(builder).build()?;
  zoom::install(app, &window);
  // Last run's size and place, while the window is still hidden
  // (window/placement.rs).
  placement::install(app, &window);
  window_chrome::install(app, &window);
  #[cfg(target_os = "macos")]
  frames_macos::install(app, &window);
  #[cfg(target_os = "linux")]
  frames_linux::install(app, &window, port);
  #[cfg(windows)]
  close_forwarding::install(app, &window);
  page_selftest::spawn_if_requested(app.clone(), port);
  Ok(window)
}

/// wry's default WebView2 arguments (wry 0.57 `webview2/mod.rs`) plus autoplay.
#[cfg(windows)]
const WEBVIEW2_DEFAULT_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection    --autoplay-policy=no-user-gesture-required";

/// WebView2 ignores WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS once the host sets
/// its own arguments (wry always does), so append the variable here. This is
/// how dev and test tools get `--remote-debugging-port` (see docs/dev.md).
#[cfg(windows)]
fn with_webview2_env_args<'a>(
  builder: WebviewWindowBuilder<'a, tauri::Wry, AppHandle>,
) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
  match std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS") {
    Ok(extra) if !extra.trim().is_empty() => {
      builder.additional_browser_args(&format!("{WEBVIEW2_DEFAULT_ARGS} {}", extra.trim()))
    }
    _ => builder,
  }
}

#[cfg(not(windows))]
fn with_webview2_env_args<'a>(
  builder: WebviewWindowBuilder<'a, tauri::Wry, AppHandle>,
) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
  builder
}

/// Linux: stops a main-frame document that is not the app's at its response.
///
/// WebKitGTK raises `decide-policy` (navigation action) for sub-frame
/// navigations as well, wry 0.57 passes only the URL to `on_navigation`, and
/// WebKitGTK's navigation actions do not say which frame navigates. Its
/// response decisions do (`webkit_response_policy_decision_is_main_frame_main_resource`,
/// WebKitGTK 2.40). So on Linux the navigation guard lets frame content
/// through ([`linux_frame_passthrough`]), and this handler, connected after
/// wry's (which handles navigation actions only and leaves responses
/// alone), answers the main frame's document response: the app origin and
/// the built-in pages load; another http(s) site is ignored (the page stays)
/// and opened in the system browser; anything else is ignored. Sub-frame
/// responses are left to WebKit, so embeds load in place as on Windows and
/// macOS.
///
/// The request to an external site is made by the web view before its
/// response is refused (on Windows and macOS the guard refuses it before
/// the request); nothing from it is shown or kept. Downloads, which wry
/// cancels, are main-frame responses too and end up in the system browser.
#[cfg(target_os = "linux")]
mod frames_linux {
  use tauri::{AppHandle, Url, WebviewWindow};
  use webkit2gtk::glib::object::Cast;
  use webkit2gtk::{
    PolicyDecisionExt, PolicyDecisionType, ResponsePolicyDecision, ResponsePolicyDecisionExt,
    URIRequestExt, URIResponseExt, WebViewExt,
  };

  use super::{main_frame_response, open_external, MainFrameResponse};

  pub fn install(app: &AppHandle, window: &WebviewWindow, port: u16) {
    let log_app = app.clone();
    let app = app.clone();
    let result = window.with_webview(move |platform| {
      platform
        .inner()
        .connect_decide_policy(move |_webview, decision, kind| {
          if kind != PolicyDecisionType::Response {
            return false;
          }
          let Some(response) = decision.dynamic_cast_ref::<ResponsePolicyDecision>() else {
            return false;
          };
          if !response.is_main_frame_main_resource() {
            return false;
          }
          // The document's own address (after redirects), else the request's.
          let uri = response
            .response()
            .and_then(|r| r.uri())
            .or_else(|| response.request().and_then(|r| r.uri()));
          let Some(url) = uri.and_then(|u| Url::parse(u.as_str()).ok()) else {
            decision.ignore();
            return true;
          };
          match main_frame_response(&url, port) {
            MainFrameResponse::Allow => false,
            MainFrameResponse::OpenExternal => {
              decision.ignore();
              open_external(&app, &url);
              true
            }
            MainFrameResponse::Block => {
              decision.ignore();
              true
            }
          }
        });
      // Only now may the navigation guard let frame content through.
      super::LINUX_RESPONSE_GUARD.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    if let Err(err) = result {
      crate::web_server::log_host(
        &log_app,
        &format!(
          "frames: could not install the Linux response guard ({err}); embeds from other sites will not load"
        ),
      );
    }
  }
}

/// macOS: answers sub-frame navigations before wry's navigation delegate
/// sees them.
///
/// wry 0.57's `WKNavigationDelegate` passes only the URL to Tauri's
/// `on_navigation`, so it cannot tell an iframe from the main frame, and it
/// is asked about every frame. This proxy is installed as the web view's
/// navigation delegate in front of wry's:
/// - `webView:decidePolicyForNavigationAction:decisionHandler:` cancels a
///   `download` link that a frame other than the main frame started or
///   targets, allows any other navigation whose target frame exists and is
///   not the main frame, and passes everything else (main frame, and
///   new-window requests, whose target frame is nil) to wry.
/// - `webView:decidePolicyForNavigationResponse:decisionHandler:` cancels a
///   frame's response that WebKit cannot show (wry would make it a
///   download) and passes every other response to wry. So only the main
///   frame starts downloads (window/downloads.rs).
/// - Every other delegate method (page load events, downloads, process
///   termination) is forwarded to wry's delegate unchanged
///   (`respondsToSelector:` + `forwardingTargetForSelector:`).
/// - The `...preferences:decisionHandler:` variant is reported as not
///   implemented, so WebKit always uses the variant this proxy filters. If a
///   future wry implements only that variant, `install` sees that wry does not
///   answer the filtered selector and leaves wry's delegate alone (logged).
///
/// The navigation delegate property is weak; the proxy holds wry's delegate
/// strongly and is itself kept for the life of the process (one main window).
#[cfg(target_os = "macos")]
mod frames_macos {
  use block2::Block;
  use objc2::rc::Retained;
  use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
  use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
  use objc2_web_kit::{
    WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationResponse,
    WKNavigationResponsePolicy, WKWebView,
  };
  use tauri::{AppHandle, Url, WebviewWindow};

  pub struct Ivars {
    inner: Retained<ProtocolObject<dyn WKNavigationDelegate>>,
    on_sub_frame: Box<dyn Fn(String)>,
    /// A frame's download was cancelled (its address, or empty for a
    /// response).
    on_frame_download: Box<dyn Fn(String)>,
  }

  define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "Desktop6529FrameAwareNavigationDelegate"]
    #[ivars = Ivars]
    pub struct FrameAwareNavigationDelegate;

    impl FrameAwareNavigationDelegate {
      #[unsafe(method(respondsToSelector:))]
      fn responds_to_selector(&self, selector: Sel) -> bool {
        // (No early `return` here: define_class! converts the tail value.)
        let hidden =
          selector == sel!(webView:decidePolicyForNavigationAction:preferences:decisionHandler:);
        // SAFETY: NSObject's own respondsToSelector:.
        let own: bool = !hidden && unsafe { msg_send![super(self), respondsToSelector: selector] };
        own || (!hidden && self.ivars().inner.respondsToSelector(selector))
      }

      #[unsafe(method(forwardingTargetForSelector:))]
      fn forwarding_target_for_selector(&self, _selector: Sel) -> *mut AnyObject {
        // +0 return, as the selector's family requires; `inner` outlives us.
        Retained::as_ptr(&self.ivars().inner) as *mut AnyObject
      }
    }

    unsafe impl NSObjectProtocol for FrameAwareNavigationDelegate {}

    unsafe impl WKNavigationDelegate for FrameAwareNavigationDelegate {
      #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
      fn decide_policy_for_navigation_action(
        &self,
        webview: &WKWebView,
        action: &WKNavigationAction,
        handler: &Block<dyn Fn(WKNavigationActionPolicy)>,
      ) {
        if is_download(action) && !from_main_frame(action) {
          (self.ivars().on_frame_download)(action_url(action));
          handler.call((WKNavigationActionPolicy::Cancel,));
        } else if is_sub_frame(action) {
          (self.ivars().on_sub_frame)(action_url(action));
          handler.call((WKNavigationActionPolicy::Allow,));
        } else {
          // SAFETY: forwarding the exact arguments WebKit gave us to the
          // delegate WebKit would otherwise have called.
          unsafe {
            self
              .ivars()
              .inner
              .webView_decidePolicyForNavigationAction_decisionHandler(webview, action, handler)
          };
        }
      }

      #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
      fn decide_policy_for_navigation_response(
        &self,
        webview: &WKWebView,
        response: &WKNavigationResponse,
        handler: &Block<dyn Fn(WKNavigationResponsePolicy)>,
      ) {
        // A response WebKit cannot show becomes a download in wry; a frame
        // may not start one.
        // SAFETY: plain property reads on a live navigation response.
        let frame_download = unsafe { !response.isForMainFrame() && !response.canShowMIMEType() };
        let wry_answers = self
          .ivars()
          .inner
          .respondsToSelector(sel!(webView:decidePolicyForNavigationResponse:decisionHandler:));
        if frame_download {
          (self.ivars().on_frame_download)(String::new());
          handler.call((WKNavigationResponsePolicy::Cancel,));
        } else if wry_answers {
          // SAFETY: forwarding the exact arguments WebKit gave us to the
          // delegate WebKit would otherwise have called.
          unsafe {
            self
              .ivars()
              .inner
              .webView_decidePolicyForNavigationResponse_decisionHandler(webview, response, handler)
          };
        } else {
          // WebKit's own answer when no delegate decides.
          handler.call((WKNavigationResponsePolicy::Allow,));
        }
      }
    }
  );

  /// The action was started by the main frame and does not target another
  /// frame.
  fn from_main_frame(action: &WKNavigationAction) -> bool {
    // SAFETY: plain property reads on a live navigation action.
    let source_is_main =
      unsafe { action.sourceFrame() }.is_some_and(|frame| unsafe { frame.isMainFrame() });
    source_is_main && !is_sub_frame(action)
  }

  /// The navigation targets an existing frame that is not the main frame.
  /// New-window requests have no target frame and are not sub-frames.
  fn is_sub_frame(action: &WKNavigationAction) -> bool {
    // SAFETY: plain property reads on a live navigation action.
    unsafe { action.targetFrame() }.is_some_and(|frame| !unsafe { frame.isMainFrame() })
  }

  fn is_download(action: &WKNavigationAction) -> bool {
    // `shouldPerformDownload` exists from macOS 11.3.
    action.respondsToSelector(sel!(shouldPerformDownload))
      // SAFETY: checked that the selector exists.
      && unsafe { action.shouldPerformDownload() }
  }

  fn action_url(action: &WKNavigationAction) -> String {
    // SAFETY: plain property reads on a live navigation action.
    unsafe { action.request().URL() }
      .and_then(|url| url.absoluteString())
      .map(|s| s.to_string())
      .unwrap_or_default()
  }

  /// Puts the proxy in front of wry's navigation delegate. Runs on the main
  /// thread (via `with_webview`); logs and changes nothing if it cannot.
  pub fn install(app: &AppHandle, window: &WebviewWindow) {
    let log_app = app.clone();
    let result = window.with_webview(move |platform| {
      let log = |line: &str| crate::web_server::log_host(&log_app, line);
      let Some(mtm) = MainThreadMarker::new() else {
        return log("frame policy: not on the main thread; sub-frames stay with wry");
      };
      // SAFETY: on macOS `inner()` is the live WKWebView (a wry subclass).
      let webview: &WKWebView = unsafe { &*platform.inner().cast::<WKWebView>() };
      // SAFETY: plain property read on the main thread.
      let Some(inner) = (unsafe { webview.navigationDelegate() }) else {
        return log("frame policy: no navigation delegate to wrap");
      };
      let filtered = sel!(webView:decidePolicyForNavigationAction:decisionHandler:);
      if !inner.respondsToSelector(filtered) {
        return log("frame policy: wry's delegate changed shape; sub-frames stay with wry");
      }
      let sub_frame_app = log_app.clone();
      let on_sub_frame: Box<dyn Fn(String)> = Box::new(move |url: String| {
        if cfg!(debug_assertions) {
          let origin = Url::parse(&url)
            .map(|u| super::log_origin(&u))
            .unwrap_or_else(|_| "?".into());
          crate::web_server::log_host(
            &sub_frame_app,
            &format!("sub-frame navigation left to the page: {origin}"),
          );
        }
      });
      let download_app = log_app.clone();
      let on_frame_download: Box<dyn Fn(String)> = Box::new(move |url: String| {
        let origin = Url::parse(&url)
          .map(|u| super::log_origin(&u))
          .unwrap_or_else(|_| "a response".into());
        // At most a few lines per run: a frame can repeat this without end.
        super::downloads::log_frame_download(&download_app, &origin);
      });
      let proxy = mtm
        .alloc::<FrameAwareNavigationDelegate>()
        .set_ivars(Ivars {
          inner,
          on_sub_frame,
          on_frame_download,
        });
      // SAFETY: NSObject's designated initializer.
      let proxy: Retained<FrameAwareNavigationDelegate> = unsafe { msg_send![super(proxy), init] };
      // SAFETY: main thread; the proxy is kept alive below.
      unsafe { webview.setNavigationDelegate(Some(ProtocolObject::from_ref(&*proxy))) };
      // The property is weak: keep the proxy for the life of the process.
      std::mem::forget(proxy);
      // Frames can no longer start downloads: the download handler may
      // accept the main frame's.
      super::downloads::frame_filter_installed();
      log("frame policy: sub-frame navigations are left to the page; frames cannot download");
    });
    if let Err(err) = result {
      crate::web_server::log_host(app, &format!("frame policy: {err}"));
    }
  }
}

/// Windows: a WM_CLOSE sent to one of the app's hidden top-level windows
/// closes the app instead of silently destroying that window.
///
/// Two hidden helper windows are top-level, unowned and have `WS_VISIBLE`
/// (layered, so nothing is drawn): tao's "Tao Thread Event Target" (the event
/// loop's cross-thread wake-up target) and the single-instance plugin's
/// `<identifier>-sic` window (receives the second instance's command line).
/// Tools that pick "the main window" heuristically, such as .NET's
/// `Process.MainWindowHandle` / `CloseMainWindow()` (PowerShell), choose the
/// first visible unowned window in z-order, which is one of these as soon as
/// the real window is behind another one (for example after a link opened the
/// browser). `taskkill` without `/F` and installers send WM_CLOSE to every
/// top-level window. The default window procedure destroys the helper: the
/// app stays open, and losing the event target or the single-instance window
/// breaks it quietly. Measured: the first two CloseMainWindow() calls
/// destroyed the `-sic` and the tao window, the third closed the app.
///
/// Each helper is subclassed so that WM_CLOSE is forwarded to the main window
/// (the normal close path: CloseRequested, then RunEvent::Exit) and swallowed.
#[cfg(windows)]
pub mod close_forwarding {
  use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
  use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
  use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
  use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GetClassNameW, GetWindowThreadProcessId, IsWindow, PostMessageW, WM_CLOSE,
  };

  /// tao's hidden event-loop window.
  pub const TAO_EVENT_TARGET_CLASS: &str = "Tao Thread Event Target";
  const SUBCLASS_ID: usize = 0x6529_c105;

  /// The single-instance plugin's window class for an app identifier.
  pub fn single_instance_class(identifier: &str) -> String {
    format!("{identifier}-sic")
  }

  /// True for the hidden helper windows whose WM_CLOSE must close the app.
  pub fn forwards_close(class: &str, identifier: &str) -> bool {
    class == TAO_EVENT_TARGET_CLASS || class == single_instance_class(identifier)
  }

  /// Subclasses the hidden helpers on this thread (the main thread, which
  /// owns every app window). Logs how many it covered.
  pub fn install(app: &tauri::AppHandle, window: &tauri::WebviewWindow) {
    let main = match window.hwnd() {
      Ok(hwnd) => hwnd.0 as HWND,
      Err(err) => {
        return crate::web_server::log_host(
          app,
          &format!("close forwarding: no main window: {err}"),
        )
      }
    };
    let identifier = app.config().identifier.clone();
    let mut found = Vec::new();
    for_each_thread_window(|hwnd, class| {
      if hwnd != main && forwards_close(class, &identifier) {
        found.push((hwnd, class.to_owned()));
      }
    });
    let mut covered = Vec::new();
    for (hwnd, class) in found {
      // SAFETY: hwnd is a live window of this thread; main outlives it in
      // practice, and the subclass proc checks it before use.
      if unsafe { forward_close_to(hwnd, main) } {
        covered.push(class);
      }
    }
    crate::web_server::log_host(
      app,
      &format!("close forwarding: WM_CLOSE on {covered:?} closes the app"),
    );
  }

  /// Installs the forwarding subclass on `hwnd`. Must run on the thread that
  /// owns `hwnd`.
  ///
  /// # Safety
  /// `hwnd` must be a window created by the calling thread.
  pub unsafe fn forward_close_to(hwnd: HWND, main: HWND) -> bool {
    unsafe { SetWindowSubclass(hwnd, Some(forward_close), SUBCLASS_ID, main as usize) != 0 }
  }

  unsafe extern "system" fn forward_close(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    main: usize,
  ) -> LRESULT {
    if msg == WM_CLOSE {
      let main = main as HWND;
      // Only a live window of this process (handles can be reused after
      // the main window is gone).
      let mut pid = 0u32;
      // SAFETY: plain Win32 calls with a handle value; no memory is shared.
      unsafe {
        if IsWindow(main) != 0
          && GetWindowThreadProcessId(main, &mut pid) != 0
          && pid == GetCurrentProcessId()
        {
          PostMessageW(main, WM_CLOSE, 0, 0);
        }
      }
      return 0;
    }
    // SAFETY: the documented default for a subclass procedure.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
  }

  fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: buf is valid for its length.
    let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
  }

  /// Calls `f(hwnd, class)` for every top-level window of the current thread.
  pub fn for_each_thread_window(mut f: impl FnMut(HWND, &str)) {
    unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> windows_sys::core::BOOL {
      // SAFETY: `data` is the `&mut dyn FnMut` passed below, alive for the call.
      let f = unsafe { &mut *(data as *mut &mut dyn FnMut(HWND, &str)) };
      f(hwnd, &class_name(hwnd));
      1
    }
    let mut dyn_f: &mut dyn FnMut(HWND, &str) = &mut f;
    // SAFETY: the callback only runs during this call.
    unsafe {
      EnumThreadWindows(
        GetCurrentThreadId(),
        Some(each),
        &mut dyn_f as *mut &mut dyn FnMut(HWND, &str) as LPARAM,
      )
    };
  }

  #[cfg(test)]
  mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
      CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, SendMessageW, MSG, PM_REMOVE,
    };

    #[test]
    fn helper_classes() {
      let id = "io.6529.desktop.dev.fixes";
      assert!(forwards_close("Tao Thread Event Target", id));
      assert!(forwards_close("io.6529.desktop.dev.fixes-sic", id));
      assert!(!forwards_close("io.6529.desktop.dev-sic", id));
      assert!(!forwards_close("Tauri Window", id));
      assert!(!forwards_close("IME", id));
    }

    static CLOSES_AT_MAIN: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn record_close(
      hwnd: HWND,
      msg: u32,
      wparam: WPARAM,
      lparam: LPARAM,
      _id: usize,
      _data: usize,
    ) -> LRESULT {
      if msg == WM_CLOSE {
        CLOSES_AT_MAIN.fetch_add(1, Ordering::SeqCst);
        return 0;
      }
      unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    fn wide(s: &str) -> Vec<u16> {
      s.encode_utf16().chain(Some(0)).collect()
    }

    /// WM_CLOSE on a helper reaches the main window once and the helper
    /// survives; without the subclass DefWindowProc destroys it.
    #[test]
    fn wm_close_on_a_helper_goes_to_the_main_window() {
      let class = wide("STATIC");
      let create = || unsafe {
        CreateWindowExW(
          0,
          class.as_ptr(),
          std::ptr::null(),
          0,
          0,
          0,
          0,
          0,
          std::ptr::null_mut(),
          std::ptr::null_mut(),
          std::ptr::null_mut(),
          std::ptr::null(),
        )
      };
      let (main, helper, plain) = (create(), create(), create());
      assert!(!main.is_null() && !helper.is_null() && !plain.is_null());
      unsafe {
        assert!(SetWindowSubclass(main, Some(record_close), 1, 0) != 0);
        assert!(forward_close_to(helper, main));
        SendMessageW(helper, WM_CLOSE, 0, 0);
        SendMessageW(plain, WM_CLOSE, 0, 0);
        let mut msg: MSG = std::mem::zeroed();
        for _ in 0..100 {
          while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            DispatchMessageW(&msg);
          }
          if CLOSES_AT_MAIN.load(Ordering::SeqCst) > 0 {
            break;
          }
          std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(CLOSES_AT_MAIN.load(Ordering::SeqCst), 1);
        assert!(IsWindow(helper) != 0, "the helper must survive WM_CLOSE");
        assert!(
          IsWindow(plain) == 0,
          "control: DefWindowProc destroys on WM_CLOSE"
        );
        let mut seen = 0;
        for_each_thread_window(|hwnd, _| seen += usize::from(hwnd == main || hwnd == helper));
        assert_eq!(seen, 2);
        DestroyWindow(helper);
        DestroyWindow(main);
      }
    }
  }
}

/// Debug builds only: `DESKTOP_SELFTEST_PAGE=/frames.html` (a path on the app
/// origin) makes the host open that page once the app origin has loaded,
/// then copy the page's `#selftest-result` text into the host log
/// (`page selftest: ...`). For WebViews without a DevTools port (WKWebView).
mod page_selftest {
  use std::sync::atomic::{AtomicBool, Ordering};
  use std::sync::Arc;
  use std::time::Duration;

  use tauri::{AppHandle, Url};

  use crate::web_server::log_host;

  pub const ENV_PAGE: &str = "DESKTOP_SELFTEST_PAGE";

  const ORIGIN_JS: &str = "location.origin";

  const READ_JS: &str = r#"(function () {
  var el = document.getElementById("selftest-result");
  return el && el.textContent ? el.textContent : null;
})()"#;

  pub fn spawn_if_requested(app: AppHandle, port: u16) {
    if !cfg!(debug_assertions) {
      return;
    }
    let Some(path) = std::env::var(ENV_PAGE).ok().filter(|p| p.starts_with('/')) else {
      return;
    };
    let Ok(target) = super::app_origin_url(port).join(&path) else {
      return;
    };
    let _ = std::thread::Builder::new()
      .name("page-selftest".into())
      .spawn(move || {
        // Wait for the app origin (the host navigates there once the web
        // server answers), then open the test page. The page is asked for
        // its own location: `window.url()` can panic inside wry on macOS
        // while a navigation swaps web content processes (WKWebView.URL is
        // briefly nil and wry 0.57 unwraps it).
        let at_origin = Arc::new(AtomicBool::new(false));
        let mut opened = false;
        for _ in 0..240 {
          std::thread::sleep(Duration::from_millis(250));
          let Some(window) = crate::main_window(&app) else {
            continue;
          };
          if at_origin.load(Ordering::SeqCst) {
            opened = window.navigate(target.clone()).is_ok();
            break;
          }
          let flag = at_origin.clone();
          let _ = window.eval_with_callback(ORIGIN_JS, move |text| {
            let origin = serde_json::from_str::<Option<String>>(&text).ok().flatten();
            let ok = origin
              .and_then(|o| Url::parse(&o).ok())
              .is_some_and(|u| super::is_app_url(&u, port));
            if ok {
              flag.store(true, Ordering::SeqCst);
            }
          });
        }
        if !opened {
          return log_host(&app, "page selftest: the app origin never loaded");
        }
        let done = Arc::new(AtomicBool::new(false));
        for _ in 0..60 {
          std::thread::sleep(Duration::from_secs(1));
          if done.load(Ordering::SeqCst) {
            return;
          }
          let Some(window) = crate::main_window(&app) else {
            continue;
          };
          let (app, done) = (app.clone(), done.clone());
          let _ = window.eval_with_callback(READ_JS, move |text| {
            if let Ok(Some(line)) = serde_json::from_str::<Option<String>>(&text) {
              if !done.swap(true, Ordering::SeqCst) {
                log_host(&app, &format!("page selftest: {line}"));
              }
            }
          });
        }
        log_host(&app, "page selftest: no answer from the page");
      });
  }
}

/// Where Tauri serves the built-in pages by default.
fn default_builtin_base() -> Url {
  if cfg!(windows) {
    Url::parse("http://tauri.localhost/").expect("valid url")
  } else {
    Url::parse("tauri://localhost/").expect("valid url")
  }
}

/// The port is unavailable. Use a separate built-in page with a native
/// frame, no app bridge, and no navigation to any local server.
pub fn show_startup_error(app: &AppHandle, reason: &str) -> Result<(), Box<dyn std::error::Error>> {
  let page = crate::web_server::error_page(None, reason);
  let window = WebviewWindowBuilder::new(app, "startup-error", WebviewUrl::App(page.into()))
    .title(TITLE)
    .inner_size(720.0, 480.0)
    .center()
    .background_color(BACKGROUND)
    .theme(Some(tauri::Theme::Dark))
    .incognito(true)
    .on_navigation(is_builtin_url)
    .on_new_window(|_, _| NewWindowResponse::Deny);
  // The directory lookup can itself be the reason for this error.
  // Keep the InPrivate window even if Tauri must pick its default.
  let window = match app
    .path()
    .app_local_data_dir()
    .or_else(|_| app.path().app_data_dir())
  {
    Ok(dir) => window.data_directory(dir.join(crate::web_server::ERROR_DATA_DIR)),
    Err(_) => window,
  };
  window.build()?;
  Ok(())
}

/// Shows the built-in error page in the main window.
pub fn show_error(app: &AppHandle, reason: &str) {
  let Some(window) = crate::main_window(app) else {
    return;
  };
  // The built-in pages share one base; reuse it so this works on every OS.
  // The current URL comes from the page-load callbacks, never from the web
  // view (see `TopUrl`).
  let base = match current_url(app) {
    Some(current) if is_builtin_url(&current) => current,
    _ => default_builtin_base(),
  };
  let page = crate::web_server::error_page(Some(crate::web_server::port(app)), reason);
  if let Ok(url) = base.join(page) {
    let _ = window.navigate(url);
  }
}

#[cfg(test)]
mod tests {
  #[test]
  fn startup_error_stays_on_the_builtin_page() {
    let page = crate::web_server::error_page(None, "Server failed.\nLocal diagnostic.\n100%");
    let url = default_builtin_base().join(page).unwrap();
    assert!(is_builtin_url(&url));
    assert_eq!(url.path(), "/error.html");
    assert_eq!(url.query(), None);
    assert_eq!(url.fragment(), None);
    assert!(!is_builtin_url(&app_origin_url(4321)));
  }

  #[test]
  fn the_first_window_fits_small_screens() {
    assert_eq!(super::fit_within(1280.0, 840.0, None), (1280.0, 840.0));
    assert_eq!(
      super::fit_within(1280.0, 840.0, Some((2560.0, 1415.0))),
      (1280.0, 840.0)
    );
    assert_eq!(
      super::fit_within(1280.0, 840.0, Some((1024.0, 743.0))),
      (972.0, 705.0)
    );
    assert_eq!(
      super::fit_within(1280.0, 840.0, Some((1366.0, 728.0))),
      (1280.0, 691.0)
    );
    assert_eq!(
      super::fit_within(1280.0, 840.0, Some((600.0, 400.0))),
      (640.0, 480.0)
    );
  }

  use super::*;

  fn u(s: &str) -> Url {
    Url::parse(s).unwrap()
  }

  #[test]
  fn app_origin_is_exact() {
    assert!(is_app_url(&u("http://localhost:6529/"), 6529));
    assert!(is_app_url(
      &u("http://localhost:6529/the-memes?x=1#y"),
      6529
    ));
    assert!(!is_app_url(&u("http://localhost:6530/"), 6529));
    assert!(!is_app_url(&u("https://localhost:6529/"), 6529));
    assert!(!is_app_url(&u("http://127.0.0.1:6529/"), 6529));
    assert!(!is_app_url(&u("http://localhost.evil.example:6529/"), 6529));
    assert!(!is_app_url(&u("http://localhost/"), 80));
  }

  #[test]
  fn builtin_origin_is_exact() {
    for page in [
      "http://tauri.localhost/index.html",
      "http://tauri.localhost:80/error.html?port#detail",
    ] {
      assert_eq!(is_builtin_url(&u(page)), cfg!(windows), "{page}");
    }
    assert_eq!(
      is_builtin_url(&u("tauri://localhost/error.html")),
      !cfg!(windows)
    );
    for other in [
      "http://tauri.localhost:4321/",
      "https://tauri.localhost/",
      "https://tauri.localhost:4321/",
      "tauri://localhost:4321/",
      "tauri://tauri.localhost/",
      "http://tauri.localhost.evil.example/",
    ] {
      assert!(!is_builtin_url(&u(other)), "{other}");
    }
  }

  #[test]
  fn external_urls() {
    assert!(is_external_url(&u("https://6529.io/")));
    assert!(is_external_url(&u("mailto:hi@example.com")));
    assert!(!is_external_url(&u("file:///C:/Windows/")));
    assert!(!is_external_url(&u("javascript:alert(1)")));
  }

  #[test]
  fn linux_frames_pass_through_and_top_level_is_checked_at_response() {
    for ok in [
      "https://www.youtube.com/embed/x",
      "http://example.com/",
      "data:text/html,hi",
      "blob:http://localhost:6529/0b5c",
      "about:blank",
      "about:srcdoc",
    ] {
      assert!(linux_frame_passthrough(&u(ok)), "{ok}");
    }
    for no in [
      "file:///etc/passwd",
      "javascript:alert(1)",
      "core6529://connector?x=1",
      "about:config",
      "mailto:hi@example.com",
    ] {
      assert!(!linux_frame_passthrough(&u(no)), "{no}");
    }
    use MainFrameResponse::*;
    let r = |s: &str| main_frame_response(&u(s), 6529);
    assert_eq!(r("http://localhost:6529/waves"), Allow);
    assert_eq!(main_frame_response(&default_builtin_base(), 6529), Allow);
    assert_eq!(r("http://tauri.localhost:4321/index.html"), OpenExternal);
    assert_eq!(r("tauri://localhost:4321/error.html"), Block);
    assert_eq!(r("http://localhost:6530/"), OpenExternal);
    assert_eq!(r("https://6529.io/"), OpenExternal);
    assert_eq!(r("data:text/html,hi"), Block);
    assert_eq!(r("blob:http://localhost:6529/0b5c"), Block);
    assert_eq!(r("about:blank"), Allow);
    assert_eq!(r("about:srcdoc"), Block);
  }

  /// The Linux guard is wired: the navigation closure lets frames through
  /// only on Linux, and the response handler is installed on Linux.
  #[test]
  fn linux_frame_guard_is_wired() {
    let me = include_str!("window.rs");
    // Split literals so this test's own text never matches.
    // Compared without whitespace, so formatting does not matter.
    let flat: String = me.chars().filter(|c| !c.is_whitespace()).collect();
    let closure = [
      "ifcfg!(target_os=\"linux\")&&linux_frame_passthrough(url){",
      "returnlinux_response_guard_ready();}",
    ]
    .concat();
    let install = ["frames_linux::", "install(app,&window,port);"].concat();
    let ready = ["super::LINUX_RESPONSE_GUARD", ".store(true,"].concat();
    assert_eq!(flat.matches(&closure).count(), 1);
    assert_eq!(flat.matches(&install).count(), 1);
    // The guard says it is ready only from inside the install closure.
    assert_eq!(flat.matches(&ready).count(), 1);
    assert!(!linux_response_guard_ready());
  }

  #[test]
  fn top_url_tracks_page_loads() {
    let top = TopUrl::default();
    assert_eq!(top.get(), None);
    assert!(!top.is_app(5963));
    top.page_load(&default_builtin_base().join("index.html").unwrap());
    assert!(!top.is_app(5963));
    top.page_load(&u("http://localhost:5963/"));
    assert!(top.is_app(5963));
    assert!(!top.is_app(5964));
    top.page_load(&u("http://localhost:5963/waves?x=1"));
    assert_eq!(top.get().unwrap().path(), "/waves");
    top.page_load(&default_builtin_base().join("error.html#boom").unwrap());
    assert!(!top.is_app(5963));
    assert!(is_builtin_url(&top.get().unwrap()));
    assert!(is_builtin_url(&default_builtin_base()));
  }

  /// The opener plugin is registered through `opener_plugin` (no page
  /// click script; see there), never with its defaults.
  #[test]
  fn opener_plugin_has_no_page_script() {
    let lib =
      std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"))
        .unwrap();
    assert!(lib.contains(".plugin(window::opener_plugin())"));
    let defaults = ["tauri_plugin_opener::", "init()"].concat();
    assert!(
      !lib.contains(&defaults),
      "opener registered with its page script"
    );
    let me = include_str!("window.rs");
    assert!(me.contains(".open_js_links_on_click(false)"));
  }

  /// Nothing in the host reads the web view's URL back (`webview.url()`,
  /// `window.url()`): wry 0.57 can panic there on macOS mid-navigation. Use
  /// `current_url` / `main_window_at_app`. `payload.url()` (the page-load
  /// payload) is a plain field read and allowed.
  #[test]
  fn host_never_reads_the_webview_url() {
    fn scan(dir: &std::path::Path, hits: &mut Vec<String>) {
      for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
          scan(&path, hits);
        } else if path.extension().is_some_and(|e| e == "rs") {
          let text = std::fs::read_to_string(&path).unwrap();
          for (n, line) in text.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
              continue;
            }
            let needle = [".url", "()"].concat();
            if code.replace("payload.url()", "").contains(&needle) {
              hits.push(format!("{}:{}: {}", path.display(), n + 1, code));
            }
          }
        }
      }
    }
    let mut hits = Vec::new();
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    scan(&src, &mut hits);
    assert!(hits.is_empty(), "web view URL read back: {hits:#?}");
  }

  #[test]
  fn origin_url() {
    assert_eq!(app_origin_url(6529).as_str(), "http://localhost:6529/");
  }

  #[test]
  fn log_origin_drops_path_query_and_credentials() {
    assert_eq!(
      log_origin(&u("https://user:pw@example.com/a?token=x#y")),
      "https://example.com"
    );
  }

  #[test]
  fn capability_is_pinned_to_the_exact_origin() {
    use std::str::FromStr;
    use tauri::utils::acl::capability::CapabilityFile;

    let json = bridge_capability(5963).unwrap();
    let CapabilityFile::Capability(cap) = CapabilityFile::from_str(&json).unwrap() else {
      panic!("one capability expected");
    };
    assert_eq!(cap.identifier, "main-window");
    assert_eq!(cap.windows, [MAIN_LABEL]);
    assert!(!cap.local);
    let remote = cap.remote.expect("remote urls");
    assert_eq!(remote.urls, ["http://localhost:5963"]);

    // The pattern Tauri builds from it accepts the app origin (any path) and
    // nothing else, another localhost port included.
    let pattern = tauri::utils::acl::RemoteUrlPattern::from_str(&remote.urls[0]).unwrap();
    assert!(pattern.test(&u("http://localhost:5963")));
    assert!(pattern.test(&u("http://localhost:5963/bridge-selftest.html?x=1#y")));
    assert!(!pattern.test(&u("http://localhost:5964/")));
    assert!(!pattern.test(&u("http://127.0.0.1:5963/")));
    assert!(!pattern.test(&u("https://localhost:5963/")));
    assert!(!pattern.test(&u("https://example.com/")));

    // Every permission is a core permission or a set in permissions/*.toml.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("permissions");
    let sets: String = std::fs::read_dir(dir)
      .unwrap()
      .filter_map(|e| std::fs::read_to_string(e.unwrap().path()).ok())
      .collect();
    for entry in &cap.permissions {
      let id = entry.identifier().get();
      assert!(
        id.starts_with("core:") || sets.contains(&format!("identifier = \"{id}\"")),
        "unknown permission {id}"
      );
    }
  }

  /// HTML5 drag and drop reaches the page: Tauri's drag-drop handler is off
  /// on the main window, and nothing in the host or the bridge script relies
  /// on its events (the drag-drop event type, the `tauri://` drag events).
  #[test]
  fn drag_and_drop_is_left_to_the_page() {
    let me = include_str!("window.rs");
    let call = [".disable_drag_drop_", "handler()"].concat();
    assert_eq!(me.matches(&call).count(), 1);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let needles = [
      ["DragDrop", "Event"].concat(),
      ["tauri://", "drag"].concat(),
    ];
    let mut hits = Vec::new();
    for dir in ["src", "bridge-js", "frontend"] {
      let mut stack = vec![root.join(dir)];
      while let Some(path) = stack.pop() {
        if path.is_dir() {
          stack.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
        } else if path
          .extension()
          .is_some_and(|e| e == "rs" || e == "js" || e == "html")
        {
          let text = std::fs::read_to_string(&path).unwrap();
          if needles.iter().any(|n| text.contains(n.as_str())) {
            hits.push(path.display().to_string());
          }
        }
      }
    }
    assert!(hits.is_empty(), "Tauri drag-drop events used: {hits:?}");
  }
}
