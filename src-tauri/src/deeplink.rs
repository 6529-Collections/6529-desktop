// OWNER: deeplinks
//
// Deep links and single instance.
//
// The app owns one custom scheme, read from `plugins.deep-link.desktop.schemes`
// in the Tauri config: `localcore6529` in `tauri.conf.json` (dev and unsigned
// builds, so they never take over an installed app's links) and `core6529` in
// `tauri.production.conf.json` (release builds: `tauri build --config ...`).
//
// A second launch of the app hands its arguments to the running instance
// (tauri-plugin-single-instance) and exits; the running instance focuses its
// window and takes the first argument that uses the scheme. A cold start reads
// the same argument from its own command line. macOS delivers links through
// the app's own `RunEvent::Opened` handler instead (lib.rs; the deep-link plugin is not
// loaded on macOS, so opened URLs are never broadcast to pages).
//
// Every link is parsed and validated here, then queued until the page calls
// `window.api.navigationReady()` (bridge-js/30-deeplinks.js), and delivered in
// arrival order:
//   <scheme>://connector?data=<json object>   -> "wallet-connection" event
//   <scheme>://share-connection[?q][#f]       -> "navigate" event "/accept-connection-sharing?q#f"
//   <scheme>://navigate/<path>[?q][#f]        -> "navigate" event "/<path>?q#f" (same origin only)
//   <scheme>://wallet?data=<json object>      -> bridge::wallet (wallet-forwarding), consumed by
//                                                the host at once: never queued, never emitted
//   <scheme>://notification?id=<32 hex>       -> "notification-navigate" event with the click
//                                                target bridge::notifications kept under n
//                                                (a Windows toast's launch URL), else
//                                                /notifications
// The page does the navigation itself (its router), as in the Electron app.
// A new document in the main window (reload, full navigation) closes the gate
// again until that document calls navigationReady.
//
// Links carry private data (wallet auth payloads, device-setup keys in the
// fragment): never log a query, fragment or connector payload.
//
// Electron reference: 6529-core electron-src/deep-link-queue.ts,
// connection-deep-link.ts and the second-instance/open-url code in index.ts.

use std::collections::VecDeque;
use std::sync::Mutex;

use percent_encoding::percent_decode_str;
use tauri::plugin::TauriPlugin;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Emitter, EventTarget, Manager, Runtime, Url};

pub const LOCAL_SCHEME: &str = "localcore6529";
pub const STAGING_SCHEME: &str = "stagingcore6529";
pub const PRODUCTION_SCHEME: &str = "core6529";
/// The only schemes a build may be configured with (the Electron app's set).
pub const KNOWN_SCHEMES: &[&str] = &[LOCAL_SCHEME, STAGING_SCHEME, PRODUCTION_SCHEME];

/// Longest accepted link. Windows command lines stop at 32767 characters; a
/// connector payload with its sign-in data is a few kilobytes.
pub const MAX_URL_LEN: usize = 16 * 1024;
/// Longest accepted `navigate` path.
pub const MAX_PATH_LEN: usize = 2048;
/// Links held while the page is not ready; later ones are dropped.
pub const MAX_PENDING: usize = 16;
/// Longest accepted `wallet` link (a result is at most 1 KiB of JSON,
/// percent-encoded up to three times that).
pub const MAX_WALLET_LINK_LEN: usize = 4096;

/// Host-to-page event for navigation links. Payload: a same-origin path with
/// query and fragment.
pub const EVENT_NAVIGATE: &str = "navigate";
/// Host-to-page event for wallet connections. Payload: the connector JSON.
pub const EVENT_WALLET_CONNECTION: &str = "wallet-connection";

/// Set to `0` to skip registering the scheme with the OS at start-up
/// (Windows and Linux; macOS registers through the bundle's Info.plist).
pub const ENV_REGISTER_SCHEME: &str = "DESKTOP_REGISTER_SCHEME";

const SHARE_CONNECTION_PATH: &str = "/accept-connection-sharing";

/// A validated link, ready for the page.
#[derive(Debug, Clone, PartialEq)]
pub enum DeepLink {
  /// Payload of `connector?data=`: a JSON object.
  WalletConnection(serde_json::Value),
  /// A same-origin path, with the link's query and fragment kept verbatim.
  Navigate(String),
  /// wallet-forwarding: payload of `wallet?data=`, a JSON object. Goes to
  /// `bridge::wallet` only; never reaches the page.
  WalletResult(serde_json::Value),
  /// A clicked Windows toast: the id of its click target in
  /// `bridge::notifications`, resolved when delivered.
  NotificationClick(String),
}

impl DeepLink {
  /// What may be logged about this link: no query, fragment or payload.
  pub fn log_label(&self) -> String {
    match self {
      DeepLink::WalletConnection(_) => "connector".to_string(),
      DeepLink::WalletResult(_) => "wallet".to_string(),
      DeepLink::NotificationClick(_) => "notification".to_string(),
      DeepLink::Navigate(target) => {
        let end = target.find(['?', '#']).unwrap_or(target.len());
        format!("navigate {}", &target[..end])
      }
    }
  }
}

/// Why a link was refused. Safe to log (never contains the link).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
  TooLong,
  ControlCharacter,
  Whitespace,
  Backslash,
  WrongScheme,
  NotAUrl,
  Credentials,
  Port,
  UnknownHost,
  UnexpectedPath,
  MissingData,
  InvalidData,
  PathEmpty,
  PathTooLong,
  PathNotAbsolute,
  ProtocolRelative,
  EncodedSeparator,
  DotSegment,
  InvalidEncoding,
  NestedEncoding,
  /// The route does not accept the supplied query or fragment.
  UnexpectedQuery,
}

/// Parses and validates one link for `scheme` (lower case, without `://`).
pub fn parse(raw: &str, scheme: &str) -> Result<DeepLink, Rejection> {
  if raw.len() > MAX_URL_LEN {
    return Err(Rejection::TooLong);
  }
  // URL parsers silently drop tabs and newlines and trim controls; refuse
  // them up front instead, together with any other whitespace.
  if raw.chars().any(char::is_control) {
    return Err(Rejection::ControlCharacter);
  }
  if raw.chars().any(char::is_whitespace) {
    return Err(Rejection::Whitespace);
  }
  if raw.contains('\\') {
    return Err(Rejection::Backslash);
  }
  let prefix = format!("{scheme}://");
  // `get`, not indexing: the byte at the prefix length may split a character.
  if !raw
    .get(..prefix.len())
    .is_some_and(|head| head.eq_ignore_ascii_case(&prefix))
  {
    return Err(Rejection::WrongScheme);
  }
  let url = Url::parse(raw).map_err(|_| Rejection::NotAUrl)?;
  if url.scheme() != scheme {
    return Err(Rejection::WrongScheme);
  }
  if !url.username().is_empty() || url.password().is_some() {
    return Err(Rejection::Credentials);
  }
  if url.port().is_some() {
    return Err(Rejection::Port);
  }
  match url.host_str() {
    Some("connector") => parse_connector(&url),
    Some("wallet") => parse_wallet_result(raw, &url),
    Some("notification") => parse_notification_click(&url),
    Some("share-connection") => {
      require_bare_path(&url)?;
      parse_navigation(SHARE_CONNECTION_PATH, &url)
    }
    Some("navigate") => {
      // The parser resolves `.`/`..` (also `%2e`) segments, so check the
      // path as written too.
      check_raw_dot_segments(raw_path(raw, &prefix))?;
      let path = url.path();
      check_navigate_path(path)?;
      parse_navigation(path, &url)
    }
    _ => Err(Rejection::UnknownHost),
  }
}

// Match the bundled site's buildBrowserConnectorDeepLink. The site checks
// the active request, deadline and wallet before completing sign-in.
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct ConnectorReply {
  #[serde(rename = "requestId")]
  request_id: String,
  data: ConnectorSignIn,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct ConnectorSignIn {
  kind: String,
  address: String,
  server_signature: String,
  client_signature: String,
}

impl ConnectorReply {
  fn is_valid(&self) -> bool {
    let data = &self.data;
    let address = data
      .address
      .strip_prefix("0x")
      .or_else(|| data.address.strip_prefix("0X"));
    let signature = data.client_signature.strip_prefix("0x");
    let hex = |s: &str| s.bytes().all(|b| b.is_ascii_hexdigit());
    (22..=64).contains(&self.request_id.len())
      && self
        .request_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
      && data.kind == "desktop-sign-in"
      && address.is_some_and(|s| s.len() == 40 && hex(s))
      && signature.is_some_and(|s| (2..=4096).contains(&s.len()) && hex(s))
      && (1..=4096).contains(&data.server_signature.len())
      && data
        .server_signature
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"+/=_.:-".contains(&b))
  }
}

fn parse_connector(url: &Url) -> Result<DeepLink, Rejection> {
  require_bare_path(url)?;
  if url.fragment().is_some() {
    return Err(Rejection::UnexpectedQuery);
  }
  let mut pairs = url.query_pairs();
  let data = match (pairs.next(), pairs.next()) {
    (Some((key, value)), None) if key == "data" => value,
    (None, _) => return Err(Rejection::MissingData),
    _ => return Err(Rejection::UnexpectedQuery),
  };
  let reply: ConnectorReply = serde_json::from_str(&data).map_err(|_| Rejection::InvalidData)?;
  if !reply.is_valid() {
    return Err(Rejection::InvalidData);
  }
  serde_json::to_value(reply)
    .map(DeepLink::WalletConnection)
    .map_err(|_| Rejection::InvalidData)
}

/// wallet-forwarding: `<scheme>://wallet?data=<json object>`, nothing else.
/// The forwarder checks the JSON itself (bridge/wallet/contract.rs).
fn parse_wallet_result(raw: &str, url: &Url) -> Result<DeepLink, Rejection> {
  if raw.len() > MAX_WALLET_LINK_LEN {
    return Err(Rejection::TooLong);
  }
  require_bare_path(url)?;
  if url.fragment().is_some() {
    return Err(Rejection::UnexpectedQuery);
  }
  let mut pairs = url.query_pairs();
  let data = match (pairs.next(), pairs.next()) {
    (Some((key, value)), None) if key == "data" => value.into_owned(),
    (None, _) => return Err(Rejection::MissingData),
    _ => return Err(Rejection::UnexpectedQuery),
  };
  match serde_json::from_str::<serde_json::Value>(&data) {
    Ok(value @ serde_json::Value::Object(_)) => Ok(DeepLink::WalletResult(value)),
    _ => Err(Rejection::InvalidData),
  }
}

/// `<scheme>://notification?id=<128-bit lower-case hex>`, nothing else.
fn parse_notification_click(url: &Url) -> Result<DeepLink, Rejection> {
  require_bare_path(url)?;
  if url.fragment().is_some() {
    return Err(Rejection::UnexpectedQuery);
  }
  let mut pairs = url.query_pairs();
  let id = match (pairs.next(), pairs.next()) {
    (Some((key, value)), None) if key == "id" => value.into_owned(),
    (None, _) => return Err(Rejection::MissingData),
    _ => return Err(Rejection::UnexpectedQuery),
  };
  if !crate::bridge::notifications::is_click_id(&id) {
    return Err(Rejection::InvalidData);
  }
  Ok(DeepLink::NotificationClick(id))
}

fn require_bare_path(url: &Url) -> Result<(), Rejection> {
  match url.path() {
    "" | "/" => Ok(()),
    _ => Err(Rejection::UnexpectedPath),
  }
}

/// The path part of `raw` as written: after `<scheme>://<host>`, up to `?`/`#`.
fn raw_path<'a>(raw: &'a str, prefix: &str) -> &'a str {
  let rest = raw.get(prefix.len()..).unwrap_or("");
  let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
  rest.find('/').map_or("", |slash| &rest[slash..])
}

fn check_raw_dot_segments(path: &str) -> Result<(), Rejection> {
  let dots = path
    .split('/')
    .map(|segment| percent_decode_str(segment).decode_utf8_lossy())
    .any(|segment| segment == "." || segment == "..");
  if dots {
    Err(Rejection::DotSegment)
  } else {
    Ok(())
  }
}

/// The Electron rules (connection-deep-link.ts) plus: no encoded `/` or `\`,
/// and a length cap.
fn check_navigate_path(path: &str) -> Result<(), Rejection> {
  if path.is_empty() {
    return Err(Rejection::PathEmpty);
  }
  if path.len() > MAX_PATH_LEN {
    return Err(Rejection::PathTooLong);
  }
  let lower = path.to_ascii_lowercase();
  if lower.contains("%2f") || lower.contains("%5c") {
    return Err(Rejection::EncodedSeparator);
  }
  let decoded = percent_decode_str(path)
    .decode_utf8()
    .map_err(|_| Rejection::InvalidEncoding)?;
  if !decoded.starts_with('/') {
    return Err(Rejection::PathNotAbsolute);
  }
  if decoded.starts_with("//") {
    return Err(Rejection::ProtocolRelative);
  }
  if decoded.contains('\\') {
    return Err(Rejection::Backslash);
  }
  if decoded.split('/').any(|s| s == "." || s == "..") {
    return Err(Rejection::DotSegment);
  }
  if decoded.chars().any(char::is_control) {
    return Err(Rejection::ControlCharacter);
  }
  // Nested encoding could reveal a separator or control character to a
  // later decoder.
  let bytes = decoded.as_bytes();
  let nested = bytes
    .windows(3)
    .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit());
  if nested {
    return Err(Rejection::NestedEncoding);
  }
  Ok(())
}

fn parse_navigation(path: &str, url: &Url) -> Result<DeepLink, Rejection> {
  // Both link forms can open the sharing page. Refuse legacy links before
  // queueing them, including links that also carry a share code.
  if percent_decode_str(path)
    .decode_utf8_lossy()
    .trim_end_matches('/')
    .eq_ignore_ascii_case(SHARE_CONNECTION_PATH)
    && url.query_pairs().any(|(key, _)| key == "token")
  {
    return Err(Rejection::UnexpectedQuery);
  }
  let mut out = path.to_string();
  if let Some(query) = url.query().filter(|q| !q.is_empty()) {
    out.push('?');
    out.push_str(query);
  }
  if let Some(fragment) = url.fragment().filter(|f| !f.is_empty()) {
    out.push('#');
    out.push_str(fragment);
  }
  Ok(DeepLink::Navigate(out))
}

/// A link can open a wallet connection. Deliver it only on the original launch.
#[cfg(all(target_os = "linux", feature = "auto-install"))]
pub(crate) fn restart_environment(mut env: tauri::Env) -> tauri::Env {
  env.args_os.retain(|arg| {
    !arg
      .to_str()
      .and_then(|s| s.split_once(':'))
      .is_some_and(|(scheme, _)| KNOWN_SCHEMES.iter().any(|s| scheme.eq_ignore_ascii_case(s)))
  });
  env
}

/// The link in a command line (`args[0]` is the executable): the first later
/// argument that starts with `<scheme>:` (any case). Used for cold start and
/// for the arguments a second instance forwards.
pub fn link_from_args<I, S>(args: I, scheme: &str) -> Option<String>
where
  I: IntoIterator<Item = S>,
  S: AsRef<std::ffi::OsStr>,
{
  let prefix = format!("{scheme}:");
  args.into_iter().skip(1).find_map(|arg| {
    let arg = arg.as_ref().to_str()?;
    let head = arg.get(..prefix.len())?;
    head.eq_ignore_ascii_case(&prefix).then(|| arg.to_string())
  })
}

/// Reads the app's scheme from the deep-link plugin config: exactly one
/// scheme, and one of [`KNOWN_SCHEMES`].
pub fn scheme_from_plugin_config(config: Option<&serde_json::Value>) -> Result<String, String> {
  let desktop = config
    .and_then(|c| c.get("desktop"))
    .ok_or("plugins.deep-link.desktop is missing from the Tauri config")?;
  let protocols: Vec<&serde_json::Value> = match desktop {
    serde_json::Value::Array(list) => list.iter().collect(),
    other => vec![other],
  };
  let schemes: Vec<&str> = protocols
    .iter()
    .filter_map(|p| p.get("schemes")?.as_array())
    .flatten()
    .filter_map(|s| s.as_str())
    .collect();
  match schemes.as_slice() {
    [one] if KNOWN_SCHEMES.contains(one) => Ok((*one).to_string()),
    [one] => Err(format!(
      "unknown deep-link scheme {one:?}; expected one of {KNOWN_SCHEMES:?}"
    )),
    _ => Err(format!(
      "expected exactly one deep-link scheme in plugins.deep-link.desktop.schemes, found {}",
      schemes.len()
    )),
  }
}

/// Links that arrived before `setup` (at most `MAX_PENDING`; raw, unparsed).
static EARLY: Mutex<Vec<(String, Source)>> = Mutex::new(Vec::new());

fn hold_early(raw: &str, source: Source) {
  let mut early = EARLY.lock().unwrap_or_else(|e| e.into_inner());
  if early.len() < MAX_PENDING && raw.len() <= MAX_URL_LEN {
    early.push((raw.to_owned(), source));
  }
}

fn take_early() -> Vec<(String, Source)> {
  std::mem::take(&mut *EARLY.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Links waiting for the page, and whether the page is ready for them.
#[derive(Debug, Default)]
pub struct LinkQueue {
  ready: bool,
  pending: VecDeque<DeepLink>,
}

impl LinkQueue {
  /// Accepts a link. Returns the links to deliver now (in order), or `Err`
  /// with the link when the queue is full.
  pub fn push(&mut self, link: DeepLink) -> Result<Vec<DeepLink>, DeepLink> {
    if self.ready && self.pending.is_empty() {
      return Ok(vec![link]);
    }
    if self.pending.len() >= MAX_PENDING {
      return Err(link);
    }
    self.pending.push_back(link);
    Ok(Vec::new())
  }

  /// The page is ready: returns every held link in arrival order.
  pub fn set_ready(&mut self) -> Vec<DeepLink> {
    self.ready = true;
    self.pending.drain(..).collect()
  }

  /// A new document started loading: hold links until it is ready.
  pub fn reset(&mut self) {
    self.ready = false;
  }

  pub fn is_ready(&self) -> bool {
    self.ready
  }

  pub fn len(&self) -> usize {
    self.pending.len()
  }

  pub fn is_empty(&self) -> bool {
    self.pending.is_empty()
  }
}

/// Managed state.
struct DeepLinks {
  scheme: String,
  queue: Mutex<LinkQueue>,
}

/// The scheme this build answers to (for `getInfo().scheme`).
pub fn scheme<R: Runtime>(app: &AppHandle<R>) -> String {
  match app.try_state::<DeepLinks>() {
    Some(state) => state.scheme.clone(),
    None => configured_scheme(app).unwrap_or_else(|_| LOCAL_SCHEME.to_string()),
  }
}

fn configured_scheme<R: Runtime>(app: &AppHandle<R>) -> Result<String, String> {
  scheme_from_plugin_config(app.config().plugins.0.get("deep-link"))
}

/// Where a link came from (for logs and focus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
  ColdStart,
  SecondInstance,
  OpenUrl,
}

/// The single-instance plugin for the app `identifier` (after any instance
/// suffix). Register it before every other plugin.
///
/// Linux: the plugin finds the running instance through the D-Bus name
/// `<id>.SingleInstance`, and by default `<id>` is the identifier. D-Bus names
/// may not have an element that starts with a digit, so `io.6529.desktop`
/// is refused and the app could not start; [`dbus_id`] gives it
/// `io._6529.desktop` instead. Windows and macOS do not use the id.
pub fn single_instance_plugin<R: Runtime>(identifier: &str) -> TauriPlugin<R> {
  let builder = tauri_plugin_single_instance::Builder::new().callback(
    |app: &AppHandle<R>, argv: Vec<String>, _cwd: String| {
      focus_main_window(app);
      if let Some(raw) = link_from_args(&argv, &scheme(app)) {
        receive(app, &raw, Source::SecondInstance);
      }
    },
  );
  let builder = if cfg!(target_os = "linux") {
    builder.dbus_id(dbus_id(identifier))
  } else {
    builder
  };
  builder.build()
}

/// A D-Bus name for the app `identifier`: `_` before every element that
/// starts with a digit, and `_` for any character D-Bus names do not allow
/// (`io.6529.desktop.dev` -> `io._6529.desktop.dev`). Production, dev and
/// instance identifiers stay distinct.
pub fn dbus_id(identifier: &str) -> String {
  identifier
    .split('.')
    .map(|element| {
      let clean: String = element
        .chars()
        .map(|c| {
          if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            c
          } else {
            '_'
          }
        })
        .collect();
      if clean.is_empty() || clean.starts_with(|c: char| c.is_ascii_digit()) {
        format!("_{clean}")
      } else {
        clean
      }
    })
    .collect::<Vec<_>>()
    .join(".")
}

/// Page-load hook: a new document in the main window closes the gate.
pub fn page_hooks_plugin<R: Runtime>() -> TauriPlugin<R> {
  tauri::plugin::Builder::new("desktop-deeplinks")
    .on_page_load(|webview, payload| {
      if payload.event() == PageLoadEvent::Started && webview.label() == crate::window::MAIN_LABEL {
        if let Some(state) = webview.app_handle().try_state::<DeepLinks>() {
          state
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset();
        }
      }
    })
    .build()
}

/// Registers single-instance and deep-link handling. Called first in setup,
/// before the main window exists.
pub fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  let scheme = configured_scheme(app)?;
  app.manage(DeepLinks {
    scheme: scheme.clone(),
    queue: Mutex::new(LinkQueue::default()),
  });
  register_scheme(app, &scheme);
  let early = take_early();
  if !early.is_empty() {
    crate::web_server::log_host(
      app,
      &format!(
        "deep links: {} link(s) arrived before start-up",
        early.len()
      ),
    );
  }
  for (raw, source) in early {
    receive(app, &raw, source);
  }

  if let Some(raw) = link_from_args(std::env::args_os(), &scheme) {
    receive(app, &raw, Source::ColdStart);
  }
  Ok(())
}

/// macOS: `RunEvent::Opened` (lib.rs). The deep-link plugin is not loaded
/// there, so opened URLs are never broadcast to page listeners; each goes
/// through `receive` (wallet links straight to the forwarder).
#[cfg_attr(not(any(target_os = "macos", target_os = "ios")), allow(dead_code))]
pub fn opened<R: Runtime>(app: &AppHandle<R>, urls: &[Url]) {
  focus_main_window(app);
  for url in urls {
    receive(app, url.as_str(), Source::OpenUrl);
  }
}

/// Windows and Linux: points the scheme at this executable for the current
/// user, unless it already does. Debug builds never register the production
/// scheme.
fn register_scheme<R: Runtime>(app: &AppHandle<R>, scheme: &str) {
  #[cfg(any(windows, target_os = "linux"))]
  {
    if std::env::var(ENV_REGISTER_SCHEME).as_deref() == Ok("0") {
      return;
    }
    if cfg!(debug_assertions) && scheme == PRODUCTION_SCHEME {
      crate::web_server::log_host(app, "deep links: debug build, not registering core6529");
      return;
    }
    // Linux: this crate writes the handler itself (`linux_handler`), on every
    // start (the AppImage moves with each download), off the start-up thread
    // (it runs `update-desktop-database` and `xdg-mime`).
    #[cfg(target_os = "linux")]
    {
      let (app, scheme) = (app.clone(), scheme.to_string());
      let _ = std::thread::Builder::new()
        .name("deep-link-register".into())
        .spawn(
          move || match linux_handler::register(&app, &scheme, false) {
            Ok(()) => crate::web_server::log_host(
              &app,
              &format!("deep links: {scheme}:// points at this build"),
            ),
            Err(err) => crate::web_server::log_host(
              &app,
              &format!("deep links: could not register {scheme}://: {err}"),
            ),
          },
        );
    }
    #[cfg(windows)]
    {
      use tauri_plugin_deep_link::DeepLinkExt;
      let deep_link = app.deep_link();
      if deep_link.is_registered(scheme).unwrap_or(false) {
        return;
      }
      match deep_link.register(scheme) {
        Ok(()) => crate::web_server::log_host(app, &format!("deep links: registered {scheme}://")),
        Err(err) => crate::web_server::log_host(
          app,
          &format!("deep links: could not register {scheme}://: {err}"),
        ),
      }
    }
  }
  #[cfg(not(any(windows, target_os = "linux")))]
  let _ = (app, scheme);
}

/// The handler entry for `exec` and `scheme` (Desktop Entry format). The
/// path is quoted as the specification's Exec key asks: inside the double
/// quotes, `"`, backquote, `$` and backslash take a backslash, `%` is
/// doubled. The value's own string escape (a backslash is written `\\`)
/// applies on top, so on disk `"` is `\\"`, backquote `` \\` ``, `$` is
/// `\\$` and a backslash is four of them. Control characters become spaces.
/// Pure.
pub fn handler_desktop_entry(name: &str, exec: &str, scheme: &str) -> String {
  let mut quoted = String::with_capacity(exec.len() + 2);
  for c in exec.chars() {
    match c {
      // Exec quoting (one backslash) under the string escape (doubled).
      '"' | '`' | '$' => {
        quoted.push_str("\\\\");
        quoted.push(c);
      }
      '\\' => quoted.push_str("\\\\\\\\"),
      '%' => quoted.push_str("%%"),
      c if c.is_control() => quoted.push(' '),
      _ => quoted.push(c),
    }
  }
  // Name is a plain string value: a backslash is written `\\`.
  let name: String = name
    .chars()
    .filter(|c| !c.is_control())
    .flat_map(|c| if c == '\\' { vec!['\\', '\\'] } else { vec![c] })
    .collect();
  format!(
    "[Desktop Entry]\nType=Application\nName={name}\nExec=\"{quoted}\" %u\nTerminal=false\nMimeType=x-scheme-handler/{scheme};\nNoDisplay=true\n"
  )
}

/// Linux: the scheme's handler, written by this crate rather than the
/// deep-link plugin, so that
/// - each identity has its own file, `<identifier>-handler.desktop` (dev,
///   debug and production builds never rewrite each other's);
/// - its `Exec=` is the AppImage (`APPIMAGE`, trusted only when this program
///   lies under `APPDIR`), else this program, rewritten
///   only when it changed;
/// - `update-desktop-database` and `xdg-mime` run without the AppImage's
///   environment (bridge::external::host_command).
#[cfg(target_os = "linux")]
mod linux_handler {
  use std::io::{self, Read};
  use std::os::fd::OwnedFd;
  use std::os::unix::net::UnixStream;
  use std::os::unix::process::CommandExt;
  use std::process::Command;
  use std::sync::Mutex;
  use std::time::{Duration, Instant};

  use tauri::{AppHandle, Manager, Runtime};

  use crate::bridge::external::host_command;

  static REGISTRATION: Mutex<()> = Mutex::new(());

  // Share one budget across the query, renewal and confirmation. A stalled
  // helper must release the registration lock before the next wallet request.
  fn run(cmd: &mut Command, deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
      return Err(io::ErrorKind::TimedOut.into());
    }
    let mut child = cmd.process_group(0).spawn()?;
    let err = loop {
      match child.try_wait() {
        Ok(Some(status)) if status.success() => return Ok(()),
        Ok(Some(status)) => return Err(io::Error::other(format!("exited with {status}"))),
        Ok(None) => {
          let left = deadline.saturating_duration_since(Instant::now());
          if left.is_zero() {
            break io::ErrorKind::TimedOut.into();
          }
          std::thread::sleep(left.min(Duration::from_millis(20)));
        }
        Err(e) => break e,
      }
    };
    // SAFETY: this child leads a private process group and has not been reaped.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    let _ = child.kill();
    let _ = child.wait();
    Err(err)
  }

  fn query(cmd: &mut Command, deadline: Instant) -> io::Result<Vec<u8>> {
    // Read only the short selection after the command exits. A descendant
    // holding stdout open cannot keep registration waiting for EOF.
    let (read, write) = UnixStream::pair()?;
    read.set_nonblocking(true)?;
    let result = run(cmd.stdout(OwnedFd::from(write)), deadline);
    cmd.stdout(std::process::Stdio::null());
    result?;
    let mut bytes = Vec::new();
    read.take(1024).read_to_end(&mut bytes)?;
    Ok(bytes)
  }

  fn selected(file: &str, stdout: &[u8]) -> bool {
    stdout.strip_suffix(b"\n").unwrap_or(stdout) == file.as_bytes()
  }

  fn ensure_owner(
    can_register: bool,
    owns: impl Fn() -> bool,
    renew: impl FnOnce() -> Result<(), String>,
  ) -> Result<(), String> {
    if owns() {
      return Ok(());
    }
    if can_register {
      renew()?;
      if owns() {
        return Ok(());
      }
    }
    Err("could not confirm the wallet return handler".into())
  }

  pub(super) fn register<R: Runtime>(
    app: &AppHandle<R>,
    scheme: &str,
    for_wallet: bool,
  ) -> Result<(), String> {
    // Startup and wallet requests share the same temporary file. A busy
    // registration cannot confirm ownership for this request.
    let _guard = REGISTRATION
      .try_lock()
      .map_err(|_| "scheme registration unavailable")?;
    let deadline = Instant::now() + Duration::from_secs(4);
    // The AppImage, only when this program runs from it (an inherited
    // APPIMAGE would point links at another program); else this program.
    let exec = match crate::bridge::external::this_appimage().and_then(|(_, img)| img) {
      Some(appimage) => std::path::PathBuf::from(appimage),
      None => std::env::current_exe().map_err(|e| format!("this program's path: {e}"))?,
    };
    let exec = exec
      .to_str()
      .ok_or("this program's path is not UTF-8")?
      .to_owned();
    let dir = app
      .path()
      .data_dir()
      .map_err(|e| format!("no data folder: {e}"))?
      .join("applications");
    let file = format!("{}-handler.desktop", app.config().identifier);
    let name = app
      .config()
      .product_name
      .clone()
      .unwrap_or_else(|| "6529 Desktop".into());
    let entry = super::handler_desktop_entry(&name, &exec, scheme);
    let path = dir.join(&file);
    let mime = format!("x-scheme-handler/{scheme}");
    let renew = || install(&dir, &file, &mime, &entry, deadline);
    if !for_wallet {
      return renew();
    }
    let can_register = std::env::var(super::ENV_REGISTER_SCHEME).as_deref() != Ok("0")
      && !(cfg!(debug_assertions) && scheme == super::PRODUCTION_SCHEME);
    let owns = || {
      query(
        host_command("xdg-mime").args(["query", "default", mime.as_str()]),
        deadline,
      )
      .is_ok_and(|out| selected(&file, &out))
        && std::fs::read_to_string(&path).ok().as_deref() == Some(entry.as_str())
    };
    ensure_owner(can_register, owns, renew)
  }

  fn install(
    dir: &std::path::Path,
    file: &str,
    mime: &str,
    entry: &str,
    deadline: Instant,
  ) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(file);
    if std::fs::read_to_string(&path).ok().as_deref() != Some(entry) {
      let tmp = dir.join(format!(".{file}.tmp"));
      std::fs::write(&tmp, entry).map_err(|e| format!("{}: {e}", tmp.display()))?;
      std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    // The MIME cache is an optimisation: a missing or failing tool is not
    // an error (the handler file and `xdg-mime` are what count).
    let cache_deadline = deadline.min(Instant::now() + Duration::from_secs(1));
    let _ = run(
      host_command("update-desktop-database").arg(dir),
      cache_deadline,
    );
    run(
      host_command("xdg-mime").args(["default", file, mime]),
      deadline,
    )
    .map_err(|e| format!("xdg-mime: {e}"))
  }

  #[cfg(test)]
  mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn registration_expires_and_the_next_request_can_query_again() {
      let deadline = Instant::now() + Duration::from_millis(150);
      {
        let _guard = REGISTRATION.try_lock().unwrap();
        let stalled = query(host_command("sleep").arg("15"), deadline);
        assert_eq!(stalled.unwrap_err().kind(), io::ErrorKind::TimedOut);
        let expired = run(&mut host_command("true"), deadline);
        assert_eq!(expired.unwrap_err().kind(), io::ErrorKind::TimedOut);
      }
      let _guard = REGISTRATION.try_lock().unwrap();
      let ready = query(
        host_command("printf").arg("desktop-handler.desktop\n"),
        Instant::now() + Duration::from_secs(3),
      );
      assert!(selected("desktop-handler.desktop", &ready.unwrap()));
    }

    #[test]
    fn wallet_return_requires_one_exact_desktop_id() {
      let id = "desktop-handler.desktop";
      assert!(selected(id, b"desktop-handler.desktop\n"));
      assert!(selected(id, id.as_bytes()));
      assert!(!selected(id, b""));
      assert!(!selected(id, b"other.desktop\n"));
      assert!(!selected(id, b"desktop-handler.desktop\nother.desktop\n"));
    }

    #[test]
    fn wallet_return_rechecks_each_time_and_confirms_the_renewal() {
      let owner = Cell::new(true);
      let owns = || owner.get();
      assert!(ensure_owner(true, owns, || panic!("already registered")).is_ok());
      owner.set(false);
      assert!(ensure_owner(true, owns, || Ok(())).is_err());
      let renew = || {
        owner.set(true);
        Ok(())
      };
      assert!(ensure_owner(true, owns, renew).is_ok());
    }

    #[test]
    fn wallet_return_preserves_registration_opt_out_and_stops_on_error() {
      assert!(ensure_owner(false, || true, || panic!("disabled")).is_ok());
      assert!(ensure_owner(false, || false, || panic!("disabled")).is_err());
      assert!(ensure_owner(true, || false, || Err("unavailable".into())).is_err());
    }
  }
}

/// Linux desktop tools may stall. Only this caller can open a browser, and
/// it needs a positive answer for this launch before the timeout.
#[cfg(target_os = "linux")]
pub(crate) fn wallet_return_ready<R: Runtime>(app: &AppHandle<R>) -> bool {
  let (send, receive) = std::sync::mpsc::sync_channel(1);
  let app = app.clone();
  let worker = std::thread::Builder::new()
    .name("wallet-return-handler".into())
    .spawn(move || {
      let _ = send.send(linux_handler::register(&app, &scheme(&app), true).is_ok());
    });
  worker.is_ok()
    && receive
      .recv_timeout(std::time::Duration::from_secs(5))
      .unwrap_or(false)
}

/// Windows and Linux: registers this build's scheme again if another program
/// took it since start-up (an older 6529 Core registers `core6529://` each
/// time it starts). Notification clicks on Windows arrive through it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn ensure_registered<R: Runtime>(app: &AppHandle<R>) {
  register_scheme(app, &scheme(app));
}

/// Validates a raw link and queues or delivers it.
pub fn receive<R: Runtime>(app: &AppHandle<R>, raw: &str, source: Source) {
  let Some(state) = app.try_state::<DeepLinks>() else {
    // macOS delivers the link that launched the app (RunEvent::Opened)
    // before `setup` has run: hold it until then.
    hold_early(raw, source);
    return;
  };
  let link = match parse(raw, &state.scheme) {
    Ok(link) => link,
    Err(reason) => {
      crate::web_server::log_host(
        app,
        &format!("deep links: refused a link ({source:?}): {reason:?}"),
      );
      return;
    }
  };
  // wallet-forwarding: answers to the host's own requests are consumed by
  // the host, whatever the page's state, and never reach the page.
  if let DeepLink::WalletResult(data) = &link {
    crate::bridge::wallet::receive_return(app, data);
    return;
  }
  let label = link.log_label();
  // Deliver under the lock so links keep their order.
  let mut queue = state.queue.lock().unwrap_or_else(|e| e.into_inner());
  match queue.push(link) {
    Ok(now) if now.is_empty() => {
      crate::web_server::log_host(app, &format!("deep links: queued {label} ({source:?})"))
    }
    Ok(now) => deliver(app, now),
    Err(_) => crate::web_server::log_host(
      app,
      &format!("deep links: queue full, dropped {label} ({source:?})"),
    ),
  }
}

fn is_navigation_target(target: &str, port: u16) -> bool {
  let path = target.split(['?', '#']).next().unwrap_or_default();
  check_navigate_path(path).is_ok()
    && crate::window::app_origin_url(port)
      .join(target)
      .is_ok_and(|url| crate::window::is_app_url(&url, port) && url.path() == path)
}

fn deliver<R: Runtime>(app: &AppHandle<R>, links: Vec<DeepLink>) {
  let target = EventTarget::webview_window(crate::window::MAIN_LABEL);
  for link in links {
    let label = link.log_label();
    let sent = match link {
      DeepLink::WalletConnection(data) => {
        app.emit_to(target.clone(), EVENT_WALLET_CONNECTION, data)
      }
      DeepLink::Navigate(path) => {
        if !is_navigation_target(&path, crate::web_server::port(app)) {
          continue;
        }
        app.emit_to(target.clone(), EVENT_NAVIGATE, path)
      }
      DeepLink::NotificationClick(id) => app.emit_to(
        target.clone(),
        crate::bridge::notifications::NAVIGATE_EVENT,
        crate::bridge::notifications::click_payload(app, &id),
      ),
      // Handled in `receive`; never emitted to the page.
      DeepLink::WalletResult(_) => continue,
    };
    match sent {
      Ok(()) => crate::web_server::log_host(app, &format!("deep links: delivered {label}")),
      Err(err) => crate::web_server::log_host(
        app,
        &format!("deep links: could not deliver {label}: {err}"),
      ),
    }
  }
}

fn focus_main_window<R: Runtime>(app: &AppHandle<R>) {
  if let Some(window) = crate::main_window(app) {
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
  }
}

/// `window.api.navigationReady()`: the page listens for deep links now, so
/// release the queue. Only the main window's document at the app origin.
#[tauri::command]
pub fn deeplink_navigation_ready(app: AppHandle, webview: tauri::Webview) -> Result<(), String> {
  if webview.label() != crate::window::MAIN_LABEL {
    return Err("not available to this window".into());
  }
  // The tracked top-level URL, never `webview.url()` (see window::TopUrl).
  if !crate::window::main_window_at_app(&app) {
    return Err("not available to this page".into());
  }
  let state = app.state::<DeepLinks>();
  let mut queue = state.queue.lock().unwrap_or_else(|e| e.into_inner());
  crate::bridge::updater::page_signal(&app, crate::bridge::updater::PageSignal::Interactive);
  let held = queue.set_ready();
  deliver(&app, held);
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  const S: &str = LOCAL_SCHEME;

  fn nav(raw: &str) -> Result<String, Rejection> {
    match parse(raw, S)? {
      DeepLink::Navigate(path) => Ok(path),
      other => panic!("expected navigate, got {other:?}"),
    }
  }

  fn rej(raw: &str) -> Rejection {
    parse(raw, S).expect_err(raw)
  }

  /// The D-Bus specification's rules for a well-known bus name.
  fn valid_bus_name(name: &str) -> bool {
    let elements: Vec<&str> = name.split('.').collect();
    name.len() <= 255
      && elements.len() >= 2
      && elements.iter().all(|e| {
        !e.is_empty()
          && !e.starts_with(|c: char| c.is_ascii_digit())
          && e
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
      })
  }

  #[test]
  fn linux_handler_entry_quotes_the_path() {
    let entry = handler_desktop_entry(
      "6529 Desktop",
      "/home/a b/6529-Desktop_0.1.0_linux-x86_64.AppImage",
      "core6529",
    );
    assert_eq!(
      entry,
      "[Desktop Entry]\nType=Application\nName=6529 Desktop\nExec=\"/home/a b/6529-Desktop_0.1.0_linux-x86_64.AppImage\" %u\nTerminal=false\nMimeType=x-scheme-handler/core6529;\nNoDisplay=true\n"
    );
    // Each reserved character: two backslashes before `"`, backquote and
    // `$`, four for a backslash (Exec quoting under the string escape).
    for (path, on_disk) in [
      (r#"/t/a"b"#, r#"Exec="/t/a\\"b" %u"#),
      ("/t/a`b", r#"Exec="/t/a\\`b" %u"#),
      ("/t/a$b", r#"Exec="/t/a\\$b" %u"#),
      (r"/t/a\b", r#"Exec="/t/a\\\\b" %u"#),
      ("/t/100%", r#"Exec="/t/100%%" %u"#),
    ] {
      let entry = handler_desktop_entry("6529 Desktop", path, "core6529");
      assert!(entry.contains(&format!("\n{on_disk}\n")), "{path}: {entry}");
    }
    let odd = handler_desktop_entry("n\nX=1\\", "/t/x\n", "localcore6529");
    assert!(odd.contains("Exec=\"/t/x \" %u\n"), "{odd}");
    assert!(odd.contains("Name=nX=1\\\\\n"), "{odd}");
    assert_eq!(odd.lines().count(), 7);
  }

  #[test]
  fn single_instance_dbus_names_are_valid_and_distinct() {
    // What the plugin asked for before: refused by D-Bus (an element starts
    // with a digit), so the app could not start on Linux.
    assert!(!valid_bus_name("io.6529.desktop.SingleInstance"));
    let ids: Vec<String> = [
      "io.6529.desktop",
      "io.6529.desktop.dev",
      "io.6529.desktop.dev.1st-run",
      "io.6529.desktop.dev.parity",
    ]
    .iter()
    .map(|identifier| dbus_id(identifier))
    .collect();
    assert_eq!(ids[0], "io._6529.desktop");
    assert_eq!(ids[1], "io._6529.desktop.dev");
    assert_eq!(ids[2], "io._6529.desktop.dev._1st-run");
    for id in &ids {
      assert!(valid_bus_name(&format!("{id}.SingleInstance")), "{id}");
    }
    let mut unique = ids.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), ids.len(), "{ids:?}");
    // Characters D-Bus names do not allow, and empty elements.
    assert!(valid_bus_name(&format!(
      "{}.SingleInstance",
      dbus_id("a..b c")
    )));
    // The identifiers in the committed configs.
    for file in ["tauri.conf.json", "tauri.production.conf.json"] {
      let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
      let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
      let id = dbus_id(config["identifier"].as_str().unwrap());
      assert!(valid_bus_name(&format!("{id}.SingleInstance")), "{file}");
    }
  }

  #[test]
  fn delivery_accepts_only_app_paths() {
    for port in [6529, 49152] {
      for link in [
        "localcore6529://navigate/",
        "localcore6529://navigate/waves/abc?drop=1#top",
        "localcore6529://navigate/caf%C3%A9?tab=a%2Fb",
        "localcore6529://share-connection?code=sample#next",
      ] {
        assert!(is_navigation_target(&nav(link).unwrap(), port), "{link}");
      }
      for target in ["", "network", "https://6529.io/network", "//example.org/"] {
        assert!(!is_navigation_target(target, port), "{target}");
      }
    }
  }

  #[test]
  fn navigate_valid_forms() {
    let cases = [
      ("localcore6529://navigate/", "/"),
      ("localcore6529://navigate/network", "/network"),
      ("localcore6529://navigate/some/path", "/some/path"),
      ("localcore6529://navigate/waves/abc?drop=1#top", "/waves/abc?drop=1#top"),
      ("LocalCore6529://navigate/network", "/network"),
      ("localcore6529://navigate/the-memes/1?a=b&c=%20d", "/the-memes/1?a=b&c=%20d"),
      ("localcore6529://navigate/caf%C3%A9", "/caf%C3%A9"),
      ("localcore6529://navigate/x?", "/x"),
      ("localcore6529://navigate/x#", "/x"),
      (
        "localcore6529://navigate/accept-connection-sharing?connection_share_code=abc&address=0x1#device_setup_key=s3cret",
        "/accept-connection-sharing?connection_share_code=abc&address=0x1#device_setup_key=s3cret",
      ),
    ];
    for (raw, want) in cases {
      assert_eq!(nav(raw).as_deref(), Ok(want), "{raw}");
    }
  }

  #[test]
  fn share_connection_keeps_query_and_fragment() {
    assert_eq!(
      nav("localcore6529://share-connection?code=suite-test").as_deref(),
      Ok("/accept-connection-sharing?code=suite-test")
    );
    assert_eq!(
      nav(
        "localcore6529://share-connection/?connection_share_code=a&address=0xab#device_setup_key=k"
      )
      .as_deref(),
      Ok("/accept-connection-sharing?connection_share_code=a&address=0xab#device_setup_key=k")
    );
    assert_eq!(
      nav("localcore6529://share-connection").as_deref(),
      Ok("/accept-connection-sharing")
    );
    assert_eq!(
      rej("localcore6529://share-connection/evil"),
      Rejection::UnexpectedPath
    );
  }

  #[test]
  fn share_connection_refuses_legacy_query_before_navigation() {
    for raw in [
      "localcore6529://share-connection?token",
      "localcore6529://navigate/accept-connection-sharing?token",
      "localcore6529://navigate/accept-connection-sharing/?connection_share_code=a&token",
    ] {
      assert_eq!(rej(raw), Rejection::UnexpectedQuery);
    }
    assert_eq!(
      nav("localcore6529://navigate/collection?token=42").as_deref(),
      Ok("/collection?token=42")
    );
  }

  fn connector_request() -> serde_json::Value {
    json!({
      "requestId": "ab-_".repeat(8),
      "data": {
        "kind": "desktop-sign-in",
        "address": format!("0x{}", "aB".repeat(20)),
        "server_signature": "example+/=_.:-",
        "client_signature": "0xaB",
      }
    })
  }

  fn connector_link(payload: &serde_json::Value) -> String {
    format!(
      "localcore6529://connector?data={}",
      percent_encoding::utf8_percent_encode(
        &payload.to_string(),
        percent_encoding::NON_ALPHANUMERIC
      )
    )
  }

  #[test]
  fn connector_payload() {
    let payload = connector_request();
    let raw = connector_link(&payload);
    assert_eq!(
      parse(&raw, S),
      Ok(DeepLink::WalletConnection(payload.clone()))
    );
    let with_slash = raw.replacen("connector?", "connector/?", 1);
    assert_eq!(
      parse(&with_slash, S),
      Ok(DeepLink::WalletConnection(payload))
    );

    assert_eq!(rej("localcore6529://connector"), Rejection::MissingData);
    assert_eq!(
      rej("localcore6529://connector?x=1"),
      Rejection::UnexpectedQuery
    );
    assert_eq!(
      rej("localcore6529://connector?data=nope"),
      Rejection::InvalidData
    );
    assert_eq!(
      rej("localcore6529://connector?data=%5B1%5D"),
      Rejection::InvalidData
    );
    assert_eq!(
      rej("localcore6529://connector?data=42"),
      Rejection::InvalidData
    );
    assert_eq!(
      rej("localcore6529://connector/x?data=%7B%7D"),
      Rejection::UnexpectedPath
    );
    for extra in ["&data=x", "&other=1", "#fragment"] {
      assert_eq!(rej(&format!("{raw}{extra}")), Rejection::UnexpectedQuery);
    }
  }

  #[test]
  fn connector_checks_the_sign_in_reply_before_queueing() {
    let mut payload = connector_request();
    for len in [22, 64] {
      payload["requestId"] = json!("a".repeat(len));
      assert_eq!(
        parse(&connector_link(&payload), S),
        Ok(DeepLink::WalletConnection(payload.clone()))
      );
    }
    for id in ["a".repeat(21), "a".repeat(65), "?".repeat(32)] {
      payload["requestId"] = json!(id);
      assert_eq!(rej(&connector_link(&payload)), Rejection::InvalidData);
    }
    for (field, value) in [
      ("kind", "other"),
      ("address", "0x12"),
      ("server_signature", ""),
      ("client_signature", "0x"),
    ] {
      let mut payload = connector_request();
      payload["data"][field] = json!(value);
      assert_eq!(rej(&connector_link(&payload)), Rejection::InvalidData);
    }
    let mut payload = connector_request();
    payload["extra"] = json!(true);
    assert_eq!(rej(&connector_link(&payload)), Rejection::InvalidData);
    assert_eq!(rej(&connector_link(&json!({}))), Rejection::InvalidData);
  }

  #[test]
  fn rejection_classes() {
    let long_path = format!("localcore6529://navigate/{}", "a".repeat(MAX_PATH_LEN));
    let too_long = format!("localcore6529://navigate/x?{}", "a".repeat(MAX_URL_LEN));
    let cases: Vec<(String, Rejection)> = vec![
      (too_long, Rejection::TooLong),
      (long_path, Rejection::PathTooLong),
      (
        "localcore6529://navigate/a\tb".into(),
        Rejection::ControlCharacter,
      ),
      (
        "localcore6529://navigate/a\nb".into(),
        Rejection::ControlCharacter,
      ),
      (
        "localcore6529://navigate/a\u{0}".into(),
        Rejection::ControlCharacter,
      ),
      (
        "localcore6529://navigate/a\u{7f}".into(),
        Rejection::ControlCharacter,
      ),
      (
        "localcore6529://navigate/a\u{85}".into(),
        Rejection::ControlCharacter,
      ),
      (
        "\u{1}localcore6529://navigate/a".into(),
        Rejection::ControlCharacter,
      ),
      ("localcore6529://navigate/a b".into(), Rejection::Whitespace),
      (" localcore6529://navigate/a".into(), Rejection::Whitespace),
      (
        "localcore6529://navigate/a\u{3000}b".into(),
        Rejection::Whitespace,
      ),
      ("localcore6529://navigate/a\\b".into(), Rejection::Backslash),
      (
        "localcore6529://navigate\\\\evil.example".into(),
        Rejection::Backslash,
      ),
      ("core6529://navigate/a".into(), Rejection::WrongScheme),
      ("https://navigate/a".into(), Rejection::WrongScheme),
      ("localcore6529:navigate/a".into(), Rejection::WrongScheme),
      ("localcore6529:/navigate/a".into(), Rejection::WrongScheme),
      ("localcore65299://navigate/a".into(), Rejection::WrongScheme),
      ("localcore".into(), Rejection::WrongScheme),
      ("".into(), Rejection::WrongScheme),
      (
        "localcore6529://user@navigate/a".into(),
        Rejection::Credentials,
      ),
      (
        "localcore6529://user:pw@navigate/a".into(),
        Rejection::Credentials,
      ),
      ("localcore6529://navigate:80/a".into(), Rejection::Port),
      (
        "localcore6529://evil.example/a".into(),
        Rejection::UnknownHost,
      ),
      ("localcore6529://NAVIGATE/a".into(), Rejection::UnknownHost),
      ("localcore6529:///navigate/a".into(), Rejection::UnknownHost),
      (
        "localcore6529://navigate.evil/a".into(),
        Rejection::UnknownHost,
      ),
      (
        "localcore6529://navigate%2F/a".into(),
        Rejection::UnknownHost,
      ),
      ("localcore6529://navigate".into(), Rejection::PathEmpty),
      ("localcore6529://navigate?x=1".into(), Rejection::PathEmpty),
      (
        "localcore6529://navigate//evil.example/".into(),
        Rejection::ProtocolRelative,
      ),
      (
        "localcore6529://navigate//evil.example".into(),
        Rejection::ProtocolRelative,
      ),
      (
        "localcore6529://navigate/%2Fevil.example".into(),
        Rejection::EncodedSeparator,
      ),
      (
        "localcore6529://navigate/%2fevil.example".into(),
        Rejection::EncodedSeparator,
      ),
      (
        "localcore6529://navigate/a%2Fb".into(),
        Rejection::EncodedSeparator,
      ),
      (
        "localcore6529://navigate/%5Cevil.example".into(),
        Rejection::EncodedSeparator,
      ),
      (
        "localcore6529://navigate/a/../b".into(),
        Rejection::DotSegment,
      ),
      (
        "localcore6529://navigate/../b".into(),
        Rejection::DotSegment,
      ),
      ("localcore6529://navigate/./b".into(), Rejection::DotSegment),
      (
        "localcore6529://navigate/a/..".into(),
        Rejection::DotSegment,
      ),
      (
        "localcore6529://navigate/%2e%2e/b".into(),
        Rejection::DotSegment,
      ),
      (
        "localcore6529://navigate/%2E/b".into(),
        Rejection::DotSegment,
      ),
      (
        "localcore6529://navigate/.%2e/b".into(),
        Rejection::DotSegment,
      ),
      (
        "localcore6529://navigate/%FF".into(),
        Rejection::InvalidEncoding,
      ),
      (
        "localcore6529://navigate/%C3".into(),
        Rejection::InvalidEncoding,
      ),
      (
        "localcore6529://navigate/a%00b".into(),
        Rejection::ControlCharacter,
      ),
      (
        "localcore6529://navigate/a%0Ab".into(),
        Rejection::ControlCharacter,
      ),
      (
        "localcore6529://navigate/a%7Fb".into(),
        Rejection::ControlCharacter,
      ),
      (
        "localcore6529://navigate/%252F".into(),
        Rejection::NestedEncoding,
      ),
      (
        "localcore6529://navigate/%2541".into(),
        Rejection::NestedEncoding,
      ),
      (
        "localcore6529://navigate/%255c".into(),
        Rejection::NestedEncoding,
      ),
      ("localcore6529://other/a".into(), Rejection::UnknownHost),
      ("localcore6529://".into(), Rejection::UnknownHost),
      ("localcore6529://[bad/x".into(), Rejection::NotAUrl),
    ];
    for (raw, want) in cases {
      assert_eq!(parse(&raw, S), Err(want), "{raw:?}");
    }
  }

  /// Fuzz-ish: every accepted navigate target is a same-origin path that the
  /// page's own check (titlebar-navigation.ts) and a URL resolver keep on
  /// the app origin.
  #[test]
  fn accepted_targets_stay_on_origin() {
    let fragments = [
      "",
      "/",
      "//",
      "a",
      "%2f",
      "%2F",
      "%5c",
      "\\",
      "..",
      ".",
      "%2e",
      "%2E%2e",
      "%25",
      "%252f",
      "?",
      "#",
      "@",
      ":",
      "evil.example",
      "http:",
      "javascript:",
      "%00",
      "%0d",
      "%C3%A9",
      "é",
      "~",
      "%40",
      ";",
      "%3F",
      "%23",
      "&",
      "=",
      "+",
      " ",
      "\t",
      "%",
    ];
    let origin = Url::parse("http://localhost:6529/").unwrap();
    let mut accepted = 0;
    for a in fragments {
      for b in fragments {
        for c in fragments {
          let raw = format!("localcore6529://navigate/{a}{b}/{c}");
          if let Ok(DeepLink::Navigate(target)) = parse(&raw, S) {
            accepted += 1;
            assert!(
              target.starts_with('/') && !target.starts_with("//"),
              "{raw} -> {target}"
            );
            assert!(!target.contains('\\'), "{raw} -> {target}");
            let resolved = origin.join(&target).unwrap();
            assert_eq!(resolved.origin(), origin.origin(), "{raw} -> {target}");
            let path_end = target.find(['?', '#']).unwrap_or(target.len());
            let decoded = percent_decode_str(&target[..path_end])
              .decode_utf8()
              .unwrap();
            assert!(!decoded.split('/').any(|s| s == "." || s == ".."), "{raw}");
            assert!(!decoded.chars().any(char::is_control), "{raw}");
          }
          // Also through the other hosts: never anything but the two forms.
          for host in ["share-connection", "connector", "Navigate", "x"] {
            let raw = format!("localcore6529://{host}/{a}{b}{c}");
            if let Ok(DeepLink::Navigate(target)) = parse(&raw, S) {
              assert!(target.starts_with(SHARE_CONNECTION_PATH), "{raw}");
            }
          }
        }
      }
    }
    assert!(accepted > 100, "only {accepted} accepted");
  }

  #[test]
  fn log_label_hides_query_fragment_and_payload() {
    let link = parse(
      "localcore6529://navigate/accept-connection-sharing?connection_share_code=c#device_setup_key=k",
      S,
    )
    .unwrap();
    assert_eq!(link.log_label(), "navigate /accept-connection-sharing");
    assert_eq!(
      DeepLink::WalletConnection(json!({"auth": "x"})).log_label(),
      "connector"
    );
  }

  #[test]
  fn notification_click_links() {
    let id = "0123456789abcdef0123456789abcdef";
    assert_eq!(
      parse(&format!("localcore6529://notification?id={id}"), S),
      Ok(DeepLink::NotificationClick(id.to_string()))
    );
    assert_eq!(
      parse(&format!("localcore6529://notification/?id={id}"), S),
      Ok(DeepLink::NotificationClick(id.to_string()))
    );
    assert_eq!(rej("localcore6529://notification"), Rejection::MissingData);
    for bad in [
      "localcore6529://notification?id=",
      // Counters and other predictable shapes (review findings 1 and 2).
      "localcore6529://notification?id=1",
      "localcore6529://notification?id=42",
      "localcore6529://notification?id=18446744073709551615",
      // Not exactly 32 lower-case hex digits.
      "localcore6529://notification?id=0123456789abcdef0123456789abcde",
      "localcore6529://notification?id=0123456789abcdef0123456789abcdef0",
      "localcore6529://notification?id=0123456789ABCDEF0123456789abcdef",
      "localcore6529://notification?id=0123456789abcdef0123456789abcdeg",
    ] {
      assert_eq!(rej(bad), Rejection::InvalidData, "{bad}");
    }
    assert_eq!(
      rej(&format!("localcore6529://notification?id={id}&id={id}")),
      Rejection::UnexpectedQuery
    );
    assert_eq!(
      rej("localcore6529://notification?x=1"),
      Rejection::UnexpectedQuery
    );
    assert_eq!(
      rej(&format!("localcore6529://notification?id={id}#f")),
      Rejection::UnexpectedQuery
    );
    assert_eq!(
      rej(&format!("localcore6529://notification/x?id={id}")),
      Rejection::UnexpectedPath
    );
    assert_eq!(
      DeepLink::NotificationClick(id.to_string()).log_label(),
      "notification"
    );
  }

  // wallet-forwarding: the `wallet` host (bridge/wallet). Forged, unknown,
  // expired and replayed results are the forwarder's tests (wallet/tests.rs);
  // these cover the link shape.
  #[test]
  fn wallet_result_links() {
    let enc = |s: &str| {
      percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
    };
    let result = json!({"v": 1, "id": "A".repeat(43), "ok": false, "code": "rejected"});
    let raw = format!("localcore6529://wallet?data={}", enc(&result.to_string()));
    assert_eq!(parse(&raw, S), Ok(DeepLink::WalletResult(result.clone())));
    let with_slash = raw.replacen("wallet?", "wallet/?", 1);
    assert_eq!(
      parse(&with_slash, S),
      Ok(DeepLink::WalletResult(result.clone()))
    );
    assert_eq!(DeepLink::WalletResult(result.clone()).log_label(), "wallet");

    assert_eq!(rej("localcore6529://wallet"), Rejection::MissingData);
    assert_eq!(rej("localcore6529://wallet?"), Rejection::MissingData);
    assert_eq!(
      rej("localcore6529://wallet?x=1"),
      Rejection::UnexpectedQuery
    );
    assert_eq!(
      rej(&format!("{raw}&data=%7B%7D")),
      Rejection::UnexpectedQuery
    );
    assert_eq!(rej(&format!("{raw}&x=1")), Rejection::UnexpectedQuery);
    assert_eq!(rej(&format!("{raw}#frag")), Rejection::UnexpectedQuery);
    assert_eq!(
      rej("localcore6529://wallet?data=nope"),
      Rejection::InvalidData
    );
    assert_eq!(
      rej("localcore6529://wallet?data=%5B1%5D"),
      Rejection::InvalidData
    );
    assert_eq!(
      rej("localcore6529://wallet/x?data=%7B%7D"),
      Rejection::UnexpectedPath
    );
    assert_eq!(
      rej("localcore6529://WALLET?data=%7B%7D"),
      Rejection::UnknownHost
    );
    assert_eq!(rej("core6529://wallet?data=%7B%7D"), Rejection::WrongScheme);
    let long = format!(
      "localcore6529://wallet?data={}",
      enc(&json!({"pad": "x".repeat(MAX_WALLET_LINK_LEN)}).to_string())
    );
    assert_eq!(rej(&long), Rejection::TooLong);
  }

  #[test]
  fn wallet_results_are_never_queued_for_the_page() {
    // `receive` hands them to the forwarder before the queue; `deliver`
    // skips them even if one ever reached it. The queue itself stays empty.
    let mut queue = LinkQueue::default();
    queue.set_ready();
    let delivered = queue.push(DeepLink::Navigate("/x".into())).unwrap();
    assert!(delivered
      .iter()
      .all(|l| !matches!(l, DeepLink::WalletResult(_))));
    let source = include_str!("deeplink.rs");
    let receive = &source[source.find("pub fn receive<").unwrap()..];
    let routed = receive
      .find("crate::bridge::wallet::receive_return")
      .unwrap();
    let queued = receive.find("queue.push(link)").unwrap();
    assert!(
      routed < queued,
      "wallet links must be routed before the queue"
    );
  }

  #[test]
  fn links_before_setup_are_held_and_bounded() {
    let _ = take_early();
    for i in 0..(MAX_PENDING + 4) {
      hold_early(&format!("localcore6529://navigate/{i}"), Source::OpenUrl);
    }
    hold_early(&"x".repeat(MAX_URL_LEN + 1), Source::OpenUrl);
    let held = take_early();
    assert_eq!(held.len(), MAX_PENDING);
    assert_eq!(held[0].0, "localcore6529://navigate/0");
    assert!(take_early().is_empty());
  }

  #[test]
  fn production_scheme_parses_its_own_links_only() {
    assert!(parse("core6529://navigate/a", PRODUCTION_SCHEME).is_ok());
    assert_eq!(
      parse("localcore6529://navigate/a", PRODUCTION_SCHEME),
      Err(Rejection::WrongScheme)
    );
  }

  #[cfg(all(target_os = "linux", feature = "auto-install"))]
  #[test]
  fn restart_does_not_redeliver_links() {
    let mut env = tauri::Env::default();
    env.args_os = [
      "desktop-6529",
      "core6529://navigate/x",
      "--flag",
      "LOCALCORE6529://connector?data=%7B%7D",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    let env = restart_environment(env);
    assert_eq!(env.args_os, ["desktop-6529", "--flag"]);
  }

  #[cfg(unix)]
  #[test]
  fn non_unicode_arguments_are_never_repaired_into_links() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let executable = OsString::from_vec(b"/tmp/.mount_6529 \xce/usr/bin/desktop-6529".to_vec());
    let bad_link = OsString::from_vec(b"localcore6529://navigate/\xff".to_vec());
    let link = "LOCALCORE6529://navigate/a?x=%2F";
    let args = [executable, bad_link, OsString::from(link)];
    assert_eq!(link_from_args(&args[..2], S), None);
    assert_eq!(link_from_args(&args, S).as_deref(), Some(link));
  }

  #[test]
  fn args_cold_start_and_second_instance() {
    // Cold start as launched by the OS: exe "<url>".
    assert_eq!(
      link_from_args(
        ["C:\\app\\desktop-6529.exe", "localcore6529://navigate/x"],
        S
      )
      .as_deref(),
      Some("localcore6529://navigate/x")
    );
    // Plain launch, no link.
    assert_eq!(link_from_args(["desktop-6529.exe"], S), None);
    assert_eq!(link_from_args(Vec::<String>::new(), S), None);
    // Second instance forwards argv: other flags around the link; first link wins.
    let argv = vec![
      "desktop-6529".to_string(),
      "--flag".to_string(),
      "LOCALCORE6529://navigate/a".to_string(),
      "localcore6529://navigate/b".to_string(),
    ];
    assert_eq!(
      link_from_args(&argv, S).as_deref(),
      Some("LOCALCORE6529://navigate/a")
    );
    // The executable path itself is never taken as a link.
    assert_eq!(link_from_args(["localcore6529://navigate/x"], S), None);
    // Other schemes and look-alikes are ignored.
    assert_eq!(link_from_args(["exe", "core6529://navigate/x"], S), None);
    assert_eq!(
      link_from_args(["exe", "xlocalcore6529://navigate/x"], S),
      None
    );
    // A malformed link with the scheme is picked (then refused by parse).
    let picked = link_from_args(["exe", "localcore6529:evil"], S).unwrap();
    assert_eq!(parse(&picked, S), Err(Rejection::WrongScheme));
    // Multi-byte arguments do not panic.
    assert_eq!(link_from_args(["exe", "é"], S), None);
  }

  #[test]
  fn queue_holds_until_ready_then_flushes_in_order() {
    let mut q = LinkQueue::default();
    let a = DeepLink::Navigate("/a".into());
    let b = DeepLink::WalletConnection(json!({"requestId": "1"}));
    let c = DeepLink::Navigate("/c".into());
    assert_eq!(q.push(a.clone()), Ok(vec![]));
    assert_eq!(q.push(b.clone()), Ok(vec![]));
    assert!(!q.is_ready());
    assert_eq!(q.len(), 2);
    assert_eq!(q.set_ready(), vec![a.clone(), b.clone()]);
    assert!(q.is_empty());
    // Ready: delivered at once.
    assert_eq!(q.push(c.clone()), Ok(vec![c.clone()]));
    // A new document: held again.
    q.reset();
    assert_eq!(q.push(a.clone()), Ok(vec![]));
    assert_eq!(q.set_ready(), vec![a]);
    // Ready twice does not duplicate.
    assert_eq!(q.set_ready(), vec![]);
  }

  #[test]
  fn queue_is_bounded() {
    let mut q = LinkQueue::default();
    for i in 0..MAX_PENDING {
      assert_eq!(q.push(DeepLink::Navigate(format!("/{i}"))), Ok(vec![]));
    }
    let extra = DeepLink::Navigate("/extra".into());
    assert_eq!(q.push(extra.clone()), Err(extra));
    let flushed = q.set_ready();
    assert_eq!(flushed.len(), MAX_PENDING);
    assert_eq!(flushed[0], DeepLink::Navigate("/0".into()));
  }

  #[test]
  fn scheme_config() {
    let cfg = |v: serde_json::Value| scheme_from_plugin_config(Some(&v));
    assert_eq!(
      cfg(json!({"desktop": {"schemes": ["localcore6529"]}})).as_deref(),
      Ok(S)
    );
    assert_eq!(
      cfg(json!({"desktop": [{"schemes": ["core6529"]}]})).as_deref(),
      Ok("core6529")
    );
    assert!(cfg(json!({"desktop": {"schemes": ["evil"]}})).is_err());
    assert!(cfg(json!({"desktop": {"schemes": ["core6529", "localcore6529"]}})).is_err());
    assert!(cfg(json!({"desktop": {"schemes": []}})).is_err());
    assert!(cfg(json!({})).is_err());
    assert!(scheme_from_plugin_config(None).is_err());
  }

  #[test]
  fn shipped_configs_use_the_expected_schemes() {
    let read = |name: &str| -> serde_json::Value {
      let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
      serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    let dev = read("tauri.conf.json");
    assert_eq!(
      scheme_from_plugin_config(dev["plugins"].get("deep-link")).as_deref(),
      Ok(LOCAL_SCHEME)
    );
    let prod = read("tauri.production.conf.json");
    assert_eq!(
      scheme_from_plugin_config(prod["plugins"].get("deep-link")).as_deref(),
      Ok(PRODUCTION_SCHEME)
    );
  }
}
