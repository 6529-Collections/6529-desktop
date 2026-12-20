// OWNER: bridge-auth
//
// Secret storage for window.nativeAuth: the OS credential store (Windows
// Credential Manager, macOS Keychain, Linux Secret Service over D-Bus: GNOME
// Keyring, KWallet, KeePassXC) through the `keyring` crate, behind a trait so
// tests use an in-memory store and never touch the real one.
//
// Error strings never contain secret values.

use std::collections::HashMap;
use std::sync::Mutex;

/// Credential-store service name for an app identifier.
///
/// The service is the identifier the app runs under (`app.config().identifier`):
/// `io.6529.desktop` for production builds, `io.6529.desktop.dev` for dev
/// builds, and `io.6529.desktop.dev.<name>` for a debug build started with
/// `DESKTOP_INSTANCE=<name>` (lib.rs appends the instance to the identifier
/// before the app starts). So dev, production and private instances never
/// read each other's refresh tokens or profile keys.
pub fn credential_service(identifier: &str) -> String {
  identifier.to_owned()
}

/// Electron's `NATIVE_AUTH_REFRESH_TOKEN_KEY_PREFIX`.
pub const REFRESH_TOKEN_PREFIX: &str = "6529-native-refresh-token:";

/// Account name of the probe `isAvailable` reads (never written).
const PROBE_ACCOUNT: &str = "6529-desktop-availability-probe";

pub trait SecretStore: Send + Sync {
  /// True when the store can hold secrets (Electron: `safeStorage.isEncryptionAvailable()`).
  fn available(&self) -> bool;
  fn get(&self, account: &str) -> Result<Option<String>, String>;
  fn set(&self, account: &str, value: &str) -> Result<(), String>;
  /// Deletes the entry. A missing entry is not an error.
  fn delete(&self, account: &str) -> Result<(), String>;
}

/// Refresh-token account, namespaced by API endpoint and address, keeping
/// Electron's key shape after the prefix: `desktop:<address>` for Desktop
/// sessions and `<address>` for native (mobile) ones.
pub fn refresh_token_account(
  backend: &str,
  address: &str,
  client_type: &str,
) -> Result<String, String> {
  let address = address.trim().to_lowercase();
  if address.is_empty() {
    return Err(super::contract::msg::INVALID_TOKEN_ADDRESS.to_owned());
  }
  Ok(if client_type == super::contract::DESKTOP {
    format!("{REFRESH_TOKEN_PREFIX}{backend}:desktop:{address}")
  } else {
    format!("{REFRESH_TOKEN_PREFIX}{backend}:{address}")
  })
}

/// Account holding the key that encrypts the saved profile list of one API
/// endpoint.
pub fn profile_key_account(backend: &str) -> String {
  format!("desktop-profile-key:v1:{backend}")
}

// ---------------------------------------------------------------------------
// OS credential store

/// The OS credential store, every entry under one service name
/// ([`credential_service`]).
pub struct KeyringStore {
  #[cfg_attr(
    not(any(windows, target_os = "macos", target_os = "linux")),
    allow(dead_code)
  )]
  service: String,
}

impl KeyringStore {
  pub fn new(service: String) -> Self {
    Self { service }
  }

  #[cfg(test)]
  pub fn service(&self) -> &str {
    &self.service
  }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
impl KeyringStore {
  fn entry(&self, account: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(&self.service, account).map_err(describe)
  }
}

/// Error text without secret material (`BadEncoding` would carry the bytes in
/// its Debug form; only fixed text is used for it).
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn describe(err: keyring::Error) -> String {
  match err {
    keyring::Error::NoStorageAccess(e) => format!("credential store is not accessible: {e}"),
    keyring::Error::PlatformFailure(e) => format!("credential store failure: {e}"),
    keyring::Error::BadEncoding(_) => "credential store entry is not valid text".to_owned(),
    keyring::Error::TooLong(field, limit) => {
      format!("credential store {field} is longer than {limit}")
    }
    keyring::Error::Invalid(field, reason) => {
      format!("credential store {field} is invalid: {reason}")
    }
    keyring::Error::Ambiguous(_) => "credential store entry is ambiguous".to_owned(),
    keyring::Error::NoEntry => "credential store entry is missing".to_owned(),
    _ => "credential store error".to_owned(),
  }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
impl SecretStore for KeyringStore {
  fn available(&self) -> bool {
    match self
      .entry(PROBE_ACCOUNT)
      .and_then(|e| match e.get_password() {
        Ok(_) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(describe(err)),
      }) {
      Ok(()) => true,
      Err(_) => false,
    }
  }

  fn get(&self, account: &str) -> Result<Option<String>, String> {
    match self.entry(account)?.get_password() {
      Ok(value) => Ok(Some(value)),
      Err(keyring::Error::NoEntry) => Ok(None),
      Err(err) => Err(describe(err)),
    }
  }

  fn set(&self, account: &str, value: &str) -> Result<(), String> {
    self.entry(account)?.set_password(value).map_err(describe)
  }

  fn delete(&self, account: &str) -> Result<(), String> {
    match self.entry(account)?.delete_credential() {
      Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
      Err(err) => Err(describe(err)),
    }
  }
}

/// Platforms without a supported credential store: nothing is stored and
/// `isAvailable` is false, so sign-in fails closed instead of keeping tokens
/// in memory or on disk. (A Linux session with no Secret Service running gets
/// the same answer from the keyring store above: its probe fails.)
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
impl SecretStore for KeyringStore {
  fn available(&self) -> bool {
    false
  }
  fn get(&self, _account: &str) -> Result<Option<String>, String> {
    Err(super::contract::msg::STORAGE_UNAVAILABLE.to_owned())
  }
  fn set(&self, _account: &str, _value: &str) -> Result<(), String> {
    Err(super::contract::msg::STORAGE_UNAVAILABLE.to_owned())
  }
  fn delete(&self, _account: &str) -> Result<(), String> {
    Err(super::contract::msg::STORAGE_UNAVAILABLE.to_owned())
  }
}

// ---------------------------------------------------------------------------
// In-memory store (tests, and `DESKTOP_AUTH_STORE=memory` in debug builds)

#[derive(Default)]
pub struct MemoryStore {
  entries: Mutex<HashMap<String, String>>,
  unavailable: std::sync::atomic::AtomicBool,
}

impl MemoryStore {
  pub fn new() -> Self {
    Self::default()
  }

  #[cfg(test)]
  /// Makes every operation fail, as an inaccessible keychain would.
  pub fn set_unavailable(&self, unavailable: bool) {
    self
      .unavailable
      .store(unavailable, std::sync::atomic::Ordering::SeqCst);
  }

  fn check(&self) -> Result<(), String> {
    if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) {
      Err("credential store is not accessible: test".to_owned())
    } else {
      Ok(())
    }
  }

  #[cfg(test)]
  /// Every stored account name (tests).
  pub fn accounts(&self) -> Vec<String> {
    let mut names: Vec<_> = self.entries.lock().unwrap().keys().cloned().collect();
    names.sort();
    names
  }
}

impl SecretStore for MemoryStore {
  fn available(&self) -> bool {
    self.check().is_ok()
  }
  fn get(&self, account: &str) -> Result<Option<String>, String> {
    self.check()?;
    Ok(
      self
        .entries
        .lock()
        .map_err(|_| "poisoned")?
        .get(account)
        .cloned(),
    )
  }
  fn set(&self, account: &str, value: &str) -> Result<(), String> {
    self.check()?;
    self
      .entries
      .lock()
      .map_err(|_| "poisoned")?
      .insert(account.to_owned(), value.to_owned());
    Ok(())
  }
  fn delete(&self, account: &str) -> Result<(), String> {
    self.check()?;
    self.entries.lock().map_err(|_| "poisoned")?.remove(account);
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn refresh_token_accounts_follow_electron_shape_per_backend() {
    let b = "https://api.6529.io";
    assert_eq!(
      refresh_token_account(b, " 0xAbC ", "desktop").unwrap(),
      "6529-native-refresh-token:https://api.6529.io:desktop:0xabc"
    );
    assert_eq!(
      refresh_token_account(b, "0xAbC", "native").unwrap(),
      "6529-native-refresh-token:https://api.6529.io:0xabc"
    );
    assert_ne!(
      refresh_token_account("http://127.0.0.1:1", "0xabc", "desktop").unwrap(),
      refresh_token_account(b, "0xabc", "desktop").unwrap()
    );
    assert_eq!(
      refresh_token_account(b, "  ", "desktop").unwrap_err(),
      "Invalid native auth refresh token address"
    );
  }

  #[test]
  fn memory_store_round_trip_and_unavailable() {
    let store = MemoryStore::new();
    assert!(store.available());
    assert_eq!(store.get("a").unwrap(), None);
    store.set("a", "1").unwrap();
    assert_eq!(store.get("a").unwrap().as_deref(), Some("1"));
    store.delete("a").unwrap();
    store.delete("a").unwrap();
    assert_eq!(store.get("a").unwrap(), None);
    store.set_unavailable(true);
    assert!(!store.available());
    assert!(store.get("a").is_err());
  }

  /// Opt-in real OS credential store round trip with a throwaway entry:
  /// `DESKTOP_AUTH_OS_STORE_TEST=1 cargo test os_store_round_trip`.
  #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
  #[test]
  fn os_store_round_trip() {
    if std::env::var_os("DESKTOP_AUTH_OS_STORE_TEST").is_none() {
      eprintln!("skipped: set DESKTOP_AUTH_OS_STORE_TEST=1 to run");
      return;
    }
    let pid = std::process::id();
    let store = KeyringStore::new(format!("io.6529.desktop.dev.os-store-test-{pid}"));
    let other = KeyringStore::new(format!("io.6529.desktop.dev.os-store-test-{pid}-other"));
    assert!(store.available());
    let account = format!("6529-desktop-test-entry:{pid}");
    let value = "throwaway-value-not-a-secret";
    store.delete(&account).unwrap();
    other.delete(&account).unwrap();
    assert_eq!(store.get(&account).unwrap(), None);
    store.set(&account, value).unwrap();
    assert_eq!(store.get(&account).unwrap().as_deref(), Some(value));
    // Same account name under another service (another build or instance):
    // a separate entry, invisible from here and vice versa.
    assert_eq!(other.get(&account).unwrap(), None);
    other.set(&account, "other-instance").unwrap();
    assert_eq!(store.get(&account).unwrap().as_deref(), Some(value));
    store.set(&account, "rotated").unwrap();
    assert_eq!(store.get(&account).unwrap().as_deref(), Some("rotated"));
    assert_eq!(
      other.get(&account).unwrap().as_deref(),
      Some("other-instance")
    );
    store.delete(&account).unwrap();
    other.delete(&account).unwrap();
    assert_eq!(store.get(&account).unwrap(), None);
    assert_eq!(other.get(&account).unwrap(), None);
  }

  /// Dev, production and private dev instances use different credential
  /// services, so they never share refresh tokens or profile keys.
  #[test]
  fn credential_service_follows_the_running_identifier() {
    fn identifier(file: &str) -> String {
      let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
      let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
      json["identifier"].as_str().unwrap().to_owned()
    }
    let dev = identifier("tauri.conf.json");
    let prod = identifier("tauri.production.conf.json");
    let instance = crate::instance_identifier(&dev, "parity").unwrap();
    let services = [
      credential_service(&dev),
      credential_service(&prod),
      credential_service(&instance),
    ];
    assert_eq!(services[0], "io.6529.desktop.dev");
    assert_eq!(services[1], "io.6529.desktop");
    assert_eq!(services[2], "io.6529.desktop.dev.parity");
    assert_ne!(services[0], services[1]);
    assert_ne!(services[0], services[2]);
    assert_ne!(services[1], services[2]);
    assert_eq!(
      KeyringStore::new(services[2].clone()).service(),
      services[2]
    );
  }
}
