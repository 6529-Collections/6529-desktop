// The ignored test runs from an ad-hoc app that tests/macos/updater.py builds.
use super::{checked_swap, mac_rename, Apply, MacSwap, PREVIOUS};
use crate::updates::auto::{
  osverify::macos,
  policy::{Back, Plan},
};
use crate::updates::feed::ReleaseFile;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::process::Command;

fn probe(app: &Path, expected: &str, launch: bool) -> Result<(), String> {
  MacSwap::run(
    "/usr/bin/codesign",
    &[
      "--verify".as_ref(),
      "--deep".as_ref(),
      "--strict".as_ref(),
      app.as_os_str(),
    ],
  )?;
  if MacSwap::version_of(app).as_deref() != Some(expected) {
    return Err(format!("unexpected bundle version, expected {expected}"));
  }
  let mut cmd = Command::new(app.join("Contents/MacOS/probe"));
  if !launch {
    cmd.arg("--version");
  }
  let output = cmd.output().map_err(|e| e.to_string())?;
  if String::from_utf8_lossy(&output.stdout).trim() != expected {
    return Err(format!("unexpected executable, expected {expected}"));
  }
  if !output.status.success() {
    return Err(format!("launch failed with {:?}", output.status.code()));
  }
  Ok(())
}

#[test]
#[ignore = "requires the disposable app bundles from tests/macos/updater.py"]
fn bundles() {
  let driver = MacSwap::installed().unwrap();
  let root = driver.parent().unwrap();
  assert_eq!(
    root.canonicalize().unwrap(),
    std::path::PathBuf::from(std::env::var_os("HOME").unwrap())
      .canonicalize()
      .unwrap()
  );
  let mac = MacSwap {
    staging: root.join("work"),
  };
  let prior = mac.staging.join("mnt").join(MacSwap::APP);
  assert_eq!(MacSwap::version_of(&prior).as_deref(), Some("1.0.7"));
  let dmg = root.join("test.dmg");
  let data = std::fs::read(&dmg).unwrap();
  let plan = Plan {
    from: "1.0.0".into(),
    version: "1.0.1".into(),
    urgent: false,
    back: Back::Yes,
    file: ReleaseFile {
      name: "test.dmg".into(),
      size: data.len() as u64,
      sha256: format!("{:x}", Sha256::digest(&data)),
    },
    from_file: None,
  };
  mac.can_install().unwrap();
  assert!(macos::running_app(&std::env::current_exe().unwrap())
    .unwrap_err()
    .contains("signed release"));
  assert!(macos::dmg(&dmg).unwrap_err().contains("Developer ID"));
  for _ in 0..2 {
    let error = mac
      .install(&dmg, &plan, false, &mut || panic!("unexpected swap"))
      .unwrap_err();
    assert!(error.contains("codesign refuses"), "{error}");
    assert_eq!(MacSwap::version_of(&driver).as_deref(), Some("1.0.0"));
    assert!(!mac.holder(&driver).join(PREVIOUS).exists());
    assert!(!mac.way_back_at_hand(None, "1.0.0", None));
    assert_eq!(MacSwap::version_of(&prior).as_deref(), Some("1.0.7"));
  }
  println!("Desktop rejected the ad-hoc driver, disk image and mounted app.");

  // Test the exchange separately. Only these disposable fixtures use probe.
  let app = |version: &str| root.join(version).join(MacSwap::APP);
  let live = app("1.0.0");
  let check = |path: &Path, version: &str| probe(path, version, path == live);
  let exchange = |slot: &Path, new: &str, old: &str| {
    checked_swap(&live, slot, new, old, mac_rename::exchange, check)
  };
  // Reproduce the layout after a change of owner without changing user IDs.
  // The new app prefers private storage, which holds an unrelated copy.
  let sibling = live.with_file_name(PREVIOUS);
  let private = mac.staging.join("apps").join(PREVIOUS);
  std::fs::rename(app("1.0.1"), &sibling).unwrap();
  exchange(&sibling, "1.0.1", "1.0.0").unwrap();
  assert_eq!(mac.holder(&live).join(PREVIOUS), private);
  assert_eq!(mac.recovery(&live, "1.0.0", check).unwrap(), sibling);
  std::fs::rename(app("1.0.4"), &private).unwrap();
  assert!(mac.recovery(&live, "1.0.0", macos::check_app).is_err());
  let recovery = mac.recovery(&live, "1.0.0", check).unwrap();
  assert_eq!(recovery, sibling);
  exchange(&recovery, "1.0.0", "1.0.1").unwrap();
  probe(&live, "1.0.0", true).unwrap();
  probe(&private, "1.0.4", true).unwrap();
  std::fs::rename(sibling, app("1.0.1")).unwrap();
  std::fs::rename(private, app("1.0.4")).unwrap();
  println!("Recovered the sibling app and kept the unrelated private copy.");
  let mut current = "1.0.0";
  for next in ["1.0.1", "1.0.2", "1.0.3", "1.0.4", "1.0.7"] {
    let slot = app(next);
    let result = exchange(&slot, next, current);
    if next == "1.0.3" {
      assert_eq!(result.unwrap_err(), "launch failed with Some(19)");
      probe(&live, current, true).unwrap();
      probe(&slot, next, false).unwrap();
      println!("The new app failed to start. Desktop restored {current}.");
      // Let the first exchange take effect. Fail only the attempt to undo
      // it, then use the saved bundle to recover.
      let mut swaps = 0;
      let error = checked_swap(
        &live,
        &slot,
        next,
        current,
        |a, b| {
          swaps += 1;
          if swaps == 2 {
            Err("fixture refused the reverse exchange".into())
          } else {
            mac_rename::exchange(a, b)
          }
        },
        check,
      )
      .unwrap_err();
      assert!(error.contains("fixture refused the reverse exchange"));
      assert_eq!(swaps, 2);
      probe(&live, next, false).unwrap();
      probe(&slot, current, true).unwrap();
      exchange(&slot, current, next).unwrap();
      probe(&live, current, true).unwrap();
      probe(&slot, next, false).unwrap();
      println!("The saved app survived a failed reverse exchange.");
      continue;
    }
    result.unwrap();
    probe(&live, next, true).unwrap();
    probe(&slot, current, true).unwrap();
    if next == "1.0.2" {
      exchange(&slot, current, next).unwrap();
      probe(&live, current, true).unwrap();
      exchange(&slot, next, current).unwrap();
      probe(&live, next, true).unwrap();
    }
    println!("Installed {next} and launched the previous copy {current}.");
    current = next;
  }
  assert_eq!(current, "1.0.7");
}
