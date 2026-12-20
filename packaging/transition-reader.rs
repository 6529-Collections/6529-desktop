// Append only to the disposable rc.4 tests.rs copy described in docs/updates.md.
// Run the historical verifier, announcement and installer policy unchanged.
#[test]
#[ignore]
fn release_transition_from_rc4() {
  use super::auto::policy::{offered_for, Nothing, Platform};
  let root = std::path::PathBuf::from(std::env::var("DESKTOP_CHECK_TRANSITION").unwrap());
  let current = "0.1.0-rc.4";
  let next = "0.1.0-rc.6";
  for (stage, build, visible, mac) in [
    ("cosigned", "stable", false, false),
    ("upgrade", "stable", true, true),
    ("upgrade", "test", true, true),
    ("test-channel", "stable", false, false),
    ("test-channel", "test", true, true),
    ("manual", "stable", true, false),
    ("manual", "test", true, false),
    ("deferred", "stable", true, false),
    ("deferred", "test", true, false),
  ] {
    let dir = root.join(stage);
    let bytes = std::fs::read(dir.join("releases.json")).unwrap();
    let sig = std::fs::read(dir.join("releases.json.sig")).unwrap();
    let feed = Held::verify(&bytes, &sig, &test_trust()).unwrap().feed;
    let now = feed.published_unix();
    let answer = assess(&feed, current, build, now).unwrap();
    assert_eq!(matches!(answer, Verdict::Available { .. }), visible);
    for (platform, install) in [(Platform::WindowsX64, visible), (Platform::MacArm64, mac)] {
      let result = offered_for(&feed, current, build, platform, now);
      if install {
        assert_eq!(result.unwrap().version, next);
      } else if visible {
        assert!(matches!(result, Err(Nothing::NotAllowed(_))));
      } else {
        assert_eq!(result, Err(Nothing::NotNewer));
      }
      println!("{stage} {build} {platform:?} visible={visible} install={install}");
    }
  }
}
