// OWNER: bridge-misc
//
// window.store (bridge-js/20-store.js): the page's small persistent key/value
// store, like Electron's `store:get` / `store:set` / `store:remove`. It holds
// wallet-connector state (connected accounts, chain), never secrets.
//
// One JSON object in `<app data dir>/store.json`, loaded at start-up and kept
// in memory. Every change rewrites the file atomically (temporary file, flush,
// rename). Keys and values are size-bounded so a page cannot fill the disk.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;
use tauri::{AppHandle, Manager};

pub const STORE_FILE: &str = "store.json";
/// Longest key, in UTF-8 bytes.
pub const MAX_KEY_BYTES: usize = 256;
/// Largest single value, serialized as JSON.
pub const MAX_VALUE_BYTES: usize = 1024 * 1024;
/// Largest whole store, serialized as JSON.
pub const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;
/// Most keys.
pub const MAX_KEYS: usize = 1024;

/// The store's data and its file. Pure logic; the commands wrap it.
#[derive(Debug)]
pub struct KvStore {
  path: PathBuf,
  data: BTreeMap<String, Value>,
  read_failed: bool,
}

impl KvStore {
  /// Keep separate copies of corrupt data. An I/O error leaves the store
  /// read-only until the next successful load.
  pub fn load(path: PathBuf) -> Self {
    let mut read_failed = false;
    let data = match fs::read(&path) {
      Ok(bytes) => match serde_json::from_slice::<BTreeMap<String, Value>>(&bytes) {
        Ok(map) => map,
        Err(_) => {
          let mut backup = path.with_extension("json.corrupt");
          if backup.exists() {
            let suffix = std::time::SystemTime::now()
              .duration_since(std::time::UNIX_EPOCH)
              .unwrap_or_default()
              .as_nanos();
            backup = path.with_extension(format!("json.corrupt.{suffix}"));
          }
          read_failed = backup.try_exists().unwrap_or(true) || fs::rename(&path, backup).is_err();
          BTreeMap::new()
        }
      },
      Err(e) => {
        read_failed = e.kind() != std::io::ErrorKind::NotFound;
        BTreeMap::new()
      }
    };
    Self {
      path,
      data,
      read_failed,
    }
  }

  pub fn get(&self, key: &str) -> Option<&Value> {
    self.data.get(key)
  }

  /// Sets `key`. Rejects oversized keys or values and changes that would
  /// exceed the store limits; on a write failure the memory copy is restored.
  pub fn set(&mut self, key: String, value: Value) -> Result<(), String> {
    if self.read_failed {
      return Err("Cannot save before reading the Desktop store".into());
    }
    validate_key(&key)?;
    let value_len = serde_json::to_vec(&value).map_err(|e| e.to_string())?.len();
    if value_len > MAX_VALUE_BYTES {
      return Err(format!(
        "store value too large ({value_len} bytes, limit {MAX_VALUE_BYTES})"
      ));
    }
    if !self.data.contains_key(&key) && self.data.len() >= MAX_KEYS {
      return Err(format!("store is full ({MAX_KEYS} keys)"));
    }
    let previous = self.data.insert(key.clone(), value);
    let result = self.serialize().and_then(|bytes| {
      if bytes.len() > MAX_TOTAL_BYTES {
        Err(format!("store is full ({MAX_TOTAL_BYTES} bytes)"))
      } else {
        write_atomic(&self.path, &bytes).map_err(|e| format!("could not save the store: {e}"))
      }
    });
    if result.is_err() {
      match previous {
        Some(v) => self.data.insert(key, v),
        None => self.data.remove(&key),
      };
    }
    result
  }

  /// Removes `key`. Removing a missing key is not an error.
  pub fn remove(&mut self, key: &str) -> Result<(), String> {
    validate_key(key)?;
    let Some(previous) = self.data.remove(key) else {
      return Ok(());
    };
    let result = self.serialize().and_then(|bytes| {
      write_atomic(&self.path, &bytes).map_err(|e| format!("could not save the store: {e}"))
    });
    if result.is_err() {
      self.data.insert(key.to_string(), previous);
    }
    result
  }

  fn serialize(&self) -> Result<Vec<u8>, String> {
    serde_json::to_vec(&self.data).map_err(|e| e.to_string())
  }
}

pub fn validate_key(key: &str) -> Result<(), String> {
  if key.is_empty() {
    return Err("store key must not be empty".into());
  }
  if key.len() > MAX_KEY_BYTES {
    return Err(format!("store key too long (limit {MAX_KEY_BYTES} bytes)"));
  }
  if key.chars().any(char::is_control) {
    return Err("store key must not contain control characters".into());
  }
  Ok(())
}

/// Writes `bytes` to `path` through a temporary file in the same directory,
/// flushed to disk before it replaces `path`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
  if let Some(dir) = path.parent() {
    fs::create_dir_all(dir)?;
  }
  let tmp = path.with_extension("json.tmp");
  {
    let mut file = fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
  }
  // std::fs::rename replaces an existing file on every OS (MoveFileExW with
  // MOVEFILE_REPLACE_EXISTING on Windows).
  fs::rename(&tmp, path)
}

/// Managed state.
pub struct StoreState(pub Mutex<KvStore>);

/// Start-up work for this module. Called once from `bridge::setup`.
pub fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  let dir = app.path().app_data_dir()?;
  fs::create_dir_all(&dir)?;
  app.manage(StoreState(Mutex::new(KvStore::load(dir.join(STORE_FILE)))));
  Ok(())
}

enum StoreAction {
  Get,
  Set,
  Remove,
}

// Keep older entries on disk without exposing them to the page. The seed
// connector stub only needs to forget its former connection on disconnect.
fn validate_bridge_key(key: &str, action: StoreAction) -> Result<(), String> {
  validate_key(key)?;
  match (key, action) {
    ("desktop-browser-wallet-profiles", _) => Ok(()),
    ("seize-app-connection-seed-wallet", StoreAction::Remove) => Ok(()),
    #[cfg(any(debug_assertions, feature = "selftest"))]
    ("bridge-selftest", _) | ("frame-probe", StoreAction::Get) => Ok(()),
    _ => Err("store key not allowed".into()),
  }
}

fn with_store<T>(
  app: &AppHandle,
  key: String,
  action: StoreAction,
  f: impl FnOnce(&mut KvStore, String) -> T,
) -> Result<T, String> {
  validate_bridge_key(&key, action)?;
  let state = app.state::<StoreState>();
  let mut guard = state
    .0
    .lock()
    .map_err(|_| "store is unavailable".to_string())?;
  Ok(f(&mut guard, key))
}

/// `window.store.get(key)`. Returns `{ found, value }` so a stored `null` and
/// a missing key stay distinct (the JS side maps "not found" to `undefined`).
#[tauri::command]
pub async fn store_get(app: AppHandle, key: String) -> Result<Value, String> {
  with_store(&app, key, StoreAction::Get, |s, key| match s.get(&key) {
    Some(v) => serde_json::json!({ "found": true, "value": v }),
    None => serde_json::json!({ "found": false }),
  })
}

/// `window.store.set(key, value)`. `null` is stored as `null`; the JS side
/// turns `set(key, undefined)` into a remove.
#[tauri::command]
pub async fn store_set(app: AppHandle, key: String, value: Value) -> Result<(), String> {
  with_store(&app, key, StoreAction::Set, |s, key| s.set(key, value))?
}

/// `window.store.remove(key)`.
#[tauri::command]
pub async fn store_remove(app: AppHandle, key: String) -> Result<(), String> {
  with_store(&app, key, StoreAction::Remove, |s, key| s.remove(&key))?
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  #[test]
  fn bridge_store_allows_only_the_connector_operations() {
    use StoreAction::*;
    let profiles = "desktop-browser-wallet-profiles";
    let legacy = "seize-app-connection-seed-wallet";
    for action in [Get, Set, Remove] {
      assert!(validate_bridge_key(profiles, action).is_ok());
    }
    assert!(validate_bridge_key(legacy, Remove).is_ok());
    assert!(validate_bridge_key(legacy, Get).is_err());
    assert!(validate_bridge_key(legacy, Set).is_err());
    let other = "desktop-browser-wallet-profiles-old";
    for key in ["unrelated", other, "frame-probe-2"] {
      for action in [Get, Set, Remove] {
        assert!(validate_bridge_key(key, action).is_err());
      }
    }
  }

  #[test]
  fn sample_keys_are_limited_to_test_builds() {
    use StoreAction::*;
    let enabled = cfg!(any(debug_assertions, feature = "selftest"));
    for action in [Get, Set, Remove] {
      let allowed = validate_bridge_key("bridge-selftest", action).is_ok();
      assert_eq!(allowed, enabled);
    }
    assert_eq!(validate_bridge_key("frame-probe", Get).is_ok(), enabled);
    assert!(validate_bridge_key("frame-probe", Set).is_err());
    assert!(validate_bridge_key("frame-probe", Remove).is_err());
  }

  fn temp_dir(name: &str) -> PathBuf {
    let dir =
      std::env::temp_dir().join(format!("desktop-6529-store-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
  }

  #[test]
  fn set_get_remove_persist() {
    let dir = temp_dir("persist");
    let path = dir.join(STORE_FILE);
    let mut s = KvStore::load(path.clone());
    assert!(s.get("a").is_none());
    s.set("a".into(), json!({"accounts": ["0x1"], "chainId": 1}))
      .unwrap();
    s.set("b".into(), json!("text")).unwrap();
    s.set("n".into(), Value::Null).unwrap();
    s.remove("b").unwrap();
    s.remove("missing").unwrap();
    let reloaded = KvStore::load(path.clone());
    assert_eq!(
      reloaded.get("a"),
      Some(&json!({"accounts": ["0x1"], "chainId": 1}))
    );
    assert!(reloaded.get("b").is_none());
    assert_eq!(reloaded.get("n"), Some(&Value::Null));
    assert!(!path.with_extension("json.tmp").exists());
    fs::remove_dir_all(&dir).unwrap();
  }

  #[test]
  fn a_read_error_does_not_authorize_an_empty_replacement() {
    let dir = temp_dir("read-failure");
    let path = dir.join(STORE_FILE);
    fs::create_dir(&path).unwrap();
    let mut store = KvStore::load(path.clone());
    fs::remove_dir(&path).unwrap();
    fs::write(&path, b"original").unwrap();
    assert!(store.set("a".into(), json!(1)).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"original");
    fs::remove_dir_all(dir).unwrap();
  }

  #[test]
  fn corrupt_file_is_moved_aside() {
    let dir = temp_dir("corrupt");
    let path = dir.join(STORE_FILE);
    fs::write(&path, b"{not json").unwrap();
    let mut s = KvStore::load(path.clone());
    assert!(s.get("a").is_none());
    assert!(dir.join("store.json.corrupt").exists());
    s.set("a".into(), json!(2)).unwrap();
    fs::write(&path, b"second corrupt file").unwrap();
    let mut s = KvStore::load(path.clone());
    assert_eq!(
      fs::read(dir.join("store.json.corrupt")).unwrap(),
      b"{not json"
    );
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    s.set("a".into(), json!(1)).unwrap();
    assert_eq!(KvStore::load(path).get("a"), Some(&json!(1)));
    fs::remove_dir_all(&dir).unwrap();
  }

  #[test]
  fn limits() {
    let dir = temp_dir("limits");
    let mut s = KvStore::load(dir.join(STORE_FILE));
    assert!(s.set(String::new(), json!(1)).is_err());
    assert!(s.set("k".repeat(MAX_KEY_BYTES + 1), json!(1)).is_err());
    assert!(s.set("k".repeat(MAX_KEY_BYTES), json!(1)).is_ok());
    assert!(s.set("a\nb".into(), json!(1)).is_err());
    assert!(s
      .set("big".into(), json!("x".repeat(MAX_VALUE_BYTES)))
      .is_err());
    assert!(s.get("big").is_none());
    // Fill to the total limit with values at the per-value limit (the JSON
    // quotes make each exactly MAX_VALUE_BYTES); the fourth would exceed it.
    let chunk = "x".repeat(MAX_VALUE_BYTES - 2);
    let mut stored = 0;
    for i in 0..10 {
      if s.set(format!("chunk{i}"), json!(chunk)).is_ok() {
        stored += 1;
      }
    }
    assert_eq!(stored, MAX_TOTAL_BYTES / MAX_VALUE_BYTES - 1);
    assert!(s.get(&format!("chunk{stored}")).is_none());
    fs::remove_dir_all(&dir).unwrap();
  }

  #[test]
  fn key_count_limit() {
    let dir = temp_dir("keys");
    let mut s = KvStore::load(dir.join(STORE_FILE));
    for i in 0..MAX_KEYS {
      s.data.insert(format!("k{i}"), json!(i));
    }
    assert!(s.set("one-more".into(), json!(1)).is_err());
    // Overwriting an existing key is still allowed.
    assert!(s.set("k0".into(), json!("new")).is_ok());
    fs::remove_dir_all(&dir).unwrap();
  }
}
