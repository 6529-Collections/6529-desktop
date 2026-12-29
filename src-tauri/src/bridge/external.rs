// OWNER: bridge-misc
//
// window.api.openExternal and openExternalChrome/Firefox/Brave
// (bridge-js/21-api-info-external.js). Opens an http(s) URL in the system
// browser, or in a named browser when it is installed, falling back to the
// system browser otherwise (Electron: `open-external*` + browser-launch.ts).
// Never opens file:, javascript:, custom schemes or local paths from the page.
//
// Browser lookup: Windows reads the "App Paths" registry entry
// (HKCU, then HKLM) and then well-known install folders; macOS runs
// `open -a <App>` and falls back if it fails; Linux tries the usual
// executable names on PATH.

#[cfg(windows)]
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Runtime, Url};
use tauri_plugin_opener::OpenerExt;

/// Longest URL accepted. Browser-connector links carry a payload, so this is
/// generous, but bounded.
pub const MAX_URL_LEN: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Browser {
  Chrome,
  Firefox,
  Brave,
}

impl Browser {
  pub fn parse(name: &str) -> Result<Self, String> {
    match name {
      "chrome" => Ok(Self::Chrome),
      "firefox" => Ok(Self::Firefox),
      "brave" => Ok(Self::Brave),
      _ => Err("unknown browser".into()),
    }
  }

  pub fn label(self) -> &'static str {
    match self {
      Self::Chrome => "Chrome",
      Self::Firefox => "Firefox",
      Self::Brave => "Brave",
    }
  }
}

/// Accepts absolute http(s) URLs with a host, no credentials, within the
/// length limit. Count the full input before trimming pasted whitespace.
pub fn validate_external_url(raw: &str) -> Result<Url, String> {
  if raw.len() > MAX_URL_LEN {
    return Err("URL is too long".into());
  }
  let url = Url::parse(raw.trim()).map_err(|_| "not a valid URL".to_string())?;
  if !matches!(url.scheme(), "http" | "https") {
    return Err("only http and https links can be opened".into());
  }
  if url.host_str().is_none_or(str::is_empty) {
    return Err("URL has no host".into());
  }
  if !url.username().is_empty() || url.password().is_some() {
    return Err("URLs with credentials are not opened".into());
  }
  Ok(url)
}

// All four bridge calls share three slots. Each slot becomes available
// five seconds after use. A named browser and its fallback use one slot.
const MAX_EXTERNAL_OPENS: usize = 3;
const OPEN_WINDOW: Duration = Duration::from_secs(5);
type OpenTimes = Mutex<[Option<Instant>; MAX_EXTERNAL_OPENS]>;

fn reserve_external_open(opens: &OpenTimes, clock: impl FnOnce() -> Instant) -> Result<(), String> {
  let mut times = opens.lock().map_err(|_| "external links unavailable")?;
  let now = clock();
  for slot in times.iter_mut() {
    if slot.is_none_or(|last| now.saturating_duration_since(last) >= OPEN_WINDOW) {
      *slot = Some(now);
      return Ok(());
    }
  }
  Err("external-open-limit".into())
}

/// `window.api.openExternal(url)` (browser = null) and the per-browser
/// variants (browser = "chrome" | "firefox" | "brave"). The host validates
/// the request and reserves a slot before starting the browser in the background.
#[tauri::command]
pub fn app_open_external(
  app: AppHandle,
  url: String,
  browser: Option<String>,
) -> Result<(), String> {
  let url = validate_external_url(&url)?;
  let browser = browser.as_deref().map(Browser::parse).transpose()?;
  static OPENS: OpenTimes = Mutex::new([None; MAX_EXTERNAL_OPENS]);
  reserve_external_open(&OPENS, Instant::now)?;
  std::thread::spawn(move || {
    if let Some(browser) = browser {
      match launch_browser(browser, url.as_str()) {
        Ok(()) => return,
        Err(err) => crate::web_server::log_host(
          &app,
          &format!(
            "could not open {}; opening the default browser instead: {err}",
            browser.label()
          ),
        ),
      }
    }
    if let Err(err) = open_with_system(&app, url.as_str()) {
      crate::web_server::log_host(&app, &format!("could not open external link: {err}"));
    }
  });
  Ok(())
}

/// Starts `browser` with `url`. Errors if it is not installed or fails to start.
#[cfg(windows)]
fn launch_browser(browser: Browser, url: &str) -> Result<(), String> {
  let exe = find_windows_browser(browser).ok_or("not installed")?;
  Command::new(exe)
    .arg(url)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .map(drop)
    .map_err(|e| e.to_string())
}

#[cfg(target_os = "macos")]
fn launch_browser(browser: Browser, url: &str) -> Result<(), String> {
  let app_name = match browser {
    Browser::Chrome => "Google Chrome",
    Browser::Firefox => "Firefox",
    Browser::Brave => "Brave Browser",
  };
  // `open -a` exits at once, non-zero when the app is not installed.
  let status = Command::new("/usr/bin/open")
    .args(["-a", app_name, url])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .status()
    .map_err(|e| e.to_string())?;
  if status.success() {
    Ok(())
  } else {
    Err(format!("`open -a` exited with {status}"))
  }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn launch_browser(browser: Browser, url: &str) -> Result<(), String> {
  let names: &[&str] = match browser {
    Browser::Chrome => &["google-chrome", "google-chrome-stable"],
    Browser::Firefox => &["firefox"],
    Browser::Brave => &["brave-browser", "brave"],
  };
  for name in names {
    let mut cmd = Command::new(name);
    // Inside the AppImage: start the browser without the image's environment.
    #[cfg(target_os = "linux")]
    if let Some(appdir) = appimage_dir() {
      host_env(&mut cmd, &appdir);
    }
    let started = cmd
      .arg(url)
      .stdin(Stdio::null())
      .stdout(Stdio::null())
      .stderr(Stdio::null())
      .spawn();
    if started.is_ok() {
      return Ok(());
    }
  }
  Err("not installed".into())
}

/// Executable name registered under "App Paths" and install folders relative
/// to Program Files / Program Files (x86) / Local AppData.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_browser_candidates(browser: Browser) -> (&'static str, &'static [&'static str]) {
  match browser {
    Browser::Chrome => ("chrome.exe", &[r"Google\Chrome\Application\chrome.exe"]),
    Browser::Firefox => ("firefox.exe", &[r"Mozilla Firefox\firefox.exe"]),
    Browser::Brave => (
      "brave.exe",
      &[r"BraveSoftware\Brave-Browser\Application\brave.exe"],
    ),
  }
}

#[cfg(windows)]
fn find_windows_browser(browser: Browser) -> Option<PathBuf> {
  let (exe, relative) = windows_browser_candidates(browser);
  if let Some(path) = app_paths_lookup(exe) {
    return Some(path);
  }
  ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
    .iter()
    .filter_map(std::env::var_os)
    .flat_map(|base| {
      relative
        .iter()
        .map(move |rel| PathBuf::from(&base).join(rel))
    })
    .find(|p| p.is_file())
}

/// Reads the default value of
/// `HKCU|HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\<exe>`.
#[cfg(windows)]
fn app_paths_lookup(exe: &str) -> Option<PathBuf> {
  use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
  };
  let subkey: Vec<u16> = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}")
    .encode_utf16()
    .chain(std::iter::once(0))
    .collect();
  for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: valid NUL-terminated subkey, null value name (default value),
    // and a buffer whose byte size is passed in `size`.
    let status = unsafe {
      RegGetValueW(
        root,
        subkey.as_ptr(),
        std::ptr::null(),
        RRF_RT_REG_SZ,
        std::ptr::null_mut(),
        buf.as_mut_ptr().cast(),
        &mut size,
      )
    };
    if status == 0 {
      let len = (size as usize / 2).min(buf.len());
      let value = String::from_utf16_lossy(&buf[..len]);
      let value = value.trim_end_matches('\0').trim().trim_matches('"');
      let path = PathBuf::from(value);
      if path.is_file() {
        return Some(path);
      }
    }
  }
  None
}

/// Opens `url` (http(s) or mailto, checked by the caller) with the system's
/// default handler. Linux, inside the AppImage: through `xdg-open` (or the
/// next launcher the `open` crate knows) with the AppImage's environment
/// taken out ([`outside_appimage_env`]), so the browser or mail client does
/// not load the image's libraries, GTK modules and GStreamer plugins.
/// Everywhere else: the opener plugin, as before.
pub fn open_with_system<R: Runtime>(app: &AppHandle<R>, url: &str) -> Result<(), String> {
  #[cfg(target_os = "linux")]
  if let Some(appdir) = appimage_dir() {
    return linux_open(url, &appdir);
  }
  app
    .opener()
    .open_url(url, None::<&str>)
    .map_err(|e| e.to_string())
}

/// The AppImage this program runs from, by the runtime's `APPDIR` and
/// `APPIMAGE`: `(APPDIR, APPIMAGE)`, only when `exe` (this program, its path
/// resolved) lies under `APPDIR`, folder by folder. Another AppImage that
/// starts this program passes its own values down; this program then lies
/// outside that `APPDIR`, and neither is trusted.
///
/// The runtime builds `APPDIR` from `TMPDIR` without resolving symlinks. With
/// a symlink on that path, `exe` lies under the folder `APPDIR` resolves to
/// instead (`resolve`, called only when the plain match fails). `APPDIR` is
/// still returned as the runtime wrote it: the AppImage's hooks built their
/// variables from that string, and the cleanup for launched programs must
/// match them. A relative `APPDIR`, or one with `..`, is never trusted. Pure,
/// given `resolve`.
pub fn running_appimage(
  appdir: Option<&str>,
  appimage: Option<&str>,
  exe: &std::path::Path,
  resolve: impl FnOnce(&str) -> Option<std::path::PathBuf>,
) -> Option<(String, Option<String>)> {
  let appdir = appdir.filter(|d| !d.is_empty())?;
  let dir = std::path::Path::new(appdir);
  if !dir.has_root()
    || dir
      .components()
      .any(|c| c == std::path::Component::ParentDir)
  {
    return None;
  }
  let inside = exe.starts_with(dir) || resolve(appdir).is_some_and(|real| exe.starts_with(real));
  inside.then(|| {
    (
      appdir.to_owned(),
      appimage.filter(|a| !a.is_empty()).map(str::to_owned),
    )
  })
}

/// [`running_appimage`] for this process.
#[cfg(target_os = "linux")]
pub(crate) fn this_appimage() -> Option<(String, Option<String>)> {
  let exe = std::env::current_exe().ok()?;
  running_appimage(
    std::env::var("APPDIR").ok().as_deref(),
    std::env::var("APPIMAGE").ok().as_deref(),
    &exe,
    |dir| std::fs::canonicalize(dir).ok(),
  )
}

/// The folder whose environment is taken out of programs started from here:
/// the AppImage this program runs from, or, whenever `APPIMAGE` is set, `APPDIR`
/// as it is (empty when unset: then only the AppImage's own variables go).
#[cfg(target_os = "linux")]
fn appimage_dir() -> Option<String> {
  let appdir = std::env::var("APPDIR").ok().filter(|d| !d.is_empty());
  let exe_inside = match (&appdir, std::env::current_exe()) {
    (Some(dir), Ok(exe)) => exe.starts_with(dir),
    _ => false,
  };
  if exe_inside || std::env::var_os("APPIMAGE").is_some() {
    Some(appdir.unwrap_or_default())
  } else {
    None
  }
}

/// Applies [`outside_appimage_env`] to a command about to start a program
/// that lives outside the AppImage.
#[cfg(target_os = "linux")]
fn host_env(cmd: &mut Command, appdir: &str) {
  let mut vars = Vec::new();
  for (key, value) in std::env::vars_os() {
    let Ok(key) = key.into_string() else {
      continue;
    };
    match value.into_string() {
      Ok(value) => vars.push((key, value)),
      // Not UTF-8: removed when it names a path inside the image.
      Err(raw) => {
        if !appdir.is_empty() && raw.to_string_lossy().contains(appdir) {
          cmd.env_remove(&key);
        }
      }
    }
  }
  for (key, value) in outside_appimage_env(&vars, appdir) {
    match value {
      Some(value) => cmd.env(key, value),
      None => cmd.env_remove(key),
    };
  }
  // Started in the person's home folder, never inside the image (AppRun
  // enters the image's usr/ folder, and children inherit that otherwise).
  let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
  cmd.current_dir(home.unwrap_or_else(|| "/".into()));
}

/// A command for a program outside the AppImage (desktop tools such as
/// `xdg-mime`): without the image's environment when running from one.
#[cfg(target_os = "linux")]
pub(crate) fn host_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
  let mut cmd = Command::new(program);
  if let Some(appdir) = appimage_dir() {
    host_env(&mut cmd, &appdir);
  }
  cmd
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
  cmd
}

#[cfg(target_os = "linux")]
fn linux_open(url: &str, appdir: &str) -> Result<(), String> {
  let mut last = String::from("no launcher (xdg-open, gio, ...) is installed");
  for mut cmd in open::commands(url) {
    host_env(&mut cmd, appdir);
    cmd
      .stdin(Stdio::null())
      .stdout(Stdio::null())
      .stderr(Stdio::null());
    match cmd.spawn() {
      Ok(mut child) => {
        // Reaped off this thread; xdg-open may wait for the browser.
        std::thread::spawn(move || {
          let _ = child.wait();
        });
        return Ok(());
      }
      Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
      Err(err) => last = err.to_string(),
    }
  }
  Err(last)
}

/// Environment changes for a program started from inside the AppImage that
/// lives outside it (the browser, the mail client). The image's start-up
/// scripts (AppRun and linuxdeploy's GTK and GStreamer hooks) put the image's
/// folders in front of search paths (`PATH`, `LD_LIBRARY_PATH`,
/// `XDG_DATA_DIRS`, `GST_PLUGIN_*`, `GTK_PATH`, ...), point other variables
/// into it (`GTK_EXE_PREFIX`, `GDK_PIXBUF_MODULE_FILE`, `GSETTINGS_SCHEMA_DIR`,
/// ...), set `GDK_BACKEND=x11`, a GTK theme (empty or `Adwaita[:variant]`)
/// and `GST_REGISTRY_REUSE_PLUGIN_SCANNER`; the app adds `GST_REGISTRY_1_0`
/// (lib.rs). For every variable: list entries inside `appdir` are dropped
/// (the variable is removed when nothing is left); `APPDIR`, `APPIMAGE`,
/// `ARGV0`, `OWD`, `GDK_BACKEND=x11`, such a `GTK_THEME` and the two
/// GStreamer registry settings are removed. Returns only the changes:
/// `(name, Some(new value))` or `(name, None)` to remove. Pure.
pub fn outside_appimage_env(
  vars: &[(String, String)],
  appdir: &str,
) -> Vec<(String, Option<String>)> {
  // `$APPDIR//usr/lib`: the hooks write double slashes.
  let squash = |p: &str| {
    let mut out = String::with_capacity(p.len());
    for c in p.chars() {
      if !(c == '/' && out.ends_with('/')) {
        out.push(c);
      }
    }
    out
  };
  let root = squash(appdir.trim_end_matches('/'));
  let inside = |p: &str| {
    let p = squash(p);
    !root.is_empty() && (p == root || p.starts_with(&format!("{root}/")))
  };
  let mut changes = Vec::new();
  for (key, value) in vars {
    let remove = matches!(
      key.as_str(),
      "APPDIR"
        | "APPIMAGE"
        | "ARGV0"
        | "OWD"
        | "GST_REGISTRY_1_0"
        | "GST_REGISTRY_REUSE_PLUGIN_SCANNER"
    ) || (key == "GDK_BACKEND" && value == "x11")
      || (key == "GTK_THEME"
        && (value.is_empty() || value == "Adwaita" || value.starts_with("Adwaita:")));
    if remove {
      changes.push((key.clone(), None));
      continue;
    }
    let parts: Vec<&str> = value.split(':').collect();
    let kept: Vec<&str> = parts.iter().copied().filter(|p| !inside(p)).collect();
    if kept.len() == parts.len() {
      continue;
    }
    let kept: Vec<&str> = kept.into_iter().filter(|p| !p.is_empty()).collect();
    changes.push((key.clone(), (!kept.is_empty()).then(|| kept.join(":"))));
  }
  changes
}

/// GStreamer settings for the web view inside the AppImage (`appdir`): the
/// bundled plugins only, never the host's; the bundled `gst-plugin-scanner`
/// reads them in its own process (otherwise every plugin is loaded into the
/// web process, and one that links another libsoup aborts it); a registry of
/// the app's own under `cache_dir`, so the host's GStreamer registry is not
/// rewritten. The AppImage's GStreamer hook sets the paths too, but from
/// `APPDIR`, which is empty when the image's folder is started directly.
/// `has` tells whether a path exists. Pure.
pub fn appimage_gstreamer_env(
  appdir: &str,
  cache_dir: &str,
  has: impl Fn(&str) -> bool,
) -> Vec<(&'static str, String)> {
  let plugins = format!("{appdir}/usr/lib/gstreamer-1.0");
  if appdir.is_empty() || !has(&plugins) {
    return Vec::new();
  }
  let mut env = vec![
    ("GST_PLUGIN_SYSTEM_PATH_1_0", plugins.clone()),
    ("GST_PLUGIN_PATH_1_0", plugins),
  ];
  for (key, file) in [
    ("GST_PLUGIN_SCANNER_1_0", "gst-plugin-scanner"),
    ("GST_PTP_HELPER_1_0", "gst-ptp-helper"),
  ] {
    let path = format!("{appdir}/usr/lib/gstreamer1.0/gstreamer-1.0/{file}");
    if has(&path) {
      env.push((key, path));
    }
  }
  if !cache_dir.is_empty() {
    env.push((
      "GST_REGISTRY_1_0",
      format!("{cache_dir}/6529-desktop/gstreamer-1.0/registry.x86_64.bin"),
    ));
  }
  env
}

/// Start-up work for this module. Called once from `bridge::setup`.
pub fn setup(_app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn external_opens_allow_a_short_burst_and_recover_at_the_boundary() {
    let opens = Mutex::new([None; MAX_EXTERNAL_OPENS]);
    let start = Instant::now();
    for _ in 0..MAX_EXTERNAL_OPENS {
      reserve_external_open(&opens, || start).unwrap();
    }
    let next = start + OPEN_WINDOW;
    assert_eq!(
      reserve_external_open(&opens, || next - Duration::from_millis(1)).unwrap_err(),
      "external-open-limit"
    );
    reserve_external_open(&opens, || next).unwrap();
  }

  #[test]
  fn external_opens_return_each_slot_separately() {
    let opens = Mutex::new([None; MAX_EXTERNAL_OPENS]);
    let start = Instant::now();
    let reserve = |seconds| reserve_external_open(&opens, || start + Duration::from_secs(seconds));
    reserve(0).unwrap();
    reserve(1).unwrap();
    reserve(2).unwrap();
    assert!(reserve(4).is_err());
    reserve(5).unwrap();
    assert!(reserve(5).is_err());
    reserve(6).unwrap();
    reserve(7).unwrap();
  }

  #[test]
  fn appimage_variables_are_trusted_only_from_inside_the_image() {
    use std::path::{Path, PathBuf};
    let d = "/tmp/.mount_6529-Dxyz";
    let img = "/home/u/6529-Desktop_0.1.0_linux-x86_64.AppImage";
    let inside = Path::new("/tmp/.mount_6529-Dxyz/usr/bin/desktop-6529");
    // No symlinks: a folder resolves to itself.
    let same = |dir: &str| Some(PathBuf::from(dir));
    let unused = |_: &str| -> Option<PathBuf> { panic!("resolved without need") };
    assert_eq!(
      running_appimage(Some(d), Some(img), inside, unused),
      Some((d.to_string(), Some(img.to_string())))
    );
    assert_eq!(
      running_appimage(Some(d), None, inside, unused),
      Some((d.to_string(), None))
    );
    // Inherited from another AppImage that started this program.
    for exe in [
      "/home/u/src/target/debug/desktop-6529",
      "/usr/bin/desktop-6529",
      "/tmp/.mount_6529-Dxyz-other/usr/bin/desktop-6529",
    ] {
      assert_eq!(
        running_appimage(Some(d), Some(img), Path::new(exe), same),
        None,
        "{exe}"
      );
    }
    // Folder by folder: /tmp/app does not hold /tmp/apple.
    let apple = Path::new("/tmp/apple/usr/bin/desktop-6529");
    assert_eq!(
      running_appimage(Some("/tmp/app"), Some(img), apple, same),
      None
    );
    assert_eq!(running_appimage(None, Some(img), inside, same), None);
    assert_eq!(running_appimage(Some(""), Some(img), inside, same), None);
  }

  #[test]
  fn appimage_mounted_through_a_symlink_keeps_the_runtimes_appdir() {
    use std::path::{Path, PathBuf};
    // TMPDIR is /home/u/tmp, a symlink to /data/tmp. The runtime writes
    // APPDIR through the link; the program's own path is resolved.
    let d = "/home/u/tmp/.mount_6529-Dxyz";
    let img = "/home/u/6529-Desktop_0.1.0_linux-x86_64.AppImage";
    let exe = Path::new("/data/tmp/.mount_6529-Dxyz/usr/bin/desktop-6529");
    let real = "/data/tmp/.mount_6529-Dxyz";
    let resolve = |dir: &str| (dir == d).then(|| PathBuf::from(real));
    // Accepted, and APPDIR comes back as the runtime wrote it (the GTK hook's
    // variables name that string).
    assert_eq!(
      running_appimage(Some(d), Some(img), exe, resolve),
      Some((d.to_string(), Some(img.to_string())))
    );
    // The resolved folder is compared folder by folder too.
    let other = Path::new("/data/tmp/.mount_6529-Dxyz-other/usr/bin/desktop-6529");
    assert_eq!(running_appimage(Some(d), Some(img), other, resolve), None);
    // A folder that does not resolve is not trusted.
    assert_eq!(running_appimage(Some(d), Some(img), exe, |_| None), None);
    // A relative APPDIR, or one with `..`, is refused before it is resolved.
    let unused = |_: &str| -> Option<PathBuf> { panic!("resolved a refused APPDIR") };
    for dir in [
      "home/u/tmp/.mount_6529-Dxyz",
      "/home/u/tmp/x/../.mount_6529-Dxyz",
    ] {
      assert_eq!(
        running_appimage(Some(dir), Some(img), exe, unused),
        None,
        "{dir}"
      );
    }
  }

  #[test]
  fn appimage_gstreamer_uses_the_bundled_plugins_and_scanner() {
    let d = "/tmp/.mount_6529-Dxyz";
    let all = |_: &str| true;
    let env = appimage_gstreamer_env(d, "/home/u/.cache", all);
    let get = |k: &str| {
      env
        .iter()
        .find(|(key, _)| *key == k)
        .map(|(_, v)| v.as_str())
    };
    assert_eq!(
      get("GST_PLUGIN_SYSTEM_PATH_1_0"),
      Some("/tmp/.mount_6529-Dxyz/usr/lib/gstreamer-1.0")
    );
    assert_eq!(
      get("GST_PLUGIN_PATH_1_0"),
      Some("/tmp/.mount_6529-Dxyz/usr/lib/gstreamer-1.0")
    );
    assert_eq!(
      get("GST_PLUGIN_SCANNER_1_0"),
      Some("/tmp/.mount_6529-Dxyz/usr/lib/gstreamer1.0/gstreamer-1.0/gst-plugin-scanner")
    );
    assert_eq!(
      get("GST_REGISTRY_1_0"),
      Some("/home/u/.cache/6529-desktop/gstreamer-1.0/registry.x86_64.bin")
    );
    // No bundled plugins (or no image): nothing changes.
    assert!(appimage_gstreamer_env(d, "/c", |_: &str| false).is_empty());
    assert!(appimage_gstreamer_env("", "/c", all).is_empty());
    // A scanner that is not there is not named.
    let no_scanner = appimage_gstreamer_env(d, "", |p: &str| !p.ends_with("gst-plugin-scanner"));
    assert!(!no_scanner
      .iter()
      .any(|(k, _)| *k == "GST_PLUGIN_SCANNER_1_0"));
    assert!(!no_scanner.iter().any(|(k, _)| *k == "GST_REGISTRY_1_0"));
  }

  #[test]
  fn appimage_environment_is_taken_out_for_outside_programs() {
    let d = "/tmp/.mount_6529-Dxyz";
    let v = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
      pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    };
    let vars = v(&[
      ("APPDIR", d),
      (
        "APPIMAGE",
        "/home/u/6529-Desktop_0.1.0_linux-x86_64.AppImage",
      ),
      ("ARGV0", "./6529.AppImage"),
      ("OWD", "/home/u"),
      (
        "PATH",
        "/tmp/.mount_6529-Dxyz/usr/bin:/usr/local/bin:/usr/bin",
      ),
      ("LD_LIBRARY_PATH", "/tmp/.mount_6529-Dxyz/usr/lib:"),
      (
        "XDG_DATA_DIRS",
        "/tmp/.mount_6529-Dxyz/usr/share:/usr/share:/usr/local/share",
      ),
      ("GTK_EXE_PREFIX", "/tmp/.mount_6529-Dxyz//usr"),
      (
        "GDK_PIXBUF_MODULE_FILE",
        "/tmp/.mount_6529-Dxyz//usr/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache",
      ),
      (
        "GST_PLUGIN_SYSTEM_PATH_1_0",
        "/tmp/.mount_6529-Dxyz/usr/lib/gstreamer-1.0",
      ),
      ("GDK_BACKEND", "x11"),
      ("GTK_THEME", "Adwaita:light"),
      ("GST_REGISTRY_REUSE_PLUGIN_SCANNER", "no"),
      (
        "GST_REGISTRY_1_0",
        "/home/u/.cache/6529-desktop/gstreamer-1.0/registry.x86_64.bin",
      ),
      ("PWD", "/tmp/.mount_6529-Dxyz/usr"),
      // Untouched: the user's own values, and a look-alike path.
      ("HOME", "/home/u"),
      ("LANG", "en_US.UTF-8"),
      ("SOMETHING", "/tmp/.mount_6529-Dxyz-other/usr"),
      ("WAYLAND_DISPLAY", "wayland-0"),
    ]);
    let mut changes = outside_appimage_env(&vars, d);
    changes.sort();
    let s = |x: &str| Some(x.to_string());
    let want = vec![
      ("APPDIR".to_string(), None),
      ("APPIMAGE".to_string(), None),
      ("ARGV0".to_string(), None),
      ("GDK_BACKEND".to_string(), None),
      ("GDK_PIXBUF_MODULE_FILE".to_string(), None),
      ("GST_PLUGIN_SYSTEM_PATH_1_0".to_string(), None),
      ("GST_REGISTRY_1_0".to_string(), None),
      ("GST_REGISTRY_REUSE_PLUGIN_SCANNER".to_string(), None),
      ("GTK_EXE_PREFIX".to_string(), None),
      ("GTK_THEME".to_string(), None),
      ("LD_LIBRARY_PATH".to_string(), None),
      ("OWD".to_string(), None),
      ("PATH".to_string(), s("/usr/local/bin:/usr/bin")),
      ("PWD".to_string(), None),
      (
        "XDG_DATA_DIRS".to_string(),
        s("/usr/share:/usr/local/share"),
      ),
    ];
    assert_eq!(changes, want);
    // A person's own (non-Adwaita) GTK theme and Wayland backend stay.
    let own = v(&[("GTK_THEME", "Yaru-dark"), ("GDK_BACKEND", "wayland")]);
    assert!(outside_appimage_env(&own, d).is_empty());
    // No APPDIR known (only APPIMAGE set): only the AppImage's own names go.
    let bare = v(&[("APPIMAGE", "/x.AppImage"), ("PATH", "/usr/bin")]);
    assert_eq!(
      outside_appimage_env(&bare, ""),
      vec![("APPIMAGE".to_string(), None)]
    );
  }

  #[test]
  fn accepts_http_and_https() {
    assert!(validate_external_url("https://6529.io/the-memes").is_ok());
    assert!(validate_external_url("http://localhost:5963/browser-connector?x=1").is_ok());
    assert_eq!(
      validate_external_url("  https://6529.io  ")
        .unwrap()
        .as_str(),
      "https://6529.io/"
    );
  }

  #[test]
  fn pasted_links_count_whitespace_toward_the_byte_limit() {
    let url = "https://6529.io/";
    let padded = format!("{url}{}", " ".repeat(MAX_URL_LEN - url.len()));
    assert_eq!(validate_external_url(&padded).unwrap().as_str(), url);
    assert_eq!(
      validate_external_url(&format!(" {padded}")).unwrap_err(),
      "URL is too long"
    );
    assert!(validate_external_url("  https://user@example.com/  ").is_err());
  }

  #[test]
  fn rejects_other_schemes_and_shapes() {
    for bad in [
      "file:///C:/Windows/System32/calc.exe",
      "javascript:alert(1)",
      "core6529://navigate/x",
      "mailto:hi@example.com",
      "ms-settings:privacy",
      "C:\\Windows\\notepad.exe",
      "/relative/path",
      "",
      "https://user:pass@example.com/",
      "https://user@example.com/",
    ] {
      assert!(validate_external_url(bad).is_err(), "{bad}");
    }
    let long = format!("https://6529.io/{}", "a".repeat(MAX_URL_LEN));
    assert!(validate_external_url(&long).is_err());
  }

  #[test]
  fn browser_names() {
    assert_eq!(Browser::parse("chrome"), Ok(Browser::Chrome));
    assert_eq!(Browser::parse("firefox"), Ok(Browser::Firefox));
    assert_eq!(Browser::parse("brave"), Ok(Browser::Brave));
    assert!(Browser::parse("edge").is_err());
    assert!(Browser::parse("C:\\evil.exe").is_err());
    assert_eq!(windows_browser_candidates(Browser::Brave).0, "brave.exe");
  }
}
