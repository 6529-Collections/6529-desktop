// OWNER: bridge-auth
//
// Desktop profiles (up to five signed-in wallets), ported from the Electron
// app's shared/desktop-profile-state.ts and electron-src/desktop-profile-storage.ts.
//
// Storage: Electron encrypts the state with safeStorage (a key held by the OS
// keychain / DPAPI) and keeps the ciphertext in its JSON store. Here the state
// is encrypted with XChaCha20-Poly1305 under a random 256-bit key that lives
// in the OS credential store (one key per API endpoint), and the ciphertext is
// kept in `<app data>/desktop-profiles.json`, keyed by
// `desktop-profile-state:v1:<api endpoint>`. The state itself cannot live in
// the credential store: it carries up to five access tokens (up to 32768
// characters each) and Windows Credential Manager caps a secret at 2560 bytes.
// Refresh tokens are never part of this state.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::secrets::{profile_key_account, SecretStore};

pub const MAX_DESKTOP_PROFILES: usize = 5;
pub const PROFILE_FILE: &str = "desktop-profiles.json";

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopProfile {
  pub address: String,
  pub role: Option<String>,
  pub jwt: Option<String>,
  pub profile_id: Option<String>,
  pub profile_handle: Option<String>,
  pub auth_session_version: Option<String>,
  /// Always null: native refresh credentials never enter this snapshot.
  pub refresh_token: Option<()>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopProfileState {
  pub version: u8,
  pub accounts: Vec<DesktopProfile>,
  pub active_address: Option<String>,
}

impl DesktopProfileState {
  pub fn empty() -> Self {
    Self {
      version: 1,
      accounts: Vec::new(),
      active_address: None,
    }
  }

  pub fn to_value(&self) -> Value {
    serde_json::to_value(self).unwrap_or(Value::Null)
  }
}

fn is_profile_address(s: &str) -> bool {
  s.len() == 42 && s.starts_with("0x") && s[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// JavaScript `string.length` (UTF-16 code units).
fn js_len(s: &str) -> usize {
  s.encode_utf16().count()
}

fn nullable_string(value: Option<&Value>, limit: usize) -> Result<Option<String>, String> {
  match value {
    None | Some(Value::Null) => Ok(None),
    Some(Value::String(s)) if js_len(s) <= limit => Ok(Some(s.clone())),
    _ => Err("Invalid saved Desktop profile field".to_owned()),
  }
}

fn is_version_one(value: Option<&Value>) -> bool {
  value.and_then(Value::as_f64) == Some(1.0)
}

/// `parseDesktopProfileState`: copies only known fields, lower-cases
/// addresses, rejects duplicates, more than five profiles and an active
/// address outside the list.
pub fn parse_state(value: &Value) -> Result<DesktopProfileState, String> {
  let invalid = || "Invalid Desktop profile state".to_owned();
  let state = value.as_object().ok_or_else(invalid)?;
  let accounts = state.get("accounts").and_then(Value::as_array);
  let Some(raw_accounts) = accounts else {
    return Err(invalid());
  };
  if !is_version_one(state.get("version")) || raw_accounts.len() > MAX_DESKTOP_PROFILES {
    return Err(invalid());
  }
  let mut seen = HashSet::new();
  let mut accounts = Vec::with_capacity(raw_accounts.len());
  for raw in raw_accounts {
    let account = raw
      .as_object()
      .ok_or_else(|| "Invalid Desktop profile".to_owned())?;
    let address = match account.get("address").and_then(Value::as_str) {
      Some(a) if is_profile_address(a) => a.to_lowercase(),
      _ => return Err("Invalid Desktop profile address".to_owned()),
    };
    if !seen.insert(address.clone()) {
      return Err("Duplicate Desktop profile".to_owned());
    }
    accounts.push(DesktopProfile {
      address,
      role: nullable_string(account.get("role"), 200)?,
      jwt: nullable_string(account.get("jwt"), 32_768)?,
      profile_id: nullable_string(account.get("profileId"), 200)?,
      profile_handle: nullable_string(account.get("profileHandle"), 200)?,
      auth_session_version: (account.get("authSessionVersion").and_then(Value::as_str)
        == Some("v2"))
      .then(|| "v2".to_owned()),
      refresh_token: None,
    });
  }
  let active_address = nullable_string(state.get("activeAddress"), 42)?.map(|a| a.to_lowercase());
  if let Some(active) = &active_address {
    if !seen.contains(active) {
      return Err("Active Desktop profile is not in the saved list".to_owned());
    }
  }
  Ok(DesktopProfileState {
    version: 1,
    accounts,
    active_address,
  })
}

/// `retainSessions`: drops session-v2 profiles whose refresh token is gone.
pub fn retain_sessions(
  state: &DesktopProfileState,
  has_session: &dyn Fn(&str) -> bool,
) -> DesktopProfileState {
  let accounts: Vec<_> = state
    .accounts
    .iter()
    .filter(|a| a.auth_session_version.as_deref() != Some("v2") || has_session(&a.address))
    .cloned()
    .collect();
  let active_address = state
    .active_address
    .as_ref()
    .filter(|active| accounts.iter().any(|a| &a.address == *active))
    .cloned();
  DesktopProfileState {
    version: 1,
    accounts,
    active_address,
  }
}

pub fn storage_key(backend: &str) -> String {
  format!("desktop-profile-state:v1:{backend}")
}

/// Saved profiles for every API endpoint, one serialised writer.
pub struct ProfileStorage {
  file: PathBuf,
  secrets: Arc<dyn SecretStore>,
  /// Hold this lock from the first read through the atomic replacement in
  /// restore, save and transaction. It also tracks failed restores.
  file_lock: Mutex<HashSet<String>>,
}

pub enum Transaction<'a> {
  Read,
  Save(Value),
  Acknowledge(&'a str),
}

impl ProfileStorage {
  pub fn new(data_dir: &Path, secrets: Arc<dyn SecretStore>) -> Self {
    Self {
      file: data_dir.join(PROFILE_FILE),
      secrets,
      file_lock: Mutex::new(HashSet::new()),
    }
  }

  #[cfg(test)]
  pub fn file(&self) -> &Path {
    &self.file
  }

  /// `restore(backend, current)`: the saved state, or (first run for this
  /// endpoint) the page's current profiles. Saves what it returns.
  pub fn restore(
    &self,
    backend: &str,
    current: &Value,
    has_session: &dyn Fn(&str) -> bool,
  ) -> Result<DesktopProfileState, String> {
    let candidate = parse_state(current)?;
    let mut failed = self
      .file_lock
      .lock()
      .map_err(|_| "profile storage lock poisoned")?;
    match self.restore_snapshot(backend, &candidate, has_session) {
      Ok(state) => {
        failed.remove(backend);
        Ok(state)
      }
      Err(err) => {
        failed.insert(backend.to_owned());
        Err(err)
      }
    }
  }

  pub fn has_restore_failure(&self, backend: &str) -> bool {
    self.file_lock.lock().is_ok_and(|f| f.contains(backend))
  }

  pub fn save(
    &self,
    backend: &str,
    value: &Value,
    has_session: &dyn Fn(&str) -> bool,
  ) -> Result<DesktopProfileState, String> {
    let state = parse_state(value)?;
    let failed = self
      .file_lock
      .lock()
      .map_err(|_| "profile storage lock poisoned")?;
    if failed.contains(backend) {
      return Err("Restore saved Desktop profiles before saving changes".to_owned());
    }
    let saved = retain_sessions(&state, has_session);
    self.write(backend, &saved)?;
    Ok(saved)
  }

  fn restore_snapshot(
    &self,
    backend: &str,
    candidate: &DesktopProfileState,
    has_session: &dyn Fn(&str) -> bool,
  ) -> Result<DesktopProfileState, String> {
    let stored = self
      .read_file()
      .map_err(|_| "Invalid encrypted Desktop profile state".to_owned())?
      .remove(&storage_key(backend));
    let state = match stored {
      Some(stored) if is_empty_marker(&stored) => DesktopProfileState::empty(),
      Some(Value::Null) | None => {
        // First run for this endpoint. Electron also imports profiles from
        // the pre-fallback origin's storage here (`readLegacy`); 6529 Desktop
        // has no older storage of its own, so that list is empty and the
        // page's current profiles are kept.
        let legacy = DesktopProfileState::empty();
        let current = retain_sessions(candidate, has_session);
        let mut accounts = current.accounts.clone();
        for account in legacy.accounts {
          if accounts.len() >= MAX_DESKTOP_PROFILES {
            break;
          }
          if !accounts.iter().any(|a| a.address == account.address) {
            accounts.push(account);
          }
        }
        let active = if current.accounts.is_empty() {
          legacy.active_address
        } else {
          current.active_address
        };
        parse_state(&json!({
          "version": 1,
          "accounts": accounts,
          "activeAddress": active,
        }))?
      }
      Some(stored) => {
        let cipher = stored
          .as_object()
          .filter(|s| is_version_one(s.get("version")))
          .and_then(|s| s.get("cipherTextBase64"))
          .and_then(Value::as_str)
          .ok_or_else(|| "Invalid encrypted Desktop profile state".to_owned())?;
        self
          .decrypt(backend, cipher)
          .and_then(|plain| serde_json::from_str::<Value>(&plain).map_err(|_| String::new()))
          .and_then(|value| parse_state(&value))
          .map_err(|_| "Could not decrypt saved Desktop profiles".to_owned())?
      }
    };
    let state = retain_sessions(&state, has_session);
    self.write(backend, &state)?;
    Ok(state)
  }

  fn write(&self, backend: &str, state: &DesktopProfileState) -> Result<(), String> {
    let mut all = self
      .read_file()
      .map_err(|_| "Could not read saved Desktop profiles")?;
    let entry = if state.accounts.is_empty() {
      // An explicit empty marker prevents reimport after logout and needs no
      // credential-store access.
      json!({ "version": 1, "empty": true })
    } else {
      let mut snapshot = state.to_value();
      // Only the host can add transaction records. Never import them from the page.
      if let Some(entry) = all
        .get(&storage_key(backend))
        .filter(|v| !v.is_null() && !is_empty_marker(v))
      {
        let cipher = entry
          .as_object()
          .filter(|s| is_version_one(s.get("version")))
          .and_then(|s| s.get("cipherTextBase64"))
          .and_then(Value::as_str)
          .ok_or("Invalid encrypted Desktop profile state")?;
        let old = self.open_snapshot(backend, cipher)?;
        parse_state(&old)?;
        if let Some(mut records) = old["transactions"].as_object().cloned() {
          records.retain(|address, _| state.accounts.iter().any(|a| a.address == *address));
          snapshot["transactions"] = Value::Object(records);
        }
      }
      let plain = serde_json::to_string(&snapshot).map_err(|e| e.to_string())?;
      json!({ "version": 1, "cipherTextBase64": self.encrypt(backend, &plain)? })
    };
    all.insert(storage_key(backend), entry);
    write_atomic(&self.file, &Value::Object(all))?;
    if state.accounts.is_empty() {
      // Nothing is encrypted with the key any more: remove it, so signing
      // everyone out leaves no entry in the credential store. The next save
      // with accounts creates a fresh key. Best effort: the marker is written.
      let _ = self.secrets.delete(&profile_key_account(backend));
    }
    Ok(())
  }

  fn open_snapshot(&self, backend: &str, cipher: &str) -> Result<Value, String> {
    let plain = self.decrypt(backend, cipher)?;
    serde_json::from_str(&plain).map_err(|_| "Could not read saved Desktop profiles".into())
  }

  /// Only accept a result for an account that still belongs to this backend.
  /// A read returns the newest result for that account after a reload.
  pub fn transaction(
    &self,
    backend: &str,
    address: &str,
    operation: Transaction<'_>,
  ) -> Result<Option<Value>, String> {
    let failed = self
      .file_lock
      .lock()
      .map_err(|_| "profile storage lock poisoned")?;
    if failed.contains(backend) {
      return Err("Restore Desktop profiles first".into());
    }
    let mut all = self.read_file()?;
    let Some(entry) = all.get_mut(&storage_key(backend)) else {
      return Ok(None);
    };
    let Some(cipher) = entry["cipherTextBase64"].as_str() else {
      return Ok(None);
    };
    let mut snapshot = self.open_snapshot(backend, cipher)?;
    let address = address.to_ascii_lowercase();
    if !parse_state(&snapshot)?
      .accounts
      .iter()
      .any(|a| a.address == address)
    {
      return Ok(None);
    }
    match operation {
      Transaction::Read => return Ok(snapshot["transactions"].get(&address).cloned()),
      Transaction::Save(mut event) => {
        let old = &snapshot["transactions"][&address];
        if let Some(hash) = event["transactionHash"]
          .as_str()
          .or_else(|| event["value"].as_str())
        {
          if old["delivered"] == true && (old["value"] == hash || old["transactionHash"] == hash) {
            event["delivered"] = Value::Bool(true);
          }
        }
        snapshot["transactions"][&address] = event;
      }
      Transaction::Acknowledge(hash) => {
        let Some(event) = snapshot["transactions"].get_mut(&address) else {
          return Ok(None);
        };
        if event["value"] != hash && event["transactionHash"] != hash {
          return Ok(None);
        }
        if event["delivered"] == true {
          return Ok(Some(event.clone()));
        }
        event["delivered"] = Value::Bool(true);
      }
    }
    entry["cipherTextBase64"] = json!(self.encrypt(backend, &snapshot.to_string())?);
    let saved = snapshot["transactions"][&address].clone();
    write_atomic(&self.file, &Value::Object(all))?;
    Ok(Some(saved))
  }

  fn read_file(&self) -> Result<Map<String, Value>, String> {
    match fs::read_to_string(&self.file) {
      Ok(text) => match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err("profile file is not a JSON object".to_owned()),
      },
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
      Err(e) => Err(e.to_string()),
    }
  }

  fn key(&self, backend: &str, create: bool) -> Result<Key, String> {
    let account = profile_key_account(backend);
    if let Some(encoded) = self.secrets.get(&account)? {
      let bytes = B64
        .decode(encoded)
        .map_err(|_| "profile key is damaged".to_owned())?;
      if bytes.len() == 32 {
        return Ok(*Key::from_slice(&bytes));
      }
      return Err("profile key is damaged".to_owned());
    }
    if !create {
      return Err("profile key is missing".to_owned());
    }
    let key = XChaCha20Poly1305::generate_key(&mut OsRng);
    self.secrets.set(&account, &B64.encode(key))?;
    Ok(key)
  }

  fn encrypt(&self, backend: &str, plain: &str) -> Result<String, String> {
    if !self.secrets.available() {
      return Err(super::contract::msg::STORAGE_UNAVAILABLE.to_owned());
    }
    let cipher = XChaCha20Poly1305::new(&self.key(backend, true)?);
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let aad = storage_key(backend);
    let sealed = cipher
      .encrypt(
        &nonce,
        Payload {
          msg: plain.as_bytes(),
          aad: aad.as_bytes(),
        },
      )
      .map_err(|_| "could not encrypt Desktop profiles".to_owned())?;
    let mut out = nonce.to_vec();
    out.extend_from_slice(&sealed);
    Ok(B64.encode(out))
  }

  fn decrypt(&self, backend: &str, encoded: &str) -> Result<String, String> {
    let bytes = B64.decode(encoded).map_err(|_| String::new())?;
    if bytes.len() < 24 {
      return Err(String::new());
    }
    let (nonce, sealed) = bytes.split_at(24);
    let cipher = XChaCha20Poly1305::new(&self.key(backend, false)?);
    let aad = storage_key(backend);
    let plain = cipher
      .decrypt(
        XNonce::from_slice(nonce),
        Payload {
          msg: sealed,
          aad: aad.as_bytes(),
        },
      )
      .map_err(|_| String::new())?;
    String::from_utf8(plain).map_err(|_| String::new())
  }
}

fn is_empty_marker(value: &Value) -> bool {
  value.as_object().is_some_and(|s| {
    is_version_one(s.get("version")) && s.get("empty").and_then(Value::as_bool) == Some(true)
  })
}

/// Writes through a temporary file and a rename, so a crash never leaves a
/// half-written file.
fn write_atomic(path: &Path, value: &Value) -> Result<(), String> {
  if let Some(dir) = path.parent() {
    fs::create_dir_all(dir).map_err(|e| format!("profile directory: {e}"))?;
  }
  let tmp = path.with_extension("json.tmp");
  let text = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
  fs::write(&tmp, text).map_err(|e| format!("profile file: {e}"))?;
  fs::rename(&tmp, path).map_err(|e| format!("profile file: {e}"))
}

#[cfg(test)]
mod tests {
  use super::super::secrets::MemoryStore;
  use super::*;

  const A: &str = "0x00000000000000000000000000000000000000aa";
  const B: &str = "0x00000000000000000000000000000000000000bb";
  const BACKEND: &str = "http://127.0.0.1:1";

  fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
      "desktop-6529-profiles-{name}-{}",
      std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
  }

  fn state(accounts: Value, active: Value) -> Value {
    json!({ "version": 1, "accounts": accounts, "activeAddress": active })
  }

  fn account(address: &str, v2: bool) -> Value {
    json!({
      "address": address,
      "role": null,
      "jwt": "access.jwt.value",
      "profileId": "id-1",
      "profileHandle": "handle",
      "authSessionVersion": if v2 { json!("v2") } else { Value::Null },
      "refreshToken": "must-not-survive",
      "extra": "dropped",
    })
  }

  #[test]
  fn parse_copies_known_fields_and_lowercases() {
    let upper = "0x00000000000000000000000000000000000000AA";
    let parsed = parse_state(&state(json!([account(upper, true)]), json!(upper))).unwrap();
    assert_eq!(parsed.accounts[0].address, A);
    assert_eq!(parsed.active_address.as_deref(), Some(A));
    let v = parsed.to_value();
    assert_eq!(v["accounts"][0]["refreshToken"], Value::Null);
    assert!(v["accounts"][0].get("extra").is_none());
    assert_eq!(v["accounts"][0]["authSessionVersion"], "v2");
    let mut keys: Vec<_> = v["accounts"][0]
      .as_object()
      .unwrap()
      .keys()
      .cloned()
      .collect();
    keys.sort();
    assert_eq!(
      keys,
      [
        "address",
        "authSessionVersion",
        "jwt",
        "profileHandle",
        "profileId",
        "refreshToken",
        "role"
      ]
    );
  }

  #[test]
  fn parse_rejects_like_electron() {
    let cases = [
      (json!(null), "Invalid Desktop profile state"),
      (
        json!({ "version": 2, "accounts": [] }),
        "Invalid Desktop profile state",
      ),
      (
        state(json!([account(A, false), account(A, false)]), Value::Null),
        "Duplicate Desktop profile",
      ),
      (
        state(json!([{ "address": "0x12" }]), Value::Null),
        "Invalid Desktop profile address",
      ),
      (state(json!([1]), Value::Null), "Invalid Desktop profile"),
      (
        state(json!([account(A, false)]), json!(B)),
        "Active Desktop profile is not in the saved list",
      ),
      (
        state(
          json!([{ "address": A, "role": "x".repeat(201) }]),
          Value::Null,
        ),
        "Invalid saved Desktop profile field",
      ),
    ];
    for (value, message) in cases {
      assert_eq!(parse_state(&value).unwrap_err(), message, "{value}");
    }
    let six: Vec<Value> = (0..6)
      .map(|i| account(&format!("0x{:040x}", i), false))
      .collect();
    assert!(parse_state(&state(json!(six), Value::Null)).is_err());
  }

  #[test]
  fn round_trip_encrypted_and_retains_sessions() {
    let dir = temp_dir("roundtrip");
    let secrets = Arc::new(MemoryStore::new());
    let storage = ProfileStorage::new(&dir, secrets.clone());
    let all = |_: &str| true;
    // First run: the page's current profiles are adopted and saved.
    let current = state(json!([account(A, true), account(B, false)]), json!(B));
    let restored = storage.restore(BACKEND, &current, &all).unwrap();
    assert_eq!(restored.accounts.len(), 2);
    let text = fs::read_to_string(storage.file()).unwrap();
    assert!(
      !text.contains("access.jwt.value"),
      "ciphertext only on disk"
    );
    assert!(!text.contains(A));
    assert_eq!(secrets.accounts(), [profile_key_account(BACKEND)]);
    // Later runs ignore the page's state and return the saved one.
    let again = storage
      .restore(BACKEND, &state(json!([]), Value::Null), &all)
      .unwrap();
    assert_eq!(again, restored);
    // A v2 profile whose refresh token is gone is dropped on save/restore.
    let only_b = |a: &str| a == B;
    storage.save(BACKEND, &current, &only_b).unwrap();
    let after = storage
      .restore(BACKEND, &state(json!([]), Value::Null), &all)
      .unwrap();
    assert_eq!(after.accounts.len(), 1);
    assert_eq!(after.accounts[0].address, B);
    // Logout of everyone writes the empty marker (no key needed to read it).
    storage
      .save(BACKEND, &state(json!([]), Value::Null), &all)
      .unwrap();
    let text = fs::read_to_string(storage.file()).unwrap();
    assert!(text.contains("\"empty\": true"));
    assert!(
      secrets.accounts().is_empty(),
      "the profile key is removed once no profile is saved"
    );
    secrets.set_unavailable(true);
    let empty = storage.restore(BACKEND, &current, &all).unwrap();
    assert!(empty.accounts.is_empty(), "empty marker prevents reimport");
    let _ = fs::remove_dir_all(&dir);
  }

  #[test]
  fn signing_everyone_out_removes_the_profile_key() {
    let dir = temp_dir("key-removed");
    let secrets = Arc::new(MemoryStore::new());
    let storage = ProfileStorage::new(&dir, secrets.clone());
    let all = |_: &str| true;
    let current = state(json!([account(A, false)]), json!(A));
    storage.restore(BACKEND, &current, &all).unwrap();
    assert_eq!(secrets.accounts(), [profile_key_account(BACKEND)]);
    storage
      .save(BACKEND, &state(json!([]), Value::Null), &all)
      .unwrap();
    assert!(secrets.accounts().is_empty());
    // A later sign-in saves with a fresh key and restores normally.
    storage.save(BACKEND, &current, &all).unwrap();
    assert_eq!(secrets.accounts(), [profile_key_account(BACKEND)]);
    let restored = storage
      .restore(BACKEND, &state(json!([]), Value::Null), &all)
      .unwrap();
    assert_eq!(restored.accounts.len(), 1);
    assert_eq!(restored.accounts[0].address, A);
    let _ = fs::remove_dir_all(&dir);
  }

  #[test]
  fn restart_requires_a_recorded_restore_failure() {
    let dir = temp_dir("restart");
    let storage = ProfileStorage::new(&dir, Arc::new(MemoryStore::new()));
    let current = state(json!([]), Value::Null);
    let all = |_: &str| true;
    assert!(!storage.has_restore_failure(BACKEND));
    assert!(storage.restore(BACKEND, &json!({}), &all).is_err());
    assert!(!storage.has_restore_failure(BACKEND));

    storage.restore(BACKEND, &current, &all).unwrap();
    let saved = fs::read(storage.file()).unwrap();
    fs::write(storage.file(), b"{").unwrap();
    assert!(storage.restore(BACKEND, &current, &all).is_err());
    assert!(storage.has_restore_failure(BACKEND));
    assert!(!storage.has_restore_failure("https://other"));

    fs::write(storage.file(), saved).unwrap();
    storage.restore(BACKEND, &current, &all).unwrap();
    assert!(!storage.has_restore_failure(BACKEND));
    let _ = fs::remove_dir_all(dir);
  }

  #[test]
  fn unavailable_restore_state_does_not_authorize_restart() {
    let storage = ProfileStorage::new(Path::new("."), Arc::new(MemoryStore::new()));
    let lock = &storage.file_lock;
    let result = std::panic::catch_unwind(|| {
      let _guard = lock.lock().unwrap();
      panic!();
    });
    assert!(result.is_err());
    assert!(lock.is_poisoned());
    assert!(!storage.has_restore_failure(BACKEND));
  }

  #[test]
  fn restore_failure_blocks_save_until_restored() {
    let dir = temp_dir("failure");
    let secrets = Arc::new(MemoryStore::new());
    let storage = ProfileStorage::new(&dir, secrets.clone());
    let all = |_: &str| true;
    let current = state(json!([account(A, false)]), json!(A));
    storage.restore(BACKEND, &current, &all).unwrap();
    // Lose the key: the ciphertext can no longer be read.
    secrets.delete(&profile_key_account(BACKEND)).unwrap();
    assert_eq!(
      storage.restore(BACKEND, &current, &all).unwrap_err(),
      "Could not decrypt saved Desktop profiles"
    );
    assert!(storage.has_restore_failure(BACKEND));
    assert_eq!(
      storage.save(BACKEND, &current, &all).unwrap_err(),
      "Restore saved Desktop profiles before saving changes"
    );
    // Other endpoints are unaffected.
    assert!(!storage.has_restore_failure("https://api.6529.io"));
    // An invalid page state is rejected without marking a failure.
    assert!(storage.restore("https://other", &json!({}), &all).is_err());
    assert!(!storage.has_restore_failure("https://other"));
    let _ = fs::remove_dir_all(&dir);
  }

  #[test]
  fn transaction_follows_only_its_profile_across_saves_and_restart() {
    let dir = temp_dir("tx-recovery");
    let keys = Arc::new(MemoryStore::new());
    let storage = ProfileStorage::new(&dir, keys.clone());
    let both = state(json!([account(A, false), account(B, false)]), json!(A));
    storage.save(BACKEND, &both, &|_| true).unwrap();
    let event = json!({"chainId":1,"transactionHash":"private-example-hash","ok":false});
    storage
      .transaction(BACKEND, A, Transaction::Save(event.clone()))
      .unwrap();
    assert!(!fs::read_to_string(storage.file())
      .unwrap()
      .contains("private-example-hash"));
    let reopened = ProfileStorage::new(&dir, keys);
    let restored = reopened.restore(BACKEND, &both, &|_| true).unwrap();
    assert!(restored.to_value().get("transactions").is_none());
    assert_eq!(
      reopened.transaction(BACKEND, B, Transaction::Read).unwrap(),
      None
    );
    assert_eq!(
      reopened.transaction(BACKEND, A, Transaction::Read).unwrap(),
      Some(event)
    );
    assert!(reopened
      .transaction(BACKEND, A, Transaction::Acknowledge("older"))
      .unwrap()
      .is_none());
    reopened
      .transaction(BACKEND, A, Transaction::Acknowledge("private-example-hash"))
      .unwrap();
    let record = reopened
      .transaction(BACKEND, A, Transaction::Read)
      .unwrap()
      .unwrap();
    assert_eq!(record["delivered"], true);
    assert_eq!(record["transactionHash"], "private-example-hash");
    let save = |hash: &str| {
      reopened
        .transaction(
          BACKEND,
          A,
          Transaction::Save(json!({"chainId": 1, "ok": true, "value": hash})),
        )
        .unwrap()
        .unwrap()
    };
    assert_eq!(save("private-example-hash")["delivered"], true);
    assert!(save("another-hash").get("delivered").is_none());
    reopened
      .save(
        BACKEND,
        &state(json!([account(B, false)]), json!(B)),
        &|_| true,
      )
      .unwrap();
    reopened.save(BACKEND, &both, &|_| true).unwrap();
    assert_eq!(
      reopened.transaction(BACKEND, A, Transaction::Read).unwrap(),
      None
    );
    let _ = fs::remove_dir_all(dir);
  }

  #[test]
  fn a_concurrent_result_cannot_restore_a_removed_profile() {
    let dir = temp_dir("tx-remove");
    let storage = ProfileStorage::new(&dir, Arc::new(MemoryStore::new()));
    let both = state(json!([account(A, false), account(B, true)]), json!(A));
    let remaining = state(json!([account(B, true)]), json!(B));
    storage.save(BACKEND, &both, &|_| true).unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|threads| {
      let result = threads.spawn(|| {
        barrier.wait();
        storage
          .transaction(
            BACKEND,
            A,
            Transaction::Save(json!({"ok":true,"value":"old"})),
          )
          .unwrap()
      });
      storage
        .save(BACKEND, &remaining, &|_| {
          barrier.wait();
          true
        })
        .unwrap();
      assert!(result.join().unwrap().is_none());
    });
    let restored = storage.restore(BACKEND, &both, &|_| true).unwrap();
    assert_eq!(restored.accounts.len(), 1);
    assert_eq!(restored.active_address.as_deref(), Some(B));
    let _ = fs::remove_dir_all(dir);
  }

  #[test]
  fn unreadable_profiles_survive_a_save() {
    let dir = temp_dir("bad-save");
    let storage = ProfileStorage::new(&dir, Arc::new(MemoryStore::new()));
    let current = state(json!([account(A, false)]), json!(A));
    storage.save(BACKEND, &current, &|_| true).unwrap();
    let damaged = json!({(storage_key(BACKEND)): {"version":1,"unexpected":1}}).to_string();
    fs::write(storage.file(), &damaged).unwrap();
    assert!(storage.save(BACKEND, &current, &|_| true).is_err());
    assert_eq!(fs::read_to_string(storage.file()).unwrap(), damaged);
    fs::write(storage.file(), b"{broken").unwrap();
    assert!(storage.save(BACKEND, &current, &|_| true).is_err());
    assert_eq!(fs::read(storage.file()).unwrap(), b"{broken");
    let _ = fs::remove_dir_all(dir);
  }

  #[test]
  fn ciphertext_is_bound_to_its_endpoint() {
    let dir = temp_dir("bound");
    let secrets = Arc::new(MemoryStore::new());
    let storage = ProfileStorage::new(&dir, secrets.clone());
    let all = |_: &str| true;
    storage
      .restore(
        BACKEND,
        &state(json!([account(A, false)]), Value::Null),
        &all,
      )
      .unwrap();
    let sealed = storage.encrypt(BACKEND, "{}").unwrap();
    // Same key, different associated data: refused.
    let other = "https://other";
    secrets
      .set(
        &profile_key_account(other),
        &secrets.get(&profile_key_account(BACKEND)).unwrap().unwrap(),
      )
      .unwrap();
    assert!(storage.decrypt(other, &sealed).is_err());
    assert_eq!(storage.decrypt(BACKEND, &sealed).unwrap(), "{}");
    let _ = fs::remove_dir_all(&dir);
  }
}
