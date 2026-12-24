// OWNER: scaffold, then orchestrator.
//
// App setup: registers every module and builds the main window.
// Lanes add their commands to `generate_handler!` under their own comment and
// put their start-up code in their module's `setup` (already called below).

pub mod bridge;
pub mod deeplink;
pub mod engine;
pub mod signals;
pub mod updates;
pub mod web_server;
pub mod window;
pub mod window_chrome;

use tauri::{Manager, RunEvent};

/// Only the process that handed startup back to the restored release.
#[cfg(feature = "auto-install")]
struct Restored;

/// Development debug builds: `DESKTOP_INSTANCE=<name>` runs a private instance. The
/// name is appended to the bundle identifier, so the app data dir (store,
/// remembered port, profiles), the log dir, the WebView2 profile and the
/// single-instance lock are all separate from other dev instances. Test
/// tools (tests/parity) use it so several agents can run the app at once.
pub const ENV_INSTANCE: &str = "DESKTOP_INSTANCE";

/// `<identifier>.<name>` for a valid instance name (1-32 of `a-z`, `0-9`,
/// `-`), else `None`.
pub fn instance_identifier(identifier: &str, name: &str) -> Option<String> {
  let valid = !name.is_empty()
    && name.len() <= 32
    && name
      .bytes()
      .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
  valid.then(|| format!("{identifier}.{name}"))
}

/// The AppImage runtime takes six bytes of the filename for its FUSE
/// mount. It can split a Unicode character even when the name is valid.
/// Run before GTK and the deep-link plugin, which require UTF-8 arguments.
#[cfg(target_os = "linux")]
fn linux_prepare() -> Option<std::fs::File> {
  use std::{env, fs, os::unix::process::CommandExt, path::Path, process};

  if env::args_os().any(|arg| arg.to_str().is_none()) {
    let mut args = env::args_os();
    let name = args.next().filter(|a| a.to_str().is_some());
    // Only re-execute this process's binary. Never use APPIMAGE or argv[0]
    // to choose what runs. Ignore undecodable arguments without rewriting URLs.
    let error = process::Command::new("/proc/self/exe")
      .arg0(name.unwrap_or_else(|| "desktop-6529".into()))
      .args(args.filter(|a| a.to_str().is_some()))
      .exec();
    eprintln!("[desktop] could not restart with UTF-8 arguments: {error}");
    process::exit(1);
  }

  // Give GTK, GStreamer and our link handler a UTF-8 name for the same
  // mounted directory. Keep its descriptor open until Desktop exits.
  use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
  let raw = env::var_os("APPDIR").filter(|d| d.to_str().is_none())?;
  let dir = Path::new(&raw);
  if !dir.is_absolute()
    || dir
      .components()
      .any(|c| c == std::path::Component::ParentDir)
  {
    return None;
  }
  let mount = fs::OpenOptions::new()
    .read(true)
    .custom_flags(libc::O_DIRECTORY)
    .open(dir)
    .ok()?;
  let alias = format!("/proc/{}/fd/{}", process::id(), mount.as_raw_fd());
  let root = fs::canonicalize(&alias).ok()?;
  if root.parent().is_none() || env::current_exe().ok()? != root.join("usr/bin/desktop-6529") {
    return None;
  }
  env::set_var("APPDIR", &alias);
  // AppRun hooks set colon-separated paths. Keep the same prefix for
  // the environment cleanup when opening an external browser.
  for (key, value) in env::vars_os().filter(|(_, v)| v.to_str().is_none()) {
    let paths = env::split_paths(&value).map(|p| match p.strip_prefix(dir) {
      Ok(rest) => Path::new(&alias).join(rest),
      Err(_) => p,
    });
    if let Ok(clean) = env::join_paths(paths) {
      if clean != value {
        env::set_var(key, clean);
      }
    }
  }
  Some(mount)
}

/// Linux: WebKitGTK's DMABUF renderer shows a blank window with
/// NVIDIA's proprietary driver on many setups (a known WebKitGTK/Tauri
/// issue). With that driver loaded, turn the renderer off unless the person
/// already set `WEBKIT_DISABLE_DMABUF_RENDERER` either way. Runs first, while
/// the process has one thread.
///
/// Inside the AppImage it also points GStreamer at the bundled plugins and
/// the bundled plugin scanner (bridge::external::appimage_gstreamer_env), and
/// sets `APPDIR` when the image's folder was started directly (the AppImage
/// runtime sets it otherwise).
#[cfg(target_os = "linux")]
fn linux_webkit_env() {
  if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none()
    && std::path::Path::new("/proc/driver/nvidia/version").exists()
  {
    std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
  }
  // The image's root: APPDIR when this program lies under it (an APPDIR
  // inherited from another AppImage is not trusted), or <root> for
  // <root>/usr/bin/<program> beside <root>/AppRun (an extracted image
  // started directly).
  let appdir = bridge::external::this_appimage()
    .map(|(appdir, _)| appdir)
    .or_else(|| {
      let exe = std::env::current_exe().ok()?;
      let root = exe.parent()?.parent()?.parent()?;
      (exe.parent()?.ends_with("usr/bin") && root.join("AppRun").exists())
        .then(|| root.to_str().map(str::to_owned))
        .flatten()
    });
  let Some(appdir) = appdir else {
    return;
  };
  std::env::set_var("APPDIR", &appdir);
  let cache = std::env::var("XDG_CACHE_HOME")
    .ok()
    .filter(|c| !c.is_empty())
    .or_else(|| std::env::var("HOME").ok().map(|h| format!("{h}/.cache")))
    .unwrap_or_default();
  let has = |p: &str| std::path::Path::new(p).exists();
  for (key, value) in bridge::external::appimage_gstreamer_env(&appdir, &cache, has) {
    std::env::set_var(key, value);
  }
}

/// Starts 6529 Desktop. Blocks until the app exits.
pub fn run() {
  #[cfg(target_os = "linux")]
  let _mount = linux_prepare();
  #[cfg(target_os = "linux")]
  linux_webkit_env();
  web_server::mark_process_start();
  let mut context = tauri::generate_context!();
  // Decide from the original bundle identifier before adding an instance name.
  let launch = web_server::Launch::read(&context.config().identifier);
  if launch.development {
    if let Ok(name) = std::env::var(ENV_INSTANCE) {
      match instance_identifier(&context.config().identifier, &name) {
        Some(id) => context.config_mut().identifier = id,
        None => eprintln!("[desktop] ignoring invalid {ENV_INSTANCE} (use 1-32 of a-z, 0-9, -)"),
      }
    }
  }
  let builder = tauri::Builder::default()
    .manage(launch)
    // deeplinks: single instance must be the first plugin.
    .plugin(deeplink::single_instance_plugin(
      &context.config().identifier,
    ));
  // wallet-forwarding (review F6): on macOS the deep-link plugin re-emits
  // every opened URL as the app-wide event `deep-link://new-url`, which any
  // page listener receives (wallet return links included). There the host
  // takes `RunEvent::Opened` itself (below) and the plugin is not loaded;
  // the scheme is registered by the bundle's Info.plist. Windows keeps the
  // plugin for registration. Linux keeps it loaded but registers the scheme
  // with its own code (deeplink.rs `linux_handler`). It emits nothing on
  // either: the app reads the command line itself.
  #[cfg(not(any(target_os = "macos", target_os = "ios")))]
  let builder = builder.plugin(tauri_plugin_deep_link::init());
  let app = builder
    .plugin(deeplink::page_hooks_plugin())
    // wallet-forwarding: a new main-window document cancels a pending request.
    .plugin(bridge::wallet::page_hooks_plugin())
    .plugin(window::opener_plugin())
    .invoke_handler(tauri::generate_handler![
      // scaffold
      bridge::desktop_ping,
      // bridge-auth
      bridge::auth::native_auth_is_available,
      bridge::auth::native_auth_profiles_ready,
      bridge::auth::native_auth_restart_profile_restore,
      bridge::auth::native_auth_restore_profiles,
      bridge::auth::native_auth_save_profiles,
      bridge::auth::native_auth_remove_refresh_token,
      bridge::auth::native_auth_session_login,
      bridge::auth::native_auth_session_refresh,
      bridge::auth::native_auth_connection_share,
      bridge::auth::native_auth_redeem_connection_share,
      bridge::auth::native_auth_session_logout,
      // bridge-misc
      bridge::store::store_get,
      bridge::store::store_set,
      bridge::store::store_remove,
      bridge::info::app_get_info,
      bridge::external::app_open_external,
      bridge::notifications::notifications_show,
      bridge::notifications::notifications_set_badge,
      bridge::updater::updater_check,
      bridge::updater::updater_state,
      bridge::updater::updater_set_settings,
      bridge::updater::updater_set_busy,
      bridge::updater::updater_download,
      bridge::updater::updater_install,
      // deeplinks
      deeplink::deeplink_navigation_ready,
      // engine
      engine::engine_status,
      // titlebar
      window_chrome::window_chrome_start_drag,
      window_chrome::window_chrome_title_bar_double_click,
      window_chrome::window_chrome_page_ready,
      // wallet-forwarding
      bridge::wallet::wallet_request,
      bridge::wallet::wallet_request_cancel,
      bridge::wallet::wallet_request_reopen,
      bridge::wallet::wallet_request_status,
      bridge::wallet::wallet_capabilities,
    ])
    .setup(|app| {
      let handle = app.handle().clone();
      // This run's log first, so every start-up line lands in it.
      web_server::start_log(&handle);
      web_server::log_startup(&handle, "setup");
      // First, before any child process starts: SIGTERM/SIGINT/SIGHUP quit
      // through RunEvent::Exit below.
      signals::listen(&handle);
      #[cfg(feature = "auto-install")]
      if bridge::updater::recover(&handle) {
        handle.manage(Restored);
        return Ok(());
      }
      // deeplinks registers the single-instance and deep-link handlers
      // before anything else can open a window.
      deeplink::setup(&handle)?;
      bridge::setup(&handle)?;

      let port = match web_server::init(&handle) {
        Ok(port) => port,
        Err(reason) => {
          web_server::log_host(&handle, &format!("web server stopped: {reason}"));
          return window::show_startup_error(&handle, &reason);
        }
      };
      // The web server first: Node's start-up (the longest step before the
      // page can load) then overlaps the window and WebView2 creation. The
      // server thread waits for the window before pointing it at the page.
      let ready = web_server::start_in_background(handle.clone());
      let window = window::build_main_window(&handle, port)?;
      let _ = ready.send(window);
      web_server::log_startup(&handle, "main window shown");

      engine::setup(&handle)?;
      Ok(())
    })
    .build(context)
    .expect("error while building 6529 Desktop");

  // The one shutdown path: a normal quit, `app.exit` (signals.rs) and the
  // last window closing all end here.
  let on_event = |app: &tauri::AppHandle, event| {
    // Setup precedes Ready. Let Tauri release its single-instance resources
    // on exit, without handling links, recording health or installing again.
    #[cfg(feature = "auto-install")]
    if app.try_state::<Restored>().is_some() {
      if matches!(event, RunEvent::Ready) {
        #[cfg(target_os = "macos")]
        app.request_restart();
        #[cfg(target_os = "linux")]
        app.exit(tauri::RESTART_EXIT_CODE);
        // The Windows installer launches the previous release.
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        app.exit(0);
      }
      return;
    }
    // macOS: links opened while running or at launch. Handled here, before
    // any window could see them (see the plugin note above).
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    if let RunEvent::Opened { urls } = &event {
      deeplink::opened(app, urls);
    }
    if let RunEvent::Exit = event {
      window::placement::save(app);
      engine::shutdown(app);
      web_server::shutdown(app);
      bridge::updater::on_exit(app);
    }
  };
  #[cfg(not(all(target_os = "linux", feature = "auto-install")))]
  app.run(on_event);
  #[cfg(all(target_os = "linux", feature = "auto-install"))]
  {
    let code = app.run_return(on_event);
    if code != tauri::RESTART_EXIT_CODE {
      std::process::exit(code);
    }
    // Tauri's default restart carries the old AppImage's search paths
    // into the next process. Start the installed image with the same
    // cleanup we use when opening a browser, after Tauri has shut down.
    let args = deeplink::restart_environment(tauri::Env::default()).args_os;
    let restart = updates::auto::linux::running().and_then(|image| {
      bridge::external::host_command(image)
        .args(args.into_iter().skip(1))
        .spawn()
        .map(drop)
        .map_err(|e| e.to_string())
    });
    if let Err(error) = restart {
      eprintln!("[desktop] could not restart the installed AppImage: {error}");
      std::process::exit(1);
    }
  }
}

/// Returns the main window, if it exists.
pub fn main_window<R: tauri::Runtime>(
  app: &tauri::AppHandle<R>,
) -> Option<tauri::WebviewWindow<R>> {
  app.get_webview_window(window::MAIN_LABEL)
}

#[cfg(test)]
mod tests {
  use super::instance_identifier;

  /// wallet-forwarding (review F6): the seam that keeps wallet return links
  /// away from pages on macOS. The deep-link plugin (which broadcasts every
  /// opened URL to all listeners there) is not loaded on macOS, the host
  /// takes RunEvent::Opened itself, and the page may never emit events (it
  /// could otherwise feed the host's own handlers).
  #[test]
  fn macos_link_events_never_reach_pages() {
    let source = include_str!("lib.rs");
    let plugin = source
      .find(".plugin(tauri_plugin_deep_link::init())")
      .unwrap();
    let gate = source[..plugin]
      .rfind("#[cfg(not(any(target_os = \"macos\", target_os = \"ios\")))]")
      .unwrap();
    assert!(
      !source[gate..plugin].contains(';'),
      "the plugin line must be the statement right after the macOS gate"
    );
    assert!(source.contains("RunEvent::Opened { urls }"));
    let deeplink = include_str!("deeplink.rs");
    assert!(!deeplink.contains("on_open_url("));
    for capability in [
      include_str!("../capabilities-runtime/main-window.json"),
      include_str!("../capabilities-runtime/builtin-pages.json"),
    ] {
      assert!(!capability.contains("allow-emit"), "{capability}");
      assert!(!capability.contains("core:event:default"), "{capability}");
      assert!(!capability.contains("core:default"), "{capability}");
      assert!(!capability.contains("deep-link:"), "{capability}");
    }
  }

  #[test]
  fn instance_names() {
    assert_eq!(
      instance_identifier("io.6529.desktop.dev", "parity").as_deref(),
      Some("io.6529.desktop.dev.parity")
    );
    assert_eq!(
      instance_identifier("io.6529.desktop.dev", "lane-2").as_deref(),
      Some("io.6529.desktop.dev.lane-2")
    );
    for bad in ["", "Parity", "a.b", "a/b", "..", "a b", &"x".repeat(33)] {
      assert_eq!(
        instance_identifier("io.6529.desktop.dev", bad),
        None,
        "{bad:?}"
      );
    }
  }
}
