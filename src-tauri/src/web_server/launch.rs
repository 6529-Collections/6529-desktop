use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{ENV_NODE, ENV_STDIN_LIFELINE, ENV_WEB_DIR, RESOURCE_NODE, RESOURCE_WEB_DIR};

pub(super) const DEVELOPMENT_ID: &str = "io.6529.desktop.dev";
const ENV_API_ENDPOINT: &str = "DESKTOP_API_ENDPOINT";

/// The web server and native sign-in share the same settings for the entire run.
#[derive(Default)]
pub(crate) struct Launch {
  pub(crate) development: bool,
  pub(crate) api_endpoint: Option<String>,
  web_dir: Option<PathBuf>,
  node: Option<PathBuf>,
}

impl Launch {
  pub(crate) fn read(identifier: &str) -> Self {
    Self::resolve(cfg!(debug_assertions), identifier, |key| {
      std::env::var_os(key)
    })
  }

  fn resolve(debug: bool, identifier: &str, read: impl Fn(&str) -> Option<OsString>) -> Self {
    if !debug || identifier != DEVELOPMENT_ID {
      return Self::default();
    }
    Self {
      development: true,
      api_endpoint: read(ENV_API_ENDPOINT).and_then(|value| value.into_string().ok()),
      web_dir: read(ENV_WEB_DIR).map(PathBuf::from),
      node: read(ENV_NODE).map(PathBuf::from),
    }
  }

  pub(crate) fn web_dir(&self, resources: Option<&Path>) -> Option<PathBuf> {
    self
      .web_dir
      .clone()
      .or_else(|| resources.map(|root| root.join(RESOURCE_WEB_DIR)))
  }

  pub(super) fn node(&self, resources: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(node) = &self.node {
      return Ok(node.clone());
    }
    let bundled = resources.map(|root| root.join(RESOURCE_NODE));
    if let Some(path) = bundled.filter(|p| p.is_file()) {
      return Ok(path);
    }
    if self.development {
      return Ok(PathBuf::from(if cfg!(windows) {
        "node.exe"
      } else {
        "node"
      }));
    }
    Err("the bundled Node runtime is missing".into())
  }
}

/// Set the server's complete environment, including only the public signer address.
pub(super) fn server_environment(
  cmd: &mut Command,
  web_dir: &Path,
  port: u16,
  signer: Option<&str>,
) -> Result<(), String> {
  cmd
    .env_clear()
    .env("NODE_ENV", "production")
    .env("NEXT_TELEMETRY_DISABLED", "1")
    .env("PORT", port.to_string())
    .env("HOSTNAME", "127.0.0.1")
    .env(ENV_STDIN_LIFELINE, "1")
    .env("DESKTOP_RENDERER_DIR", web_dir);
  #[cfg(windows)]
  cmd.env("SystemRoot", windows_directory()?);
  if let Some(address) = signer {
    cmd.env(crate::bridge::wallet::ENV_SIGNER, address);
  }
  Ok(())
}

/// Get the Windows directory for side-by-side assemblies directly from the OS.
#[cfg(windows)]
fn windows_directory() -> Result<OsString, String> {
  use std::os::windows::ffi::OsStringExt;
  use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

  let mut buffer = [0u16; 260];
  // SAFETY: the buffer holds the specified number of writable UTF-16 units.
  let len =
    unsafe { GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
  if len == 0 || len >= buffer.len() {
    return Err("Could not locate the Windows directory".into());
  }
  Ok(OsString::from_wide(&buffer[..len]))
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::collections::BTreeMap;
  use std::ffi::OsStr;

  #[test]
  fn only_debug_builds_with_the_development_identifier_read_overrides() {
    let dev: serde_json::Value =
      serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
    let prod: serde_json::Value =
      serde_json::from_str(include_str!("../../tauri.production.conf.json")).unwrap();
    let dev = dev["identifier"].as_str().unwrap();
    let prod = prod["identifier"].as_str().unwrap();
    let resources = Path::new("resources");
    for (debug, identifier) in [(false, prod), (false, dev), (true, prod), (true, "other")] {
      let launch = Launch::resolve(debug, identifier, |_| panic!("unexpected read"));
      assert!(!launch.development);
      assert_eq!(launch.api_endpoint, None);
      assert_eq!(launch.web_dir(Some(resources)), Some(resources.join("web")));
      assert!(launch.web_dir(None).is_none());
      assert!(launch.node(None).is_err());
    }

    let launch = Launch::resolve(true, dev, |key| {
      Some(OsString::from(match key {
        "DESKTOP_WEB_DIR" => "sample",
        "DESKTOP_NODE" => "test-node",
        "DESKTOP_API_ENDPOINT" => "http://localhost:4100",
        _ => panic!("unexpected launch setting"),
      }))
    });
    assert!(launch.development);
    assert_eq!(
      launch.api_endpoint.as_deref(),
      Some("http://localhost:4100")
    );
    assert_eq!(
      launch.web_dir(Some(resources)),
      Some(PathBuf::from("sample"))
    );
    assert_eq!(launch.node(None).unwrap(), PathBuf::from("test-node"));
    let fallback = Launch::resolve(true, dev, |_| None);
    let binary = if cfg!(windows) { "node.exe" } else { "node" };
    assert_eq!(fallback.node(None).unwrap(), PathBuf::from(binary));
  }

  #[test]
  fn bundled_node_takes_precedence_over_path() {
    use std::fs;

    let dir = std::env::temp_dir().join(format!("desktop-6529-bundle-{}", super::super::seed()));
    let binary = dir.join(RESOURCE_NODE);
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::write(&binary, []).unwrap();
    for debug in [true, false] {
      let launch = Launch::resolve(debug, DEVELOPMENT_ID, |_| None);
      assert_eq!(launch.node(Some(&dir)).unwrap(), binary);
    }
    fs::remove_dir_all(&dir).unwrap();
  }

  #[test]
  fn server_environment_contains_only_server_settings() {
    let mut cmd = Command::new("node");
    for signer in [Some("public-address"), None] {
      cmd.env("UNRELATED_SETTING", "sample");
      cmd.env("DESKTOP_DEVELOPMENT_PROFILE", "1");
      server_environment(&mut cmd, Path::new("web"), 6529, signer).unwrap();
      let settings: BTreeMap<_, _> = cmd
        .get_envs()
        .map(|(key, value)| (key.to_str().unwrap(), value.unwrap()))
        .collect();
      assert_eq!(settings["NODE_ENV"], "production");
      assert_eq!(settings["NEXT_TELEMETRY_DISABLED"], "1");
      assert!(!settings.contains_key("DESKTOP_DEVELOPMENT_PROFILE"));
      assert_eq!(settings["PORT"], "6529");
      assert_eq!(settings["HOSTNAME"], "127.0.0.1");
      assert_eq!(settings[ENV_STDIN_LIFELINE], "1");
      assert_eq!(settings["DESKTOP_RENDERER_DIR"], "web");
      assert_eq!(
        settings.get(crate::bridge::wallet::ENV_SIGNER).copied(),
        signer.map(OsStr::new)
      );
      #[cfg(windows)]
      assert!(Path::new(settings["SystemRoot"]).is_absolute());
      let expected = 6 + usize::from(cfg!(windows)) + usize::from(signer.is_some());
      assert_eq!(settings.len(), expected);
    }
  }
}
