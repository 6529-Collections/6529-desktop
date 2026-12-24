// OWNER: auto-update
//
// Every check and refusal of the automatic update, with test lists, fake
// files, a local HTTP server, a fake OS check and a fake installer:
// policy (the validator's rules), the state machine (and a fuzz of it), the
// download (resume, limits, redirects, mismatch), the OS signer rule, and
// the whole run. Vectors: testdata/validator-back.json is the validator's
// `vectors/sm/updater_probation/back.json` (release/0.1.0-rc.21), replayed
// against `policy::back_rule`.

use super::apply::{nsis_args, Apply};
use super::download::{download_url, resolve, safe_name, DlError, Downloader};
use super::machine::{
  Phase, Ready, Start, State, Step, HEALTHY_SECS, MAX_LAUNCHES, MAX_TRIES, NORMAL_DELAY, RETRY,
  URGENT_DELAY,
};
use super::osverify::{signed_by_6529, FileCheck, SIGNER};
use super::policy::{
  self, back_rule, between, may_go_back, offered, Back, Nothing, Plan, Platform,
};
use super::run::{Outcome, Updater};
use crate::updates::feed::{Feed, Release, ReleaseFile, UnsafeVersion};
use sha2::Digest;
#[cfg(windows)]
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 2026-11-17T12:00:00Z.
const NOW: u64 = 1_794_916_800;
const DAY: u64 = 86_400;

fn sha(bytes: &[u8]) -> String {
  crate::updates::hex(&sha2::Sha256::digest(bytes))
}

fn file(name: &str, bytes: &[u8]) -> ReleaseFile {
  ReleaseFile {
    name: name.into(),
    size: bytes.len() as u64,
    sha256: sha(bytes),
  }
}

fn installer_bytes(v: &str) -> Vec<u8> {
  format!("installer of {v} ").repeat(500).into_bytes()
}

fn release(v: &str, channel: &str) -> Release {
  let win = format!("6529-Desktop_{v}_windows-x64-setup.exe");
  let mac = format!("6529-Desktop_{v}_macos-arm64.dmg");
  Release {
    version: v.into(),
    channel: channel.into(),
    severity: None,
    reason: None,
    date: "2026-11-17".into(),
    commit: "3".repeat(40),
    software_id: format!("0x{}", "a".repeat(64)),
    notes: format!("What changed in {v}."),
    notes_url: None,
    files: vec![
      file(&win, &installer_bytes(v)),
      file(&mac, &installer_bytes(v)),
      file("SHA256SUMS", b"sums"),
    ],
  }
}

fn feed(releases: Vec<Release>) -> Feed {
  Feed {
    format: 1,
    sequence: 5,
    published: "2026-11-17T00:00:00Z".into(),
    download_page: None,
    min_supported: None,
    deadline: None,
    deadline_reason: None,
    unsafe_versions: vec![],
    releases,
  }
}

// Policy and installer tests need a listed, visible running version.
// Exercise the same paths under both builds without relaxing policy.
const RUNNING: &str = if crate::updates::REHEARSAL {
  "0.0.900-rehearsal.2"
} else {
  "0.1.0-rc.2"
};
const NEXT: &str = if crate::updates::REHEARSAL {
  "0.0.900-rehearsal.3"
} else {
  "0.1.0-rc.3"
};
const LATER: &str = if crate::updates::REHEARSAL {
  "0.0.900-rehearsal.4"
} else {
  "0.1.0-rc.4"
};

fn two() -> Feed {
  feed(vec![release(NEXT, "stable"), release(RUNNING, "stable")])
}

// ---- policy ----

#[test]
fn a_listed_build_is_offered_the_newest_release_on_its_channel() {
  let p = offered(&two(), RUNNING, Platform::WindowsX64, NOW).unwrap();
  assert_eq!(p.from, RUNNING);
  assert_eq!(p.version, NEXT);
  assert_eq!(
    p.file.name,
    format!("6529-Desktop_{NEXT}_windows-x64-setup.exe")
  );
  assert_eq!(p.back, Back::Yes);
  assert_eq!(
    p.from_file.unwrap().name,
    format!("6529-Desktop_{RUNNING}_windows-x64-setup.exe")
  );
}

fn universal(v: &str) -> Release {
  let mut r = release(v, "stable");
  r.files.retain(|x| !x.name.ends_with("_macos-arm64.dmg"));
  r.files.push(file(
    &format!("6529-Desktop_{v}_macos-universal.dmg"),
    &installer_bytes(v),
  ));
  r
}

#[test]
fn both_mac_architectures_use_the_universal_image_and_keep_a_way_back() {
  let (first, second) = if crate::updates::REHEARSAL {
    ("0.0.900-rehearsal.6", "0.0.900-rehearsal.7")
  } else {
    ("0.1.0-rc.6", "0.1.0-rc.7")
  };
  for platform in [Platform::MacArm64, Platform::MacX64] {
    let mut f = feed(vec![universal(second), universal(first)]);
    for include_alias in [false, true] {
      if include_alias {
        // Even an older two-name list must select the universal image.
        f.releases[0].files.push(file(
          &format!("6529-Desktop_{second}_macos-arm64.dmg"),
          &installer_bytes(second),
        ));
      }
      let plan = offered(&f, first, platform, NOW).unwrap();
      assert_eq!(
        plan.file.name,
        format!("6529-Desktop_{second}_macos-universal.dmg")
      );
      assert_eq!(
        plan.from_file.unwrap().name,
        format!("6529-Desktop_{first}_macos-universal.dmg")
      );
    }
    assert!(matches!(
      offered(&two(), RUNNING, platform, NOW),
      Err(Nothing::NotAllowed(_))
    ));
  }
}

#[test]
fn macos_version_is_checked_numerically_before_replacement() {
  use super::osverify::check_macos_version;
  for (installed, required) in [("13.5", "13.5.0"), ("13.10.1", "13.9"), ("14.0", "13.6.9")] {
    assert!(check_macos_version(installed, required).is_ok());
  }
  for (installed, required) in [("12.0", "13.5"), ("13.4.9", "13.5"), ("13.5", "13.5.1")] {
    assert!(check_macos_version(installed, required)
      .unwrap_err()
      .contains(required));
  }
  for bad in [
    "",
    "0.0",
    "13.",
    "13..5",
    "13.5beta",
    "13.5.1.2",
    "13.-1",
    "999999999999.0",
  ] {
    assert!(check_macos_version(bad, "13.5").is_err());
    assert!(check_macos_version("13.5", bad).is_err());
  }
}

#[test]
fn every_mac_build_has_a_platform() {
  if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    assert_eq!(Platform::current(), Some(Platform::MacX64));
  } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    assert_eq!(Platform::current(), Some(Platform::MacArm64));
  }
}

#[test]
fn an_unlisted_build_installs_nothing() {
  assert_eq!(
    offered(&two(), "0.1.0-rc.1", Platform::WindowsX64, NOW),
    Err(Nothing::Unlisted)
  );
  assert_eq!(
    offered(&two(), "0.0.0", Platform::WindowsX64, NOW),
    Err(Nothing::Unlisted)
  );
}

#[test]
fn never_a_downgrade_or_the_same_version() {
  assert_eq!(
    offered(&two(), NEXT, Platform::WindowsX64, NOW),
    Err(Nothing::NotNewer)
  );
  // The newest listed is older than the running build.
  let f = feed(vec![release(NEXT, "stable"), release(RUNNING, "stable")]);
  let mut g = f.clone();
  g.releases.remove(0);
  g.releases.insert(0, release(LATER, "test"));
  // A stable entry does not hear of a test release.
  assert_eq!(
    offered(&g, RUNNING, Platform::WindowsX64, NOW),
    Err(Nothing::NotNewer)
  );
}

#[test]
fn a_test_entry_hears_test_releases_and_a_stable_one_does_not() {
  let f = feed(vec![
    release(LATER, "test"),
    release(NEXT, "test"),
    release(RUNNING, "stable"),
  ]);
  assert_eq!(
    offered(&f, NEXT, Platform::WindowsX64, NOW)
      .unwrap()
      .version,
    LATER
  );
  assert_eq!(
    offered(&f, RUNNING, Platform::WindowsX64, NOW),
    Err(Nothing::NotNewer)
  );
}

#[test]
fn the_channel_bridge_rc3_on_stable_once_rc3_builds_follow_test() {
  use super::policy::offered_for;
  // rc.3 is listed on stable once; rc.4 on test.
  let f = feed(vec![
    release(LATER, "test"),
    release(NEXT, "stable"),
    release(RUNNING, "stable"),
  ]);
  // rc.2 builds follow stable: offered rc.3, never rc.4.
  assert_eq!(
    offered_for(&f, RUNNING, "stable", Platform::WindowsX64, NOW)
      .unwrap()
      .version,
    NEXT
  );
  // An rc.3 build compiled to follow test hears of rc.4.
  assert_eq!(
    offered_for(&f, NEXT, "test", Platform::WindowsX64, NOW)
      .unwrap()
      .version,
    LATER
  );
  // The same rc.3 built for stable does not.
  assert_eq!(
    offered_for(&f, NEXT, "stable", Platform::WindowsX64, NOW),
    Err(Nothing::NotNewer)
  );
}

#[test]
fn a_stale_list_installs_nothing() {
  let mut f = two();
  f.published = "2026-10-17T00:00:00Z".into();
  assert_eq!(
    offered(&f, RUNNING, Platform::WindowsX64, NOW),
    Err(Nothing::StaleList)
  );
  // 30 days exactly is still fresh.
  let fresh = f.published_unix() + policy::LIST_FRESH_DAYS * DAY;
  assert!(offered(&f, RUNNING, Platform::WindowsX64, fresh).is_ok());
  assert_eq!(
    offered(&f, RUNNING, Platform::WindowsX64, fresh + 1),
    Err(Nothing::StaleList)
  );
}

#[test]
fn an_unsafe_or_below_minimum_newest_is_refused_without_falling_back() {
  let mut f = feed(vec![
    release(LATER, "stable"),
    release(NEXT, "stable"),
    release(RUNNING, "stable"),
  ]);
  f.unsafe_versions = vec![UnsafeVersion {
    version: LATER.into(),
    reason: "broken".into(),
  }];
  assert!(crate::updates::check::assess(&f, RUNNING, "stable", NOW).is_err());
  assert!(matches!(
    offered(&f, RUNNING, Platform::WindowsX64, NOW),
    Err(Nothing::NotAllowed(w)) if w.contains("unsafe")
  ));
  let mut g = two();
  g.min_supported = Some("0.2.0".into());
  assert!(matches!(
    offered(&g, RUNNING, Platform::WindowsX64, NOW),
    Err(Nothing::NotAllowed(w)) if w.contains("minimum")
  ));
}

#[test]
fn exactly_one_installer_by_its_exact_name() {
  let mut f = two();
  f.releases[0].files.retain(|x| !x.name.ends_with(".exe"));
  assert!(matches!(
    offered(&f, RUNNING, Platform::WindowsX64, NOW),
    Err(Nothing::NotAllowed(_))
  ));
  // A look-alike name for another version is not picked.
  let mut g = two();
  g.releases[0].files[0].name = "6529-Desktop_0.1.0-rc.9_windows-x64-setup.exe".into();
  assert!(offered(&g, RUNNING, Platform::WindowsX64, NOW).is_err());
  // Two files with the name: none.
  let mut h = two();
  let dup = h.releases[0].files[0].clone();
  h.releases[0].files.push(dup);
  #[cfg(feature = "rehearsal")]
  assert!(matches!(
    offered(&h, RUNNING, Platform::WindowsX64, NOW),
    Err(Nothing::NotAllowed(_))
  ));
  #[cfg(not(feature = "rehearsal"))]
  assert!(offered(&h, "0.1.0-rc.2", Platform::WindowsX64, NOW).is_err());
}

#[test]
fn going_back_only_to_an_adjacent_allowed_release() {
  let f = feed(vec![
    release(LATER, "stable"),
    release(NEXT, "stable"),
    release(RUNNING, "stable"),
  ]);
  assert_eq!(
    offered(&f, RUNNING, Platform::WindowsX64, NOW)
      .unwrap()
      .back,
    Back::Between
  );
  assert_eq!(
    offered(&f, NEXT, Platform::WindowsX64, NOW).unwrap().back,
    Back::Yes
  );
  let mut g = two();
  g.unsafe_versions = vec![UnsafeVersion {
    version: RUNNING.into(),
    reason: "bad".into(),
  }];
  assert_eq!(
    offered(&g, RUNNING, Platform::WindowsX64, NOW)
      .unwrap()
      .back,
    Back::NotAllowed
  );
  assert!(!may_go_back(&two(), RUNNING, RUNNING));
  assert!(between(&two(), "x", NEXT));
}

#[test]
fn the_validators_going_back_vectors_pass() {
  let v: serde_json::Value =
    serde_json::from_str(include_str!("testdata/validator-back.json")).unwrap();
  let cases = v["cases"].as_array().unwrap();
  assert_eq!(cases.len(), 88);
  for c in cases {
    let i = &c["input"];
    let strs = |k: &str| -> Vec<String> {
      i[k]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect()
    };
    let mut f = feed(
      strs("releases")
        .iter()
        .map(|r| release(r, "stable"))
        .collect(),
    );
    f.unsafe_versions = strs("unsafe_versions")
      .into_iter()
      .map(|version| UnsafeVersion {
        version,
        reason: "x".into(),
      })
      .collect();
    let got = back_rule(
      &f,
      i["current"].as_str().unwrap(),
      i["latest"].as_str().unwrap(),
      i["may_go_back"].as_bool().unwrap(),
    );
    let want = match c["expect"].as_str().unwrap() {
      "yes" => Back::Yes,
      "between" => Back::Between,
      "not_allowed" => Back::NotAllowed,
      other => panic!("{other}"),
    };
    assert_eq!(got, want, "{}", c["id"]);
  }
}

// ---- the state machine ----

// These pure state-machine and copy tests use literal rc.2/rc.3 text.
// Supply their historical plan directly in a rehearsal, where production
// versions are deliberately invisible to offered().
#[cfg(feature = "rehearsal")]
fn plan(urgent: bool) -> Plan {
  let from = release("0.1.0-rc.2", "stable");
  let next = release("0.1.0-rc.3", "stable");
  Plan {
    from: from.version,
    version: next.version,
    file: next.files[0].clone(),
    from_file: Some(from.files[0].clone()),
    back: Back::Yes,
    urgent,
  }
}

#[cfg(not(feature = "rehearsal"))]
fn plan(urgent: bool) -> Plan {
  let mut p = offered(&two(), "0.1.0-rc.2", Platform::WindowsX64, NOW).unwrap();
  p.urgent = urgent;
  p
}

fn max_rng(n: u64) -> u64 {
  n - 1
}

fn zero_rng(_: u64) -> u64 {
  0
}

#[test]
fn a_normal_release_waits_30_minutes_to_12_hours_and_an_urgent_one_at_most_30() {
  for (rng, offset) in [
    (zero_rng as fn(u64) -> u64, NORMAL_DELAY.0),
    (max_rng, NORMAL_DELAY.1),
  ] {
    // 06:00 UTC: 12 hours later is still outside the vote hold.
    let t0 = NOW - 6 * 3600;
    let mut s = State::default();
    let mut r = rng;
    assert_eq!(
      s.on_plan(Some(&plan(false)), t0, false, &mut r),
      Step::Wait(t0 + offset)
    );
    assert_eq!(
      s.on_plan(Some(&plan(false)), t0 + offset - 1, false, &mut r),
      Step::Wait(t0 + offset)
    );
    assert_eq!(
      s.on_plan(Some(&plan(false)), t0 + offset, false, &mut r),
      Step::Download
    );
  }
  let mut s = State::default();
  assert_eq!(
    s.on_plan(Some(&plan(true)), NOW, false, &mut max_rng),
    Step::Wait(NOW + URGENT_DELAY.1)
  );
  // Seen as normal first, then marked urgent: within 30 minutes of first sight.
  let mut s = State::default();
  s.on_plan(Some(&plan(false)), NOW, false, &mut max_rng);
  assert_eq!(
    s.on_plan(Some(&plan(true)), NOW + 60, false, &mut max_rng),
    Step::Wait(NOW + URGENT_DELAY.1)
  );
}

#[test]
fn nothing_starts_by_itself_in_the_validators_vote_hold() {
  use super::machine::{hold_end, in_hold};
  let midnight = NOW - NOW % DAY + DAY;
  assert!(!in_hold(midnight - 45 * 60 - 1));
  assert!(in_hold(midnight - 45 * 60));
  assert!(in_hold(midnight + 2 * 3600 - 1));
  assert!(!in_hold(midnight + 2 * 3600));
  assert_eq!(hold_end(midnight - 60), midnight + 2 * 3600);
  assert_eq!(hold_end(midnight + 60), midnight + 2 * 3600);
  // An urgent release due inside the hold waits for its end.
  let mut s = State::default();
  let at = midnight - 10 * 60;
  assert_eq!(
    s.on_plan(Some(&plan(true)), at, false, &mut zero_rng),
    Step::Wait(midnight + 2 * 3600)
  );
  assert_eq!(
    s.on_plan(Some(&plan(true)), midnight + 2 * 3600, false, &mut zero_rng),
    Step::Download
  );
  // "Update now" is not held.
  let mut t = State::default();
  assert_eq!(
    t.on_plan(Some(&plan(false)), at, true, &mut zero_rng),
    Step::Download
  );
  // Nor is a ready installer installed at quit inside it.
  t.downloaded(&plan(false), None);
  assert!(!t.installs_by_itself(at));
  assert!(t.installs_by_itself(midnight + 3 * 3600));
}

#[test]
fn checking_off_turns_automatic_installs_off_too() {
  let mut s = State {
    check: false,
    ..State::default()
  };
  assert!(matches!(
    s.on_plan(Some(&plan(true)), NOW + DAY, false, &mut zero_rng),
    Step::Nothing(_)
  ));
  s.downloaded(&plan(false), None);
  assert!(!s.installs_by_itself(NOW + 3 * 3600));
}

#[test]
fn off_downloads_nothing_by_itself_but_update_now_does() {
  let mut s = State {
    auto: false,
    ..State::default()
  };
  assert!(matches!(
    s.on_plan(Some(&plan(true)), NOW + DAY, false, &mut zero_rng),
    Step::Nothing(_)
  ));
  assert_eq!(
    s.on_plan(Some(&plan(false)), NOW, true, &mut zero_rng),
    Step::Download
  );
}

#[test]
fn a_failed_download_waits_one_to_two_hours() {
  let mut s = State::default();
  s.on_plan(Some(&plan(true)), NOW, false, &mut zero_rng);
  s.download_failed(NOW, &mut zero_rng);
  assert_eq!(
    s.on_plan(Some(&plan(true)), NOW + 10, false, &mut zero_rng),
    Step::Wait(NOW + RETRY.0)
  );
  assert_eq!(
    s.on_plan(Some(&plan(true)), NOW + RETRY.0, false, &mut zero_rng),
    Step::Download
  );
}

fn ready_state(p: &Plan) -> State {
  let mut s = State::default();
  s.on_plan(Some(p), NOW, true, &mut zero_rng);
  s.downloaded(p, None);
  s
}

#[test]
fn an_update_passes_its_probation() {
  let p = plan(false);
  let mut s = ready_state(&p);
  assert_eq!(s.on_plan(Some(&p), NOW, false, &mut zero_rng), Step::Ready);
  s.begin_install(&p, NOW).unwrap();
  assert!(matches!(s.phase, Phase::Installing { .. }));
  // Nothing else starts meanwhile.
  assert!(matches!(
    s.on_plan(Some(&p), NOW, true, &mut zero_rng),
    Step::Nothing(_)
  ));
  assert_eq!(s.on_start("0.1.0-rc.3", NOW + 60, true), Start::Watch);
  // Not healthy before ready + 2 minutes.
  assert!(!s.healthy("0.1.0-rc.3", NOW + 600, false));
  s.web_ready("0.1.0-rc.3", NOW + 70);
  assert!(!s.healthy("0.1.0-rc.3", NOW + 70 + HEALTHY_SECS - 1, false));
  assert!(s.healthy("0.1.0-rc.3", NOW + 70 + HEALTHY_SECS, false));
  assert_eq!(s.phase, Phase::Idle);
  assert_eq!(s.result.as_ref().unwrap().word, "UPDATED");
  assert!(s.ready.is_none());
}

#[test]
fn a_clean_quit_after_ready_is_healthy_too() {
  let p = plan(false);
  let mut s = ready_state(&p);
  s.begin_install(&p, NOW).unwrap();
  s.on_start("0.1.0-rc.3", NOW, true);
  assert!(!s.healthy("0.1.0-rc.3", NOW + 5, true), "not before ready");
  s.web_ready("0.1.0-rc.3", NOW + 5);
  assert!(s.healthy("0.1.0-rc.3", NOW + 6, true));
}

#[test]
fn an_install_that_did_not_take_three_times_is_refused() {
  let p = plan(false);
  let mut s = ready_state(&p);
  for n in 1..=MAX_TRIES {
    s.begin_install(&p, NOW).unwrap();
    assert_eq!(
      s.on_start("0.1.0-rc.2", NOW + 60, true),
      Start::InstallFailed
    );
    assert_eq!(s.result.as_ref().unwrap().word, "FAILED");
    if n < MAX_TRIES {
      assert!(!s.is_refused(&p));
      assert_eq!(s.on_plan(Some(&p), NOW, false, &mut zero_rng), Step::Ready);
    }
  }
  assert!(s.is_refused(&p));
  assert!(s.begin_install(&p, NOW).is_none());
  assert!(matches!(
    s.on_plan(Some(&p), NOW + DAY, true, &mut zero_rng),
    Step::Nothing(_)
  ));
  // A new file for the same version (re-signed release) is offered again.
  let mut q = p.clone();
  q.file.sha256 = "f".repeat(64);
  assert_eq!(
    s.on_plan(Some(&q), NOW + DAY, true, &mut zero_rng),
    Step::Download
  );
}

#[test]
fn a_release_that_keeps_failing_to_start_goes_back_once() {
  let p = plan(false);
  let mut s = ready_state(&p);
  s.begin_install(&p, NOW).unwrap();
  assert_eq!(s.on_start("0.1.0-rc.3", NOW, true), Start::Watch);
  for _ in 1..MAX_LAUNCHES {
    assert_eq!(s.on_start("0.1.0-rc.3", NOW, true), Start::Watch);
  }
  assert_eq!(
    s.on_start("0.1.0-rc.3", NOW, true),
    Start::GoBack {
      to: "0.1.0-rc.2".into()
    }
  );
  assert!(s.is_refused(&p));
  assert!(matches!(s.phase, Phase::GoingBack { .. }));
  // Before the previous release starts, no page can finish the rollback.
  s.web_ready(&p.from, NOW);
  assert!(!s.healthy(&p.from, NOW, true));
  assert_eq!(s.on_start(&p.from, NOW + 60, true), Start::Watch);
  s.web_ready(&p.version, NOW + 60);
  assert!(!s.healthy(&p.from, NOW + 61, true));
  assert!(s.result.is_none());
  s.web_ready(&p.from, NOW + 62);
  assert!(!s.healthy(&p.version, NOW + 63, true));
  assert!(s.healthy(&p.from, NOW + 63, true));
  assert_eq!(s.result.as_ref().unwrap().word, "ROLLED_BACK");
  assert_eq!(s.result.as_ref().unwrap().version, p.version);
  assert_eq!(s.phase, Phase::Idle);
  assert!(matches!(
    s.on_plan(Some(&p), NOW, true, &mut zero_rng),
    Step::Nothing(_)
  ));
}

#[test]
fn a_failed_recovery_never_exchanges_the_apps_again() {
  let p = plan(false);
  let mut s = ready_state(&p);
  s.begin_install(&p, NOW).unwrap();
  for _ in 0..=MAX_LAUNCHES {
    s.on_start(&p.version, NOW, true);
  }
  for attempt in 1..=MAX_LAUNCHES {
    let at = NOW + u64::from(attempt) * DAY;
    assert_eq!(s.on_start(&p.from, at, true), Start::Watch);
    assert!(!s.healthy(&p.from, at, true));
    assert!(s.result.is_none());
    s.web_ready(&p.from, at);
    // A crash after the page loaded loses that run's readiness.
    s = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
  }
  assert!(matches!(
    s.on_start(&p.from, NOW + 4 * DAY, true),
    Start::StuckOnProbation(_)
  ));
  assert_eq!(s.phase, Phase::Idle);
  assert_eq!(s.refused.len(), 1);
  assert!(s.is_refused(&p));
  assert_eq!(s.result.as_ref().unwrap().word, "FAILED");
  assert_eq!(s.result.unwrap().version, p.version);
}

#[test]
fn without_a_way_back_a_failing_release_stays_and_says_so() {
  for (back, at_hand) in [
    (Back::Yes, false),
    (Back::Between, true),
    (Back::NotAllowed, true),
  ] {
    let mut p = plan(false);
    p.back = back;
    let mut s = ready_state(&p);
    s.begin_install(&p, NOW).unwrap();
    for _ in 0..MAX_LAUNCHES {
      s.on_start("0.1.0-rc.3", NOW, at_hand);
    }
    assert!(matches!(
      s.on_start("0.1.0-rc.3", NOW, at_hand),
      Start::StuckOnProbation(_)
    ));
    assert_eq!(s.phase, Phase::Idle);
    assert_eq!(s.result.as_ref().unwrap().word, "FAILED");
  }
}

#[test]
fn a_way_back_that_does_not_take_is_failed_not_retried() {
  let p = plan(false);
  let mut s = ready_state(&p);
  s.begin_install(&p, NOW).unwrap();
  for _ in 0..=MAX_LAUNCHES {
    s.on_start("0.1.0-rc.3", NOW, true);
  }
  assert!(matches!(s.phase, Phase::GoingBack { .. }));
  assert_eq!(s.on_start("0.1.0-rc.3", NOW, true), Start::Nothing);
  assert_eq!(s.result.as_ref().unwrap().word, "FAILED");
  assert_eq!(s.phase, Phase::Idle);
}

#[test]
fn the_state_on_disk_reads_back_and_defaults_to_on() {
  let p = plan(false);
  let mut s = ready_state(&p);
  s.begin_install(&p, NOW).unwrap();
  let j = serde_json::to_string(&s).unwrap();
  assert_eq!(serde_json::from_str::<State>(&j).unwrap(), s);
  let empty: State = serde_json::from_str("{}").unwrap();
  assert!(empty.auto);
  assert_eq!(empty, State::default());
}

/// xorshift64*: reproducible randomness for the fuzz.
struct Rng(u64);
impl Rng {
  fn next(&mut self) -> u64 {
    self.0 ^= self.0 >> 12;
    self.0 ^= self.0 << 25;
    self.0 ^= self.0 >> 27;
    self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
  }
  fn below(&mut self, n: u64) -> u64 {
    if n == 0 {
      0
    } else {
      self.next() % n
    }
  }
}

#[test]
fn fuzz_the_state_machine() {
  let versions = ["0.1.0-rc.2", "0.1.0-rc.3", "0.1.0-rc.4"];
  // The installer bytes and their hashes are identical across all 79,800 steps.
  let template = plan(false);
  for seed in 1..400u64 {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut s = State::default();
    let mut now = NOW;
    let mut running = versions[0].to_string();
    let mut downloads_of_refused = 0;
    for _ in 0..200 {
      now += r.below(6 * 3600);
      let from = running.clone();
      let to_ix = r.below(3) as usize;
      let mut p = template.clone();
      p.urgent = r.below(4) == 0;
      p.from = from.clone();
      p.version = versions[to_ix].to_string();
      p.file.sha256 = format!("{:064x}", r.below(3));
      p.back = [Back::Yes, Back::Between, Back::NotAllowed][r.below(3) as usize];
      let event = r.below(9);
      let mut rand = |n: u64| r.below(n);
      match event {
        0 | 1 => {
          let refused = s.is_refused(&p);
          let st = s.on_plan(Some(&p), now, rand(5) == 0, &mut rand);
          if st == Step::Download && refused {
            downloads_of_refused += 1;
          }
          if let Step::Wait(t) = st {
            assert!(t > now && t <= now + NORMAL_DELAY.1 + RETRY.1);
          }
        }
        2 => {
          s.on_plan(None, now, false, &mut rand);
        }
        3 => {
          if s.phase == Phase::Idle && !s.is_refused(&p) {
            s.downloaded(&p, None);
          }
        }
        4 => s.download_failed(now, &mut rand),
        5 => {
          if s.begin_install(&p, now).is_some() && rand(2) == 0 {
            running = p.version.clone();
          }
        }
        6 => {
          let st = s.on_start(&running, now, rand(2) == 0);
          if let Start::GoBack { to } = st {
            if rand(2) == 0 {
              running = to;
            } else {
              s.go_back_failed(now, "fuzz");
            }
          }
        }
        7 => s.web_ready(&running, now),
        _ => {
          s.healthy(&running, now, rand(2) == 0);
        }
      }
      // Invariants.
      assert_eq!(
        downloads_of_refused, 0,
        "seed {seed}: a refused file was downloaded"
      );
      for t in &s.tries {
        assert!(t.count <= MAX_TRIES, "seed {seed}");
      }
      assert!(s.refused.len() <= 32);
      match &s.phase {
        Phase::Installing { from, to, .. } | Phase::Watching { from, to, .. } => {
          assert_ne!(from, to, "seed {seed}");
        }
        Phase::GoingBack { .. } | Phase::Idle => {}
      }
      if let Phase::Watching { launches, .. } = s.phase {
        assert!(launches <= MAX_LAUNCHES, "seed {seed}");
      }
      let j = serde_json::to_string(&s).unwrap();
      assert_eq!(serde_json::from_str::<State>(&j).unwrap(), s);
    }
  }
}

// ---- download ----

/// A local HTTP server: `answer(index, request head)` is the response.
fn serve(answer: impl Fn(usize, &str) -> Vec<u8> + Send + 'static) -> (String, Arc<AtomicUsize>) {
  let l = TcpListener::bind("127.0.0.1:0").unwrap();
  let base = format!("http://{}", l.local_addr().unwrap());
  let hits = Arc::new(AtomicUsize::new(0));
  let h = hits.clone();
  std::thread::spawn(move || {
    for s in l.incoming() {
      let Ok(mut s) = s else { continue };
      let i = h.fetch_add(1, Ordering::SeqCst);
      let mut buf = [0u8; 8192];
      let n = s.read(&mut buf).unwrap_or(0);
      let head = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
      let _ = s.write_all(&answer(i, &head));
    }
  });
  (base, hits)
}

fn ok(body: &[u8]) -> Vec<u8> {
  let mut r = format!(
    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
    body.len()
  )
  .into_bytes();
  r.extend_from_slice(body);
  r
}

/// An answer to a `Range: bytes=n-` request: 206 from `n`.
fn ranged(head: &str, body: &[u8]) -> Vec<u8> {
  let from = head
    .lines()
    .find_map(|l| l.strip_prefix("range: bytes="))
    .and_then(|v| {
      v.trim_end_matches('-')
        .trim()
        .trim_end_matches('-')
        .parse::<usize>()
        .ok()
    });
  match from {
    Some(n) if n < body.len() => {
      let mut r = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {n}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len() - 1,
        body.len(),
        body.len() - n
      )
      .into_bytes();
      r.extend_from_slice(&body[n..]);
      r
    }
    _ => ok(body),
  }
}

fn redirect(to: &str) -> Vec<u8> {
  format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    .into_bytes()
}

const QUICK: Downloader = Downloader {
  https_only: false,
  pauses: [Duration::from_millis(10), Duration::from_millis(20)],
  attempt_timeout: Duration::from_secs(20),
  stall: Duration::from_secs(5),
};

fn temp(name: &str) -> PathBuf {
  let d = std::env::temp_dir().join(format!("desktop-auto-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&d);
  d
}

#[test]
fn a_download_is_checked_against_the_list_and_renamed_into_place() {
  let body = installer_bytes("x");
  let f = file("a.exe", &body);
  let b2 = body.clone();
  let (base, _) = serve(move |_, _| ok(&b2));
  let dir = temp("dl-ok");
  let mut seen = 0;
  let p = QUICK
    .fetch(&format!("{base}/f"), &dir, &f, &mut |have, total| {
      assert!(have <= total);
      seen = have;
    })
    .unwrap();
  assert_eq!(p, dir.join("a.exe"));
  assert_eq!(std::fs::read(&p).unwrap(), body);
  assert_eq!(seen, f.size);
  assert!(!dir.join("a.exe.part").exists() && !dir.join("partial.json").exists());
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_interrupted_download_resumes_with_a_range() {
  let body = installer_bytes("resume");
  let f = file("r.exe", &body);
  let b2 = body.clone();
  let ranges = Arc::new(Mutex::new(Vec::new()));
  let seen = ranges.clone();
  let (base, hits) = serve(move |i, head| {
    seen.lock().unwrap().push(head.contains("range: bytes="));
    if i == 0 {
      // Promise everything, send half, close.
      let mut r = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        b2.len()
      )
      .into_bytes();
      r.extend_from_slice(&b2[..b2.len() / 2]);
      r
    } else {
      ranged(head, &b2)
    }
  });
  let dir = temp("dl-resume");
  let p = QUICK
    .fetch(&format!("{base}/f"), &dir, &f, &mut |_, _| {})
    .unwrap();
  #[cfg(target_os = "linux")]
  {
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
      std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
      0o600
    );
  }
  assert_eq!(std::fs::read(p).unwrap(), body);
  assert_eq!(hits.load(Ordering::SeqCst), 2);
  assert_eq!(*ranges.lock().unwrap(), vec![false, true]);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_partial_file_of_another_download_is_not_resumed() {
  let body = installer_bytes("fresh");
  let f = file("n.exe", &body);
  let dir = temp("dl-stale-part");
  std::fs::create_dir_all(&dir).unwrap();
  std::fs::write(dir.join("n.exe.part"), b"junk from another file").unwrap();
  std::fs::write(
    dir.join("partial.json"),
    br#"{"name":"n.exe","size":1,"sha256":"00"}"#,
  )
  .unwrap();
  let b2 = body.clone();
  let (base, _) = serve(move |_, head| {
    assert!(
      !head.contains("range:"),
      "no range for a stale partial file"
    );
    ok(&b2)
  });
  let p = QUICK
    .fetch(&format!("{base}/f"), &dir, &f, &mut |_, _| {})
    .unwrap();
  assert_eq!(std::fs::read(p).unwrap(), body);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn more_bytes_than_listed_are_refused() {
  let body = installer_bytes("big");
  let mut f = file("b.exe", &body);
  f.size -= 1;
  let b2 = body.clone();
  let (base, _) = serve(move |_, _| ok(&b2));
  let dir = temp("dl-big");
  assert_eq!(
    QUICK.fetch(&format!("{base}/f"), &dir, &f, &mut |_, _| {}),
    Err(DlError::TooLarge)
  );
  assert!(!dir.join("b.exe").exists() && !dir.join("b.exe.part").exists());
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_wrong_hash_is_downloaded_once_more_then_deleted() {
  let body = installer_bytes("good");
  let f = file("h.exe", &body);
  let bad = installer_bytes("evil");
  let bad = bad[..body.len()].to_vec();
  let (base, hits) = serve(move |_, _| ok(&bad));
  let dir = temp("dl-hash");
  assert_eq!(
    QUICK.fetch(&format!("{base}/f"), &dir, &f, &mut |_, _| {}),
    Err(DlError::Mismatch)
  );
  assert_eq!(hits.load(Ordering::SeqCst), 2);
  assert!(!dir.join("h.exe").exists() && !dir.join("h.exe.part").exists());
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn redirects_are_followed_only_to_allowed_addresses_and_only_three() {
  let body = installer_bytes("redir");
  let f = file("d.exe", &body);
  let b2 = body.clone();
  let base = Arc::new(Mutex::new(String::new()));
  let b = base.clone();
  let (url, _) = serve(move |_, head| {
    if head.starts_with("get /start ") {
      redirect("/storage/d.exe?X-Amz-Signature=secret")
    } else {
      let _ = &b;
      ok(&b2)
    }
  });
  *base.lock().unwrap() = url.clone();
  let dir = temp("dl-redir");
  assert!(QUICK
    .fetch(&format!("{url}/start"), &dir, &f, &mut |_, _| {})
    .is_ok());
  // To a host that is not allowed (plain http elsewhere; the app allows
  // https only).
  let (evil, _) = serve(|_, _| redirect("http://downloads.example.invalid/d.exe"));
  let e = QUICK
    .fetch(
      &format!("{evil}/start"),
      &temp("dl-evil"),
      &f,
      &mut |_, _| {},
    )
    .unwrap_err();
  assert!(
    matches!(e, DlError::NotAllowed(ref u) if !u.contains('?')),
    "{e:?}"
  );
  // A loop.
  let (lp, _) = serve(|_, _| redirect("/again"));
  assert!(matches!(
    QUICK.fetch(&format!("{lp}/x"), &temp("dl-loop"), &f, &mut |_, _| {}),
    Err(DlError::NotAllowed(_))
  ));
  // Only a rehearsal build may fetch over plain HTTP on loopback.
  let local = temp("dl-http");
  let result = Downloader::RELEASE.fetch(&format!("{url}/start"), &local, &f, &mut |_, _| {});
  if crate::updates::REHEARSAL {
    result.unwrap();
    assert_eq!(std::fs::read(local.join("d.exe")).unwrap(), body);
  } else {
    assert!(matches!(result, Err(DlError::NotAllowed(_))));
  }
  let _ = std::fs::remove_dir_all(&local);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_file_fails_after_three_idle_attempts() {
  let f = file("m.exe", b"x");
  let (base, hits) = serve(|_, _| {
    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
  });
  let e = QUICK
    .fetch(&format!("{base}/f"), &temp("dl-404"), &f, &mut |_, _| {})
    .unwrap_err();
  assert_eq!(e, DlError::Network("HTTP 404".into()));
  assert_eq!(hits.load(Ordering::SeqCst), 3);
}

#[test]
fn addresses_and_names() {
  assert_eq!(
    download_url(
      "https://6529.io/desktop/releases.json",
      "0.1.0-rc.3",
      "6529-Desktop_0.1.0-rc.3_windows-x64-setup.exe"
    )
    .unwrap(),
    "https://6529.io/desktop/download/0.1.0-rc.3/6529-Desktop_0.1.0-rc.3_windows-x64-setup.exe"
  );
  assert!(download_url(
    "https://6529.io/desktop/releases.json",
    "0.1.0-rc.3",
    "../x"
  )
  .is_none());
  assert!(download_url("https://6529.io/desktop/releases.json", "../..", "a.exe").is_none());
  assert!(
    !safe_name(".hidden") && !safe_name("a/b") && !safe_name("a b") && safe_name("SHA256SUMS")
  );
  assert_eq!(resolve("https://a.io/x/y", "/z"), "https://a.io/z");
  assert_eq!(resolve("https://a.io/x/y", "//b.io/z"), "https://b.io/z");
  assert_eq!(resolve("https://a.io/x/y", "z"), "https://a.io/x/z");
  assert_eq!(
    resolve("https://a.io/x/y", "https://c.io/q"),
    "https://c.io/q"
  );
}

// ---- the OS check's rule ----

#[test]
fn only_6529_as_signer() {
  assert!(signed_by_6529(Ok(SIGNER.into())).is_ok());
  assert!(signed_by_6529(Ok("6529 Collection LLC ".into())).is_err());
  assert!(signed_by_6529(Ok("Someone Else".into())).is_err());
  assert!(signed_by_6529(Err("the installer has no signature".into())).is_err());
}

#[cfg(windows)]
#[test]
fn windows_refuses_an_unsigned_file() {
  let dir = temp("unsigned");
  std::fs::create_dir_all(&dir).unwrap();
  let p = dir.join("fake-setup.exe");
  let mut bytes = b"MZ".to_vec();
  bytes.extend(vec![0u8; 4096]);
  std::fs::write(&p, bytes).unwrap();
  let e = super::osverify::windows::authenticode_signer(&p).unwrap_err();
  assert!(
    e.contains("no signature") || e.contains("doesn't trust"),
    "{e}"
  );
  assert!(signed_by_6529(super::osverify::windows::authenticode_signer(&p)).is_err());
  let _ = std::fs::remove_dir_all(&dir);
}

/// A real signed installer and a file signed by someone else, by hand:
/// `DESKTOP_SIGNED_INSTALLER=<6529-signed .exe> DESKTOP_OTHER_SIGNED=<.exe
/// signed by another publisher> cargo test --lib -- --ignored
/// windows_checks_real_signatures --nocapture`.
#[cfg(windows)]
#[test]
#[ignore]
fn windows_checks_real_signatures() {
  use super::osverify::windows::authenticode_signer;
  let ours = std::env::var("DESKTOP_SIGNED_INSTALLER").expect("DESKTOP_SIGNED_INSTALLER");
  let got = authenticode_signer(Path::new(&ours));
  println!("{ours}: {got:?}");
  assert!(signed_by_6529(got).is_ok());
  // With revocation checked (soft fail offline): subject and issuer.
  let full = super::osverify::windows::authenticode(Path::new(&ours));
  println!("{ours}: {full:?}");
  let full = full.unwrap();
  assert_eq!(full.name, SIGNER);
  assert!(
    full.subject.contains("6529 Collection LLC"),
    "{}",
    full.subject
  );
  assert!(!full.issuer.is_empty());
  let own = full.clone();
  assert!(super::osverify::same_signer(Ok(full), &own).is_ok());
  if let Ok(other) = std::env::var("DESKTOP_OTHER_SIGNED") {
    let got = authenticode_signer(Path::new(&other));
    println!("{other}: {got:?}");
    assert!(got.is_ok(), "trusted, but by someone else");
    assert!(signed_by_6529(got).is_err());
  }
}

// ---- the whole run, with fakes ----

struct FakeCheck {
  installer_ok: bool,
  build_ok: bool,
}

impl FileCheck for FakeCheck {
  fn installer(&self, _: &Path) -> Result<(), String> {
    if self.installer_ok {
      Ok(())
    } else {
      Err("it is signed by \"Someone Else\", not \"6529 Collection LLC\"".into())
    }
  }
  fn running_build(&self) -> Result<(), String> {
    if self.build_ok {
      Ok(())
    } else {
      Err("this build is not 6529's signed release".into())
    }
  }
}

#[derive(Default)]
struct FakeApply {
  installs: Mutex<Vec<(PathBuf, String, bool)>>,
  backs: Mutex<Vec<(Option<PathBuf>, String)>>,
  fail: bool,
  location_ok: bool,
  mac_version: Option<&'static str>,
  #[cfg(windows)]
  check_sharing: bool,
}

impl Apply for FakeApply {
  fn verify_bundle(&self, version: &str) -> Result<(), String> {
    if self.mac_version.is_some_and(|v| v != version) {
      return Err("unexpected bundle version".into());
    }
    Ok(())
  }

  fn can_install(&self) -> Result<(), String> {
    if self.location_ok {
      Ok(())
    } else {
      Err("move it to Applications".into())
    }
  }
  fn install(
    &self,
    installer: &Path,
    plan: &super::policy::Plan,
    relaunch: bool,
    permitted: &mut dyn FnMut() -> bool,
  ) -> Result<(), String> {
    self.verify_bundle(&plan.from)?;
    if !permitted() {
      return Err("paused".into());
    }
    let version = plan.version.as_str();
    #[cfg(windows)]
    if self.check_sharing {
      assert_installer_held(installer);
    }
    self
      .installs
      .lock()
      .unwrap()
      .push((installer.to_path_buf(), version.into(), relaunch));
    if self.fail {
      Err("the installer couldn't start".into())
    } else {
      Ok(())
    }
  }
  fn go_back(
    &self,
    installer: Option<&Path>,
    version: &str,
    _files: Option<super::apply::Pair<'_>>,
  ) -> Result<(), String> {
    #[cfg(windows)]
    if self.check_sharing {
      assert_installer_held(installer.unwrap());
    }
    self
      .backs
      .lock()
      .unwrap()
      .push((installer.map(Path::to_path_buf), version.into()));
    if self.fail {
      return Err("could not reverse the exchange".into());
    }
    Ok(())
  }
  fn way_back_at_hand(
    &self,
    installer: Option<&Path>,
    _: &str,
    _files: Option<super::apply::Pair<'_>>,
  ) -> bool {
    installer.is_some() || self.mac_version.is_some()
  }
}

/// Serves the installers of `two()` under /desktop/download/<v>/<name>.
fn site() -> String {
  site_for(&two())
}

fn site_for(f: &Feed) -> String {
  let files: Vec<(String, Vec<u8>)> = f
    .releases
    .iter()
    .flat_map(|r| {
      let v = r.version.clone();
      r.files.iter().map(move |x| {
        (
          format!("/desktop/download/{}/{}", v, x.name).to_ascii_lowercase(),
          installer_bytes(&v),
        )
      })
    })
    .collect();
  let (base, _) = serve(move |_, head| {
    let path = head.split(' ').nth(1).unwrap_or("").to_string();
    match files.iter().find(|(p, _)| *p == path) {
      Some((_, b)) => ok(b),
      None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    }
  });
  format!("{base}/desktop/releases.json")
}

fn no_log(_: &str) {}

fn updater<'a>(dir: &Path, url: &str, check: &'a FakeCheck, apply: &'a FakeApply) -> Updater<'a> {
  Updater {
    data_dir: dir.to_path_buf(),
    stage_dir: dir.join("local"),
    list_url: url.to_string(),
    log: &no_log,
    running: RUNNING.into(),
    channel: "stable",
    platform: Some(Platform::WindowsX64),
    check,
    apply,
    downloader: QUICK,
  }
}

const GOOD: FakeCheck = FakeCheck {
  installer_ok: true,
  build_ok: true,
};

fn ok_apply() -> FakeApply {
  FakeApply {
    location_ok: true,
    ..FakeApply::default()
  }
}

#[cfg(windows)]
fn assert_installer_held(path: &Path) {
  use std::os::windows::fs::OpenOptionsExt;

  const DELETE: u32 = 0x0001_0000;
  const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
  const SHARING_VIOLATION: i32 = 32;
  drop(std::fs::File::open(path).unwrap());
  // Only request handles. No writes, renames or deletions.
  for result in [
    OpenOptions::new().write(true).open(path),
    OpenOptions::new().access_mode(DELETE).open(path),
    OpenOptions::new()
      .access_mode(DELETE)
      .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
      .open(path.parent().unwrap()),
  ] {
    assert_eq!(result.unwrap_err().raw_os_error(), Some(SHARING_VIOLATION));
  }
}

#[cfg(windows)]
#[test]
fn windows_holds_both_installers_through_launch_and_releases_them_afterwards() {
  let dir = temp("installer-handles");
  let apply = FakeApply {
    check_sharing: true,
    ..ok_apply()
  };
  let mut u = updater(&dir, "", &GOOD, &apply);
  let feed = two();
  let plan = u.plan(&feed, NOW).unwrap();
  let old = Ready::of(RUNNING, plan.from_file.as_ref().unwrap());
  let staged = dir.join("local/update/download").join(&plan.file.name);
  let backup = dir.join("local/update/way-back").join(&old.name);
  for (path, version) in [(&staged, NEXT), (&backup, RUNNING)] {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, installer_bytes(version)).unwrap();
  }
  let mut state = State::default();
  state.downloaded(&plan, Some(old));
  u.save(&state).unwrap();
  assert_eq!(u.install(&feed, NOW, true).unwrap(), NEXT);
  drop(OpenOptions::new().write(true).open(&staged).unwrap());
  u.running = NEXT.into();
  for _ in 0..MAX_LAUNCHES {
    assert_eq!(u.at_start(Some(&feed), NOW), Ok(false));
  }
  assert_eq!(u.at_start(Some(&feed), NOW), Ok(true));
  assert_eq!(apply.installs.lock().unwrap().len(), 1);
  assert_eq!(apply.backs.lock().unwrap().len(), 1);
  drop(OpenOptions::new().write(true).open(&backup).unwrap());
  std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(windows)]
#[test]
fn windows_skips_launch_when_an_installer_is_still_open_for_writing() {
  let dir = temp("installer-busy");
  let apply = ok_apply();
  let u = updater(&dir, "", &GOOD, &apply);
  let mut feed = two();
  feed.min_supported = Some(NEXT.into());
  let plan = u.plan(&feed, NOW).unwrap();
  assert_ne!(plan.back, Back::Yes);
  let staged = dir.join("local/update/download").join(&plan.file.name);
  std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
  std::fs::write(&staged, installer_bytes(NEXT)).unwrap();
  let mut state = State::default();
  state.downloaded(&plan, None);
  u.save(&state).unwrap();
  let writer = OpenOptions::new().write(true).open(&staged).unwrap();
  let error = u.install(&feed, NOW, false).unwrap_err();
  assert!(error.contains("lock the installer"), "{error}");
  assert!(apply.installs.lock().unwrap().is_empty());
  assert_eq!(u.load().phase, Phase::Idle);
  drop(writer);
  u.save(&state).unwrap();
  assert_eq!(u.install(&feed, NOW, false).unwrap(), NEXT);
  std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "rehearsal")]
#[test]
fn rehearsal_installs_only_a_rehearsal_release_even_with_a_newer_production_release() {
  let dir = temp("run-rehearsal");
  let apply = ok_apply();
  let mut list = two();
  list.releases.insert(0, release("0.1.0-rc.7", "stable"));
  // The local site serves only the two rehearsal installers.
  let url = site();
  let u = updater(&dir, &url, &GOOD, &apply);
  let production = feed(vec![
    release("0.1.0-rc.7", "stable"),
    release("0.1.0-rc.6", "stable"),
  ]);
  assert_eq!(
    offered(&production, "0.1.0-rc.6", Platform::WindowsX64, NOW),
    Err(Nothing::Unlisted)
  );
  assert_eq!(
    u.facts(Some(&list), None, None, None, NOW).newer,
    Some(("0.0.900-rehearsal.3".into(), false))
  );
  assert!(matches!(
    u.on_list(&list, NOW, true, &mut zero_rng, &mut |_, _| {}),
    Outcome::Ready(ref r) if r.version == "0.0.900-rehearsal.3"
  ));
  assert_eq!(u.install(&list, NOW, true).unwrap(), "0.0.900-rehearsal.3");
  let calls = apply.installs.lock().unwrap();
  assert_eq!(calls.len(), 1);
  assert_eq!(calls[0].1, "0.0.900-rehearsal.3");
  assert!(calls[0]
    .0
    .ends_with("6529-Desktop_0.0.900-rehearsal.3_windows-x64-setup.exe"));
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rc2_to_rc3_downloads_installs_watches_and_passes() {
  let dir = temp("run-ok");
  let url = site();
  let apply = ok_apply();
  let u = updater(&dir, &url, &GOOD, &apply);
  let f = two();
  // Update now.
  let out = u.on_list(&f, NOW, true, &mut zero_rng, &mut |_, _| {});
  assert!(
    matches!(out, Outcome::Ready(ref r) if r.version == NEXT),
    "{out:?}"
  );
  // The way back (rc.2's installer) is kept and checked.
  let s = u.load();
  assert_eq!(s.way_back.as_ref().unwrap().version, RUNNING);
  assert!(dir
    .join("local/update/way-back")
    .join(&s.way_back.unwrap().name)
    .is_file());
  assert_eq!(u.install(&f, NOW, true).unwrap(), NEXT);
  let calls = apply.installs.lock().unwrap().clone();
  assert_eq!(calls.len(), 1);
  assert!(
    calls[0]
      .0
      .ends_with(format!("6529-Desktop_{NEXT}_windows-x64-setup.exe"))
      && calls[0].2
  );
  assert!(matches!(u.load().phase, Phase::Installing { .. }));
  // The new release starts.
  let new = Updater {
    running: NEXT.into(),
    ..updater(&dir, &url, &GOOD, &apply)
  };
  assert_eq!(new.at_start(Some(&f), NOW + 30), Ok(false));
  new.web_ready(NOW + 40);
  assert!(new.healthy(NOW + 40 + HEALTHY_SECS, false));
  assert_eq!(new.load().result.unwrap().word, "UPDATED");
  assert!(!dir.join("local/update/way-back").exists());
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_wrong_signer_or_an_unsigned_build_installs_nothing() {
  let url = site();
  let f = two();
  let apply = ok_apply();
  let bad_file = FakeCheck {
    installer_ok: false,
    build_ok: true,
  };
  let dir = temp("run-signer");
  let u = updater(&dir, &url, &bad_file, &apply);
  let out = u.on_list(&f, NOW, true, &mut zero_rng, &mut |_, _| {});
  assert!(
    matches!(out, Outcome::Failed(ref w) if w.contains("Someone Else")),
    "{out:?}"
  );
  assert!(!dir
    .join(format!(
      "local/update/download/6529-Desktop_{NEXT}_windows-x64-setup.exe"
    ))
    .exists());
  assert!(u.install(&f, NOW, true).is_err());
  let dev = FakeCheck {
    installer_ok: true,
    build_ok: false,
  };
  let dir2 = temp("run-dev");
  let u2 = updater(&dir2, &url, &dev, &apply);
  let out = u2.on_list(&f, NOW, true, &mut zero_rng, &mut |_, _| {});
  assert!(
    matches!(out, Outcome::Failed(ref w) if w.contains("does not update itself")),
    "{out:?}"
  );
  assert!(apply.installs.lock().unwrap().is_empty());
  let _ = std::fs::remove_dir_all(&dir);
  let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn a_held_download_is_rechecked_even_with_automatic_install_off() {
  let dir = temp("recheck-ready");
  let apply = ok_apply();
  let u = updater(&dir, &site(), &GOOD, &apply);
  let list = two();
  u.set_switches(None, Some(false)).unwrap();
  let Outcome::Ready(ready) = u.on_list(&list, NOW, true, &mut zero_rng, &mut |_, _| {}) else {
    panic!("expected a checked download");
  };
  let path = dir.join("local/update/download").join(ready.name);
  let mut changed = std::fs::read(&path).unwrap();
  changed[0] ^= 1;
  std::fs::write(&path, changed).unwrap();
  let result = u.on_list(&list, NOW + 1, false, &mut zero_rng, &mut |_, _| {});
  assert!(matches!(result, Outcome::Failed(ref why) if why.contains("changed")));
  assert!(u.load().ready.is_none());
  assert!(apply.installs.lock().unwrap().is_empty());
  assert!(matches!(
    u.on_list(&list, NOW + 2, true, &mut zero_rng, &mut |_, _| {}),
    Outcome::Ready(_)
  ));
  std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_tampered_download_is_caught_again_before_install() {
  let dir = temp("run-tamper");
  let url = site();
  let apply = ok_apply();
  let u = updater(&dir, &url, &GOOD, &apply);
  let f = two();
  u.on_list(&f, NOW, true, &mut zero_rng, &mut |_, _| {});
  let p = dir.join(format!(
    "local/update/download/6529-Desktop_{NEXT}_windows-x64-setup.exe"
  ));
  let mut b = std::fs::read(&p).unwrap();
  b[0] ^= 1;
  std::fs::write(&p, b).unwrap();
  assert!(u.install(&f, NOW, true).unwrap_err().contains("changed"));
  assert!(apply.installs.lock().unwrap().is_empty());
  assert_eq!(u.load().phase, Phase::Idle);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nothing_for_a_downgrade_an_unsafe_release_or_a_stale_list() {
  let dir = temp("run-nothing");
  let url = site();
  let apply = ok_apply();
  let u = Updater {
    running: NEXT.into(),
    ..updater(&dir, &url, &GOOD, &apply)
  };
  let f = two();
  assert!(matches!(
    u.on_list(&f, NOW, true, &mut zero_rng, &mut |_, _| {}),
    Outcome::Nothing(_)
  ));
  let u2 = updater(&dir, &url, &GOOD, &apply);
  let mut g = two();
  g.unsafe_versions = vec![UnsafeVersion {
    version: NEXT.into(),
    reason: "x".into(),
  }];
  assert!(matches!(
    u2.on_list(&g, NOW, true, &mut zero_rng, &mut |_, _| {}),
    Outcome::Nothing(ref w) if w.contains("unsafe")
  ));
  assert!(matches!(
    u2.on_list(&f, NOW + 31 * DAY, true, &mut zero_rng, &mut |_, _| {}),
    Outcome::Nothing(ref w) if w.contains("30 days")
  ));
  assert!(apply.installs.lock().unwrap().is_empty());
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_installer_that_does_not_start_counts_a_try_and_a_bad_location_installs_nothing() {
  let dir = temp("run-applyfail");
  let url = site();
  let apply = FakeApply {
    fail: true,
    location_ok: true,
    ..FakeApply::default()
  };
  let u = updater(&dir, &url, &GOOD, &apply);
  let f = two();
  u.on_list(&f, NOW, true, &mut zero_rng, &mut |_, _| {});
  assert!(u.install(&f, NOW, true).is_err());
  let s = u.load();
  assert_eq!(s.phase, Phase::Idle);
  assert_eq!(s.tries[0].count, 1);
  let stuck = FakeApply::default();
  let dir2 = temp("run-location");
  let u2 = updater(&dir2, &url, &GOOD, &stuck);
  // Nothing is downloaded where it can't install (macOS rehearsal).
  match u2.on_list(&f, NOW, true, &mut zero_rng, &mut |_, _| {}) {
    Outcome::Nothing(why) => assert!(why.contains("Applications"), "{why}"),
    _ => panic!("downloaded where it can't install"),
  }
  assert!(u2.load().ready.is_none());
  assert!(u2.install(&f, NOW, true).is_err());
  assert!(stuck.installs.lock().unwrap().is_empty());
  let _ = std::fs::remove_dir_all(&dir);
  let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn a_failed_probation_runs_the_kept_way_back() {
  let dir = temp("run-back");
  let url = site();
  let apply = ok_apply();
  let u = updater(&dir, &url, &GOOD, &apply);
  let f = two();
  u.on_list(&f, NOW, true, &mut zero_rng, &mut |_, _| {});
  u.install(&f, NOW, true).unwrap();
  let new = Updater {
    running: NEXT.into(),
    ..updater(&dir, &url, &GOOD, &apply)
  };
  for _ in 0..MAX_LAUNCHES {
    assert_eq!(new.at_start(Some(&f), NOW), Ok(false));
  }
  assert_eq!(new.at_start(Some(&f), NOW), Ok(true));
  let backs = apply.backs.lock().unwrap().clone();
  assert_eq!(backs.len(), 1);
  assert_eq!(backs[0].1, RUNNING);
  assert!(backs[0]
    .0
    .as_ref()
    .unwrap()
    .ends_with(format!("6529-Desktop_{RUNNING}_windows-x64-setup.exe")));
  // Keep both installers until the restored app passes its startup check.
  let old = updater(&dir, &url, &GOOD, &apply);
  let way_back = dir.join("local").join("update").join("way-back");
  let staged = dir.join("local").join("update").join("download");
  assert!(way_back.exists());
  assert_eq!(old.at_start(Some(&f), NOW + 60), Ok(false));
  assert!(old.load().result.is_none());
  assert!(!old.healthy(NOW + 60, true));
  old.web_ready(NOW + 61);
  assert!(!old.healthy(NOW + 61 + HEALTHY_SECS - 1, false));
  old.tidy();
  assert!(way_back.exists());
  assert!(std::fs::read_dir(&staged).unwrap().next().is_some());
  assert!(old.healthy(NOW + 61 + HEALTHY_SECS, false));
  assert_eq!(old.load().result.unwrap().word, "ROLLED_BACK");
  let verdict = crate::updates::check::assess_with(&f, RUNNING, old.channel, NOW, old.platform);
  assert_eq!(
    crate::updates::notice::notice(&verdict).event,
    "update-available"
  );
  assert_eq!(old.notice(&verdict).event, "update-error");
  assert_eq!(old.notice(&verdict).payload["kind"], "refused");
  let after = NOW + 5 * DAY;
  let mut recent = f.clone();
  recent.published = "2026-11-22T12:00:00Z".into();
  let status = old.facts(Some(&recent), Some(Ok(())), Some(after), None, after);
  assert_eq!(id_of(&old.load(), &status, after).0, "U11");
  assert!(status.newer.is_none());
  // Both downloaded installers are gone once it went back.
  assert!(!way_back.exists());
  assert_eq!(std::fs::read_dir(&staged).map_or(0, |d| d.count()), 0);
  // On Windows the way back's installer is still running at that start and
  // its file stays (rc3 rehearsal): tidy() removes it later.
  std::fs::create_dir_all(&way_back).unwrap();
  std::fs::write(
    way_back.join(format!("6529-Desktop_{RUNNING}_windows-x64-setup.exe")),
    b"x",
  )
  .unwrap();
  old.tidy();
  assert!(!way_back.exists());
  assert!(matches!(
    old.on_list(&f, NOW + DAY, true, &mut zero_rng, &mut |_, _| {}),
    Outcome::Nothing(_)
  ));
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_mac_install_error_counts_once_after_the_original_app_is_verified() {
  let dir = temp("mac-retry");
  let list = feed(vec![universal(NEXT), universal(RUNNING)]);
  let old = failing_mac(RUNNING);
  let new = failing_mac(NEXT);
  let mut u = updater(&dir, &site_for(&list), &GOOD, &old);
  u.platform = Some(Platform::MacArm64);
  let plan = u.plan(&list, NOW).unwrap();
  u.on_list(&list, NOW, true, &mut zero_rng, &mut |_, _| {});

  // A refused reservation or a source mismatch cannot start the exchange.
  assert!(u
    .install_if(
      &list,
      NOW,
      true,
      || Ok((list.clone(), NOW)),
      || Err("busy".into())
    )
    .is_err());
  assert_eq!(u.load().phase, Phase::Idle);
  assert!(u.load().tries.is_empty());
  u.apply = &new;
  assert_eq!(
    u.install(&list, NOW, true).unwrap_err(),
    "unexpected bundle version"
  );
  assert_eq!(u.load().phase, Phase::Idle);
  assert_eq!(u.load().tries[0].count, 1);
  assert!(new.installs.lock().unwrap().is_empty());

  for attempt in 2..=MAX_TRIES {
    u.apply = &old;
    assert!(u.install(&list, NOW, false).is_err());
    let pending = u.load();
    assert!(matches!(pending.phase, Phase::Installing { .. }));
    assert!(!pending.installs_by_itself(NOW));
    assert!(u.install(&list, NOW, false).is_err());
    assert_eq!(old.installs.lock().unwrap().len(), (attempt - 1) as usize);
    u.apply = &new;
    assert!(u.at_start(Some(&list), NOW).is_err());
    assert_eq!(u.load(), pending);
    u.apply = &old;
    assert_eq!(u.at_start(Some(&list), NOW), Ok(false));
    assert_eq!(u.load().tries[0].count, attempt);
  }
  let end = u.load();
  assert!(end.is_refused(&plan));
  assert!(end.ready.is_none());
  assert!(!end.installs_by_itself(NOW));
  std::fs::remove_dir_all(dir).unwrap();
}

fn failing_mac(version: &'static str) -> FakeApply {
  FakeApply {
    mac_version: Some(version),
    fail: true,
    ..ok_apply()
  }
}

#[test]
fn mac_exchange_errors_leave_both_outcomes_to_the_next_launch() {
  let list = feed(vec![universal(NEXT), universal(RUNNING)]);
  let url = site_for(&list);
  for outcome in ["installed", "restored", "recovery failed"] {
    let dir = temp("mac-swap");
    let old = failing_mac(RUNNING);
    let new = failing_mac(NEXT);
    let mut u = updater(&dir, &url, &GOOD, &old);
    u.platform = Some(Platform::MacX64);
    let plan = u.plan(&list, NOW).unwrap();
    u.on_list(&list, NOW, true, &mut zero_rng, &mut |_, _| {});
    let dmg = dir.join("local/update/download").join(&plan.file.name);
    assert!(u.install(&list, NOW, true).is_err());
    assert!(matches!(u.load().phase, Phase::Installing { .. }));
    u.web_ready(NOW);
    assert!(!u.healthy(NOW, true));
    assert!(!u.load().installs_by_itself(NOW));
    assert!(u.load().tries.is_empty());

    u.running = NEXT.into();
    assert_eq!(u.at_start(Some(&list), NOW), Ok(false));
    assert!(matches!(u.load().phase, Phase::Watching { .. }));
    u.web_ready(NOW);
    assert!(
      !u.healthy(NOW, true),
      "the live bundle must match the process"
    );
    assert!(dmg.exists());
    u.apply = &new;
    if outcome == "installed" {
      assert!(u.healthy(NOW, true));
      assert_eq!(u.load().result.unwrap().word, "UPDATED");
    } else {
      for _ in 1..MAX_LAUNCHES {
        assert_eq!(u.at_start(Some(&list), NOW), Ok(false));
      }
      assert!(u.at_start(Some(&list), NOW).is_err());
      let pending = u.load();
      assert!(matches!(
        pending.phase,
        Phase::GoingBack { watch: None, .. }
      ));
      assert!(pending.is_refused(&plan));
      assert!(!pending.installs_by_itself(NOW));
      u.web_ready(NOW);
      assert!(!u.healthy(NOW, true));
      assert!(dmg.exists());
      if outcome == "restored" {
        u.running = RUNNING.into();
        assert_eq!(u.at_start(Some(&list), NOW), Ok(false));
        assert!(!u.healthy(NOW, true));
        u.web_ready(NOW);
        assert!(!u.healthy(NOW, true));
        assert!(dmg.exists());
        u.apply = &old;
        assert!(u.healthy(NOW, true));
        assert_eq!(u.load().result.unwrap().word, "ROLLED_BACK");
      } else {
        u.apply = &old;
        assert!(u.at_start(Some(&list), NOW).is_err());
        assert_eq!(u.load(), pending);
        u.apply = &new;
        assert_eq!(u.at_start(Some(&list), NOW), Ok(false));
        assert_eq!(u.load().result.unwrap().word, "FAILED");
      }
      assert_eq!(new.backs.lock().unwrap().len(), 1);
      assert!(u.load().is_refused(&plan));
    }
    assert_eq!(u.load().result.unwrap().version, NEXT);
    assert_eq!(u.load().phase, Phase::Idle);
    assert!(!dmg.exists());
    std::fs::remove_dir_all(dir).unwrap();
  }
}

#[test]
fn a_mac_restored_from_an_older_journal_checks_each_start() {
  let dir = temp("mac-restored");
  let apply = ok_apply();
  let mut app = updater(&dir, "", &GOOD, &apply);
  app.running = "0.1.0-rc.10".into();
  for platform in [Platform::MacArm64, Platform::MacX64] {
    app.platform = Some(platform);
    let phase = serde_json::json!({
      "phase": "going_back",
      "from": app.running,
      "to": "0.1.0-rc.11",
      "at": NOW
    });
    let state: State = serde_json::from_value(serde_json::json!({"phase": phase})).unwrap();
    assert_eq!(serde_json::to_value(&state.phase).unwrap(), phase);
    app.save(&state).unwrap();
    assert_eq!(app.at_start(None, NOW), Ok(false));
    app.web_ready(NOW + 1);
    assert_eq!(app.at_start(None, NOW + DAY), Ok(false));
    assert!(!app.healthy(NOW + DAY, true));
    assert!(app.load().result.is_none());
    app.web_ready(NOW + DAY + 1);
    assert!(app.healthy(NOW + DAY + 2, true));
    let outcome = app.load().result.unwrap();
    assert_eq!(outcome.word, "ROLLED_BACK");
    assert_eq!(outcome.version, "0.1.0-rc.11");
    assert!(apply.backs.lock().unwrap().is_empty());
  }
  std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_nsis_update_flags() {
  assert_eq!(nsis_args(true), ["/P", "/UPDATE", "/R"]);
  assert_eq!(nsis_args(false), ["/S", "/UPDATE"]);
}

#[test]
fn ready_matches_only_the_same_file() {
  let p = plan(false);
  let r = Ready::of(&p.version, &p.file);
  assert!(r.is(&p.version, &p.file));
  let mut q = p.file.clone();
  q.size += 1;
  assert!(!r.is(&p.version, &q));
  assert!(!r.is("0.1.0-rc.4", &p.file));
}

// ---- the state words (release standard U1 to U15) ----

fn facts() -> super::status::Facts {
  super::status::Facts {
    running: "0.1.0-rc.2".into(),
    checked: Some(Ok(())),
    checked_at: Some(NOW),
    ..Default::default()
  }
}

fn id_of(s: &State, f: &super::status::Facts, now: u64) -> (String, String) {
  let v = super::status::state(s, f, now);
  (
    v["id"].as_str().unwrap().to_string(),
    v["headline"].as_str().unwrap().to_string(),
  )
}

#[test]
fn every_state_has_its_standard_id_and_words() {
  let s = State::default();
  let mut f = facts();
  assert_eq!(
    id_of(&s, &f, NOW),
    (
      "U1".into(),
      "You're on the newest release. Checked 2026-11-17 12:00 UTC.".into()
    )
  );
  f.checked = None;
  assert_eq!(id_of(&s, &f, NOW).0, "U2");
  f.checked = Some(Err(crate::updates::Error::Unavailable(
    "the release list could not be reached".into(),
  )));
  let (id, h) = id_of(&s, &f, NOW);
  assert_eq!(id, "U3");
  assert!(
    h.starts_with("Couldn't check for updates.") && h.ends_with("6529 Desktop keeps working.")
  );
  // The error's own prefix is not repeated (seen in the macOS rehearsal).
  f.checked = Some(Err(crate::updates::Error::Unavailable(
    "releases.json: HTTP 404".into(),
  )));
  assert_eq!(
    id_of(&s, &f, NOW).1,
    "Couldn't check for updates. Releases.json: HTTP 404. 6529 Desktop keeps working."
  );
  f.checked = Some(Ok(()));
  f.newer = Some(("0.1.0-rc.3".into(), false));
  assert_eq!(
    id_of(&s, &f, NOW),
    ("U4".into(), "0.1.0-rc.3 is available.".into())
  );
  f.newer = Some(("0.1.0-rc.3".into(), true));
  f.deadline = Some(NOW + DAY);
  assert_eq!(
    id_of(&s, &f, NOW),
    (
      "U5".into(),
      "0.1.0-rc.3 is an urgent update. Install it before 2026-11-18 12:00 UTC.".into()
    )
  );
  f.newer = Some(("0.1.0-rc.3".into(), false));
  f.deadline = None;
  let w = State {
    due: Some(NOW + 3600),
    ..State::default()
  };
  assert_eq!(
    id_of(&w, &f, NOW),
    (
      "U6".into(),
      "6529 Desktop downloads 0.1.0-rc.3 by itself at about 2026-11-17 13:00 UTC.".into()
    )
  );
  let mut d = f.clone();
  d.downloading = Some((25_000_000, 85_500_000));
  assert_eq!(
    id_of(&s, &d, NOW),
    (
      "U7".into(),
      "Downloading 0.1.0-rc.3: 25.0 MB of 85.5 MB.".into()
    )
  );
  let p = plan(false);
  let r = ready_state(&p);
  assert_eq!(
    id_of(&r, &f, NOW),
    (
      "U8".into(),
      "0.1.0-rc.3 is ready to install. Restart 6529 Desktop to finish.".into()
    )
  );
  let mut i = ready_state(&p);
  i.begin_install(&p, NOW).unwrap();
  assert_eq!(
    id_of(&i, &f, NOW),
    ("U9".into(), "Installing 0.1.0-rc.3.".into())
  );
  i.on_start("0.1.0-rc.3", NOW, true);
  let mut f3 = facts();
  f3.running = "0.1.0-rc.3".into();
  assert_eq!(
    id_of(&i, &f3, NOW),
    (
      "U9".into(),
      "Checking that 0.1.0-rc.3 runs properly.".into()
    )
  );
  i.web_ready("0.1.0-rc.3", NOW);
  i.healthy("0.1.0-rc.3", NOW + HEALTHY_SECS, false);
  assert_eq!(
    id_of(&i, &f3, NOW + HEALTHY_SECS),
    ("U10".into(), "Updated to 0.1.0-rc.3.".into())
  );
  // Three days later the result is gone.
  assert_eq!(id_of(&i, &f3, NOW + 4 * DAY).0, "U1");
  // A newer release found in those three days is shown, not "Updated to"
  // (the rc3 rehearsal: U10 hid it and its "Update now").
  let mut f4 = f3.clone();
  f4.newer = Some(("0.1.0-rc.4".into(), false));
  assert_eq!(id_of(&i, &f4, NOW + HEALTHY_SECS).0, "U4");
  let mut b = ready_state(&p);
  b.begin_install(&p, NOW).unwrap();
  for _ in 0..=MAX_LAUNCHES {
    b.on_start("0.1.0-rc.3", NOW, true);
  }
  b.on_start("0.1.0-rc.2", NOW, true);
  assert_eq!(
    id_of(&b, &facts(), NOW),
    (
      "U9".into(),
      "Checking that 0.1.0-rc.2 runs properly.".into()
    )
  );
  b.web_ready("0.1.0-rc.2", NOW);
  assert!(b.healthy("0.1.0-rc.2", NOW, true));
  assert_eq!(
    id_of(&b, &facts(), NOW),
    (
      "U11".into(),
      "0.1.0-rc.3 didn't run properly, so 6529 Desktop went back to 0.1.0-rc.2.".into()
    )
  );
  // Still U11 while the list offers the refused release; another one is shown.
  let mut fb = facts();
  fb.newer = Some(("0.1.0-rc.3".into(), false));
  assert_eq!(id_of(&b, &fb, NOW).0, "U11");
  fb.newer = Some(("0.1.0-rc.4".into(), false));
  assert_ne!(id_of(&b, &fb, NOW).0, "U11");
  let mut u = facts();
  u.unsafe_reason = Some("it corrupts drafts".into());
  assert_eq!(
    id_of(&s, &u, NOW),
    ("U12".into(), "0.1.0-rc.2 is listed as unsafe.".into())
  );
  let v = super::status::state(&s, &u, NOW);
  assert_eq!(
    (v["reason"].as_str(), v["note"].as_str()),
    (Some("it corrupts drafts"), Some("it corrupts drafts"))
  );
  let off = State {
    auto: false,
    ..State::default()
  };
  let v = super::status::state(&off, &f, NOW);
  assert_eq!(v["id"], "U4");
  assert_eq!(v["note"], "Automatic updates are off (Settings).");
  let mut c = f.clone();
  c.cannot_install = Some("Move 6529 Desktop to Applications.".into());
  assert_eq!(
    id_of(&s, &c, NOW),
    (
      "U14".into(),
      "Updates don't install by themselves now. Move 6529 Desktop to Applications.".into()
    )
  );
  // A reason in lower case, without a full stop, still reads as a sentence.
  c.cannot_install = Some("this build is not 6529's signed release: it has no signature".into());
  assert_eq!(
    id_of(&s, &c, NOW).1,
    "Updates don't install by themselves now. This build is not 6529's signed release: it has no signature."
  );
}

#[test]
fn a_required_update_without_an_appimage_directs_the_user_to_manual_downloads() {
  let dir = temp("mandatory-no-linux");
  let apply = ok_apply();
  let u = Updater {
    platform: Some(Platform::LinuxX64),
    ..updater(&dir, "https://6529.io/desktop/releases.json", &GOOD, &apply)
  };
  let mut list = two();
  let state = |list: &Feed| {
    let facts = u.facts(Some(list), Some(Ok(())), Some(NOW), None, NOW);
    super::status::state(&u.load(), &facts, NOW)
  };
  assert_eq!(state(&list)["id"], "U1");
  list.min_supported = Some(NEXT.into());
  list.deadline = Some("2026-11-20T00:00:00Z".into());
  let required = state(&list);
  assert_eq!(required["id"], "U14");
  assert_eq!(required["mustUpdate"], true);
  assert_eq!(required["mustUpdateWhy"], "below_minimum");
  assert_eq!(required["canInstall"], false);
  assert!(required["why"].as_str().unwrap().contains("AppImage"));
  assert_eq!(
    required["deadline"].as_u64(),
    crate::updates::time::parse_utc("2026-11-20T00:00:00Z")
  );
}

#[test]
fn manual_downloads_keep_the_checked_list_and_release_notes() {
  let dir = temp("manual-facts");
  let apply = ok_apply();
  let mut u = updater(&dir, "https://6529.io/desktop/releases.json", &GOOD, &apply);
  u.platform = None;
  let mut list = two();
  let facts = |feed: &Feed| u.facts(Some(feed), Some(Ok(())), Some(NOW), None, NOW);
  assert!(facts(&list).newer.is_none());
  list.releases[0].files[0].name = format!("6529-Desktop_{NEXT}_linux-x86_64.AppImage");
  let x = facts(&list);
  assert!(matches!(x.checked, Some(Ok(()))));
  assert_eq!(x.newer, Some((NEXT.into(), false)));
  assert_eq!(x.notes, Some(format!("What changed in {NEXT}.")));
  assert!(x.cannot_install.is_some());
  list.min_supported = Some("99.0.0".into());
  assert!(facts(&list).newer.is_none());
}

#[test]
fn the_page_facts_come_from_the_held_list() {
  let dir = temp("facts");
  let apply = ok_apply();
  let u = updater(&dir, "https://6529.io/desktop/releases.json", &GOOD, &apply);
  let mut f = two();
  f.releases[0].severity = Some("urgent".into());
  f.min_supported = Some(NEXT.into());
  f.deadline = Some("2026-11-20T00:00:00Z".into());
  let x = u.facts(Some(&f), Some(Ok(())), Some(NOW), None, NOW);
  assert_eq!(x.newer, Some((NEXT.into(), true)));
  assert_eq!(
    x.deadline,
    crate::updates::time::parse_utc("2026-11-20T00:00:00Z")
  );
  assert!(x.cannot_install.is_none());
  let dev = FakeCheck {
    installer_ok: true,
    build_ok: false,
  };
  let d = updater(&dir, "https://6529.io/desktop/releases.json", &dev, &apply);
  assert!(d
    .facts(Some(&f), None, None, None, NOW)
    .cannot_install
    .is_some());
}

// ---- review fixes (2026-11-17) ----

#[cfg(not(feature = "rehearsal"))]
#[test]
fn a_rehearsal_list_lists_nothing_a_release_build_runs_or_installs() {
  use super::policy::{is_rehearsal, visible};
  assert!(is_rehearsal("0.0.900-rehearsal.1") && is_rehearsal("0.0.900-rehearsal"));
  assert!(
    !is_rehearsal("0.1.0-rc.3") && !is_rehearsal("0.1.0") && !is_rehearsal("0.1.0-rehearsalx")
  );
  // A replayed rehearsal list: rehearsal entries only.
  let f = feed(vec![
    release("0.0.900-rehearsal.2", "test"),
    release("0.0.900-rehearsal.1", "test"),
  ]);
  const { assert!(!crate::updates::REHEARSAL) };
  assert!(!visible(&f.releases[0], false) && visible(&f.releases[0], true));
  // A release build of any version is not listed in it.
  assert_eq!(
    policy::offered_for(&f, "0.1.0-rc.3", "test", Platform::WindowsX64, NOW),
    Err(Nothing::Unlisted)
  );
  // And a mixed list never offers a rehearsal release to a release build.
  let g = feed(vec![
    release("0.0.900-rehearsal.9", "stable"),
    release("0.1.0-rc.3", "stable"),
    release("0.1.0-rc.2", "stable"),
  ]);
  assert_eq!(
    offered(&g, "0.1.0-rc.2", Platform::WindowsX64, NOW)
      .unwrap()
      .version,
    "0.1.0-rc.3"
  );
}

#[test]
fn a_list_dated_in_the_future_installs_nothing() {
  let mut f = two();
  f.published = "2026-11-19T00:00:00Z".into();
  assert!(matches!(
    offered(&f, RUNNING, Platform::WindowsX64, NOW),
    Err(Nothing::NotAllowed(w)) if w.contains("ahead")
  ));
  f.published = "2026-11-18T00:00:00Z".into();
  assert!(offered(&f, RUNNING, Platform::WindowsX64, NOW).is_ok());
}

#[test]
fn a_switch_turned_off_during_a_download_stays_off() {
  let dir = temp("run-switch-race");
  let url = site();
  let apply = ok_apply();
  let u = updater(&dir, &url, &GOOD, &apply);
  let other = updater(&dir, &url, &GOOD, &apply);
  let f = two();
  let mut turned = false;
  let out = u.on_list(&f, NOW, true, &mut zero_rng, &mut |_, _| {
    if !turned {
      turned = true;
      other.set_switches(Some(false), Some(false)).unwrap();
    }
  });
  assert!(matches!(out, Outcome::Ready(_)), "{out:?}");
  let s = u.load();
  assert!(
    !s.auto && !s.check,
    "the download's save undid the switches"
  );
  assert!(s.ready.is_some());
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_state_uses_its_last_good_copy_or_turns_installs_off() {
  let dir = temp("state-damage");
  let apply = ok_apply();
  let u = updater(&dir, "https://6529.io/desktop/releases.json", &GOOD, &apply);
  let p = plan(false);
  // Two saves: the second keeps the first as the backup.
  let mut s = State::default();
  s.refused.push(super::machine::Mark {
    version: "0.1.0-rc.9".into(),
    sha256: "a".repeat(64),
  });
  u.save(&s).unwrap();
  u.edit(|x| x.downloaded(&p, None)).unwrap();
  std::fs::write(dir.join("update/auto.json"), b"{ torn").unwrap();
  let got = u.load();
  assert_eq!(got.refused.len(), 1, "the refused release is not forgotten");
  assert!(!got.auto);
  std::fs::remove_file(dir.join("update/auto.json")).unwrap();
  assert!(!u.load().auto);
  std::fs::create_dir(dir.join("update/auto.json")).unwrap();
  assert!(!u.load().auto);
  // Both damaged: no automatic installs until turned on again.
  std::fs::write(dir.join("update/auto.json.bak"), b"also torn").unwrap();
  let got = u.load();
  assert!(!got.auto);
  let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(not(feature = "rehearsal"))]
fn recovery_list(previous: &str, current: &str) -> serde_json::Value {
  use serde_json::json;
  let entry = |version: &str, id: &str| {
    let file = &release(version, "stable").files[0];
    json!({
      "version": version, "channel": "stable", "date": "2026-11-17",
      "commit": "3".repeat(40), "software_id": format!("0x{}", id.repeat(64)), "notes": "test",
      "files": [{"name": file.name, "size": file.size, "sha256": file.sha256}],
    })
  };
  json!({
    "format": 1, "sequence": 5, "published": "2026-11-17T12:00:00Z",
    "releases": [entry(current, "a"), entry(previous, "b")],
  })
}

/// A legacy updater saved Back::Yes and the old installer before it
/// launched the first enforcing build. The new app must decide again.
#[cfg(not(feature = "rehearsal"))]
#[test]
fn even_a_dual_signed_cache_cannot_recover_to_an_observing_client() {
  use crate::updates::fetch::{check_fetched, load_held};
  use crate::updates::tests::installer_fixture;

  let current = policy::FIRST_DUAL_SIGNATURE_RELEASE;
  for previous in ["0.1.0-rc.4", "0.1.0-rc.5"] {
    let dir = temp(&format!("legacy-recovery-{previous}"));
    let list = recovery_list(previous, current);
    let (trust, json, sig) = installer_fixture(&serde_json::to_vec(&list).unwrap(), true);
    check_fetched(&dir, Ok((json, sig)), &trust, previous, "stable", NOW).unwrap();
    let held = load_held(&dir, &trust).unwrap();
    let mut plan = offered(&held.feed, previous, Platform::WindowsX64, NOW).unwrap();
    assert_eq!(plan.version, current);
    assert_eq!(plan.back, Back::NotAllowed);
    let apply = ok_apply();
    let mut u = updater(&dir, "", &GOOD, &apply);
    u.running = current.into();
    let file = plan.from_file.as_ref().unwrap();
    let old = Ready::of(previous, file);
    let backup = dir.join("local/update/way-back");
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::write(backup.join(&old.name), installer_bytes(previous)).unwrap();
    plan.back = Back::Yes;
    let mut state = State::default();
    state.downloaded(&plan, Some(old));
    state.begin_install(&plan, NOW).unwrap();
    u.save(&state).unwrap();
    for _ in 0..=MAX_LAUNCHES {
      let held = load_held(&dir, &trust).unwrap();
      assert_eq!(u.at_start(Some(&held.feed), NOW), Ok(false));
    }
    assert_eq!(u.load().result.unwrap().word, "FAILED");
    assert!(apply.backs.lock().unwrap().is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
  }
}

/// A user installed the enforcing executable by hand while a previous
/// updater still had a ready installer or a failed probation on disk.
#[cfg(not(feature = "rehearsal"))]
#[test]
fn stale_legacy_state_cannot_override_the_current_executable() {
  use crate::updates::fetch::{check_fetched, load_held};
  use crate::updates::tests::installer_fixture;

  let dir = temp("stale-legacy-state");
  let apply = ok_apply();
  let mut u = updater(&dir, "", &GOOD, &apply);
  u.running = policy::FIRST_DUAL_SIGNATURE_RELEASE.into();
  let previous = "0.1.0-rc.4";
  let observing = "0.1.0-rc.5";
  let list = recovery_list(previous, observing);
  let (trust, json, sig) = installer_fixture(&serde_json::to_vec(&list).unwrap(), true);
  check_fetched(&dir, Ok((json, sig)), &trust, previous, "stable", NOW).unwrap();
  let cache = load_held(&dir, &trust).unwrap();
  let old = offered(&cache.feed, previous, Platform::WindowsX64, NOW).unwrap();
  let backup = Ready::of(previous, old.from_file.as_ref().unwrap());
  for (folder, version, file) in [
    ("way-back", previous, &backup.name),
    ("download", observing, &old.file.name),
  ] {
    let dest = dir.join("local/update").join(folder);
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join(file), installer_bytes(version)).unwrap();
  }
  let mut state = State::default();
  state.downloaded(&old, Some(backup));
  u.save(&state).unwrap();
  for relaunch in [true, false] {
    assert!(u.install(&cache.feed, NOW, relaunch).is_err());
  }
  assert!(apply.installs.lock().unwrap().is_empty());
  state.begin_install(&old, NOW).unwrap();
  for _ in 0..MAX_LAUNCHES {
    assert_eq!(state.on_start(observing, NOW, true), Start::Watch);
  }
  u.save(&state).unwrap();
  assert_eq!(u.at_start(Some(&cache.feed), NOW), Ok(false));
  assert!(apply.backs.lock().unwrap().is_empty());
  assert_eq!(u.load().phase, Phase::Idle);
  std::fs::remove_dir_all(&dir).unwrap();
}

/// Real ECDSA and ML-DSA signatures, update cache and loopback downloads.
/// Only the platform signer and installer are fakes.
#[cfg(not(feature = "rehearsal"))]
#[test]
fn recovery_requires_a_fresh_dual_signed_list_that_still_allows_the_previous_build() {
  use crate::updates::fetch::{check_fetched, envelope, held_path, load_held};
  use crate::updates::tests::installer_fixture;
  use serde_json::json;

  let previous = "0.1.0-rc.6";
  let current = "0.1.0-rc.7";
  let list = recovery_list(previous, current);
  let (trust, json, sig) = installer_fixture(&serde_json::to_vec(&list).unwrap(), true);
  let url = site_for(&crate::updates::sig::verify(&json, &sig, &trust).unwrap());
  for (case, at, allowed) in [
    ("boundary", NOW + policy::LIST_FRESH_DAYS * DAY, true),
    ("skew-boundary", NOW - policy::FUTURE_SLACK, true),
    ("stale", NOW + policy::LIST_FRESH_DAYS * DAY + 1, false),
    ("future", NOW - policy::FUTURE_SLACK - 1, false),
    ("classical", NOW, false),
    ("minimum", NOW, false),
  ] {
    let dir = temp(&format!("signed-recovery-{case}"));
    let apply = ok_apply();
    let mut u = updater(&dir, &url, &GOOD, &apply);
    u.running = previous.into();
    check_fetched(
      &dir,
      Ok((json.clone(), sig.clone())),
      &trust,
      previous,
      "stable",
      NOW,
    )
    .unwrap();
    let held = load_held(&dir, &trust).unwrap();
    let step = u.on_list(&held.feed, NOW, true, &mut zero_rng, &mut |_, _| {});
    assert!(matches!(step, Outcome::Ready(_)), "{case}: {step:?}");
    let held = load_held(&dir, &trust).unwrap();
    assert_eq!(
      u.install(&held.feed, NOW, case != "boundary").unwrap(),
      current
    );
    u.running = current.into();
    if case == "classical" || case == "minimum" {
      let mut next = list.clone();
      next["sequence"] = json!(6);
      if case == "minimum" {
        next["min_supported"] = json!(current);
      }
      let (_, body, sig) =
        installer_fixture(&serde_json::to_vec(&next).unwrap(), case == "minimum");
      std::fs::write(held_path(&dir), envelope(&body, &sig)).unwrap();
    }
    for launch in 0..=MAX_LAUNCHES {
      let cache = load_held(&dir, &trust);
      assert_eq!(cache.is_none(), case == "classical");
      assert_eq!(
        u.at_start(cache.as_ref().map(|h| &h.feed), at),
        Ok(allowed && launch == MAX_LAUNCHES),
        "{case}, launch {launch}"
      );
    }
    assert_eq!(apply.backs.lock().unwrap().len(), usize::from(allowed));
    std::fs::remove_dir_all(&dir).unwrap();
  }
}

#[test]
fn going_back_is_checked_against_the_list_held_now() {
  let dir = temp("run-back-now");
  let url = site();
  let apply = ok_apply();
  let u = updater(&dir, &url, &GOOD, &apply);
  let f = two();
  u.on_list(&f, NOW, true, &mut zero_rng, &mut |_, _| {});
  u.install(&f, NOW, true).unwrap();
  let new = Updater {
    running: NEXT.into(),
    ..updater(&dir, &url, &GOOD, &apply)
  };
  // Meanwhile 6529 lists rc.2 as unsafe.
  let mut g = two();
  g.unsafe_versions = vec![UnsafeVersion {
    version: RUNNING.into(),
    reason: "x".into(),
  }];
  for _ in 0..MAX_LAUNCHES {
    assert_eq!(new.at_start(Some(&g), NOW), Ok(false));
  }
  assert_eq!(
    new.at_start(Some(&g), NOW),
    Ok(false),
    "no way back to an unsafe release"
  );
  assert!(apply.backs.lock().unwrap().is_empty());
  let r = new.load().result.unwrap();
  assert_eq!(r.word, "FAILED");
  assert!(r.why.contains("no longer allows"), "{}", r.why);
  // No list held at all: no way back either.
  let dir2 = temp("run-back-nolist");
  let u2 = updater(&dir2, &url, &GOOD, &apply);
  u2.on_list(&f, NOW, true, &mut zero_rng, &mut |_, _| {});
  u2.install(&f, NOW, true).unwrap();
  let n2 = Updater {
    running: NEXT.into(),
    ..updater(&dir2, &url, &GOOD, &apply)
  };
  for _ in 0..=MAX_LAUNCHES {
    assert_eq!(n2.at_start(None, NOW), Ok(false));
  }
  assert!(apply.backs.lock().unwrap().is_empty());
  let _ = std::fs::remove_dir_all(&dir);
  let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn the_kept_way_back_must_be_the_lists_installer_of_that_release() {
  let dir = temp("run-wayback-entry");
  let url = site();
  let apply = ok_apply();
  let u = updater(&dir, &url, &GOOD, &apply);
  let f = two();
  u.on_list(&f, NOW, true, &mut zero_rng, &mut |_, _| {});
  // Someone points the kept way back at another file.
  u.edit(|s| {
    if let Some(w) = s.way_back.as_mut() {
      w.sha256 = "b".repeat(64);
    }
  })
  .unwrap();
  let facts = u.facts(Some(&f), Some(Ok(())), Some(NOW), None, NOW);
  assert!(facts.cannot_install.is_some());
  assert_ne!(id_of(&u.load(), &facts, NOW).0, "U8");
  assert!(u.install(&f, NOW, true).unwrap_err().contains("way back"));
  assert!(apply.installs.lock().unwrap().is_empty());
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn update_now_waits_after_a_failed_download() {
  use super::machine::USER_RETRY;
  let mut s = State::default();
  s.on_plan(Some(&plan(false)), NOW, true, &mut zero_rng);
  s.download_failed(NOW, &mut zero_rng);
  assert_eq!(
    s.on_plan(Some(&plan(false)), NOW + 60, true, &mut zero_rng),
    Step::Wait(NOW + USER_RETRY)
  );
  assert_eq!(
    s.on_plan(Some(&plan(false)), NOW + USER_RETRY, true, &mut zero_rng),
    Step::Download
  );
}

#[test]
fn the_installer_stays_per_user() {
  // Every same-user TOCTOU note in the review is harmless only while the
  // NSIS installer installs for the current user without elevation.
  let conf: serde_json::Value =
    serde_json::from_str(include_str!("../../../tauri.conf.json")).unwrap();
  assert_eq!(
    conf["bundle"]["windows"]["nsis"]["installMode"], "currentUser",
    "a per-machine installer would turn the update path into a privilege boundary"
  );
}

#[test]
fn checking_off_still_shows_unsafe_and_minimum_but_announces_nothing() {
  let off = State {
    check: false,
    ..State::default()
  };
  let mut f = facts();
  f.newer = Some(("0.1.0-rc.3".into(), false));
  assert_eq!(id_of(&off, &f, NOW).0, "U13");
  f.below_min = true;
  assert_eq!(id_of(&off, &f, NOW).0, "U5");
  f.below_min = false;
  f.unsafe_reason = Some("x".into());
  assert_eq!(id_of(&off, &f, NOW).0, "U12");
}

#[test]
fn the_signer_is_6529_by_its_subject_fields_not_its_issuer() {
  use super::osverify::{same_signer, Signer, SUBJECT};
  let fields = |over: &[(&str, &str)]| -> Vec<(String, String)> {
    SUBJECT
      .iter()
      .map(|(o, v)| {
        let v = over.iter().find(|(k, _)| k == o).map_or(*v, |(_, x)| *x);
        (o.to_string(), v.to_string())
      })
      .filter(|(_, v)| !v.is_empty())
      .collect()
  };
  let own = Signer {
    name: SIGNER.into(),
    subject: "CN=6529 Collection LLC".into(),
    issuer: "CN=DigiCert Trusted G4 Code Signing RSA4096 SHA384 2021 CA1".into(),
    fields: fields(&[]),
  };
  assert!(same_signer(Ok(own.clone()), &own).is_ok());
  // A renewal by another CA: still 6529.
  let renewed = Signer {
    issuer: "CN=Some Other CA".into(),
    ..own.clone()
  };
  assert!(same_signer(Ok(renewed), &own).is_ok());
  // A lookalike company elsewhere, or with another registration number.
  for over in [
    [("1.3.6.1.4.1.311.60.2.1.2", "Wyoming")],
    [("2.5.4.5", "1234567")],
    [("2.5.4.10", "6529 Collection Inc")],
    [("2.5.4.15", "")],
  ] {
    let other = Signer {
      fields: fields(&over),
      ..own.clone()
    };
    assert!(same_signer(Ok(other), &own).is_err(), "{over:?}");
  }
  // A running build without the fields installs nothing.
  let bare = Signer {
    fields: vec![],
    ..own.clone()
  };
  assert!(same_signer(Ok(own.clone()), &bare)
    .unwrap_err()
    .contains("this build"));
  let renamed = Signer {
    name: "Other".into(),
    ..own.clone()
  };
  assert!(same_signer(Ok(renamed), &own).is_err());
}

// ---- rehearsal (2026-11-17) ----

/// The rehearsal hooks (hooks.rs) are not in a release build: with every
/// variable set, each still answers the production value, and the list and
/// downloads stay https only. Fails if a hook is compiled into a release
/// build.
#[cfg(not(feature = "rehearsal"))]
#[test]
fn release_builds_have_no_rehearsal_hooks() {
  use super::hooks;
  for (k, v) in [
    ("DESKTOP_REHEARSAL_NORMAL_DELAY", "1-2"),
    ("DESKTOP_REHEARSAL_URGENT_DELAY", "1-2"),
    ("DESKTOP_REHEARSAL_HOLD", "0-86399"),
    ("DESKTOP_REHEARSAL_FAIL_START", "0.1.0-rc.3"),
    ("DESKTOP_REHEARSAL_SETTINGS", "0.0.900-rehearsal.1"),
  ] {
    std::env::set_var(k, v);
  }
  assert_eq!(hooks::var("NORMAL_DELAY"), None);
  assert_eq!(hooks::var("SETTINGS"), None);
  assert_eq!(hooks::normal_delay(), NORMAL_DELAY);
  assert_eq!(hooks::urgent_delay(), URGENT_DELAY);
  assert_eq!(hooks::hold(), super::machine::HOLD);
  assert!(!hooks::fail_start("0.1.0-rc.3"));
  const { assert!(!hooks::LOOPBACK_HTTP) };
  const { assert!(crate::updates::fetch::Fetcher::RELEASE.https_only) };
  const { assert!(Downloader::RELEASE.https_only) };
  assert!(matches!(
    crate::updates::fetch::Fetcher::RELEASE.fetch("http://127.0.0.1:9/desktop/releases.json"),
    Err(crate::updates::Error::Unavailable(m)) if m.contains("not https")
  ));
}

/// Rehearsal builds read the hooks (run with `--features rehearsal`).
#[cfg(feature = "rehearsal")]
#[test]
fn rehearsal_builds_read_their_hooks() {
  use super::hooks;
  std::env::set_var("DESKTOP_REHEARSAL_UNIT_TEST_ONLY", " 7 ");
  assert_eq!(hooks::var("UNIT_TEST_ONLY").as_deref(), Some("7"));
  const { assert!(hooks::LOOPBACK_HTTP) };
  const { assert!(!crate::updates::fetch::Fetcher::RELEASE.https_only) };
  const { assert!(!Downloader::RELEASE.https_only) };
}

#[test]
fn a_hold_window_may_wrap_midnight_or_not() {
  use super::machine::{in_window, window_end};
  let day = NOW - NOW % DAY;
  // The real hold wraps midnight.
  assert!(in_window(day + 3600, super::machine::HOLD));
  // A window inside one day.
  let w = (10 * 3600, 11 * 3600);
  assert!(!in_window(day + 10 * 3600 - 1, w));
  assert!(in_window(day + 10 * 3600, w));
  assert!(!in_window(day + 11 * 3600, w));
  assert_eq!(window_end(day + 10 * 3600 + 5, w), day + 11 * 3600);
  assert_eq!(window_end(day + 9 * 3600, w), day + 9 * 3600);
}

#[test]
fn a_download_due_before_the_next_check_wakes_the_schedule() {
  use super::machine::wake_for;
  // Due in 10 minutes, next hourly check in 90: wake at the due time.
  assert_eq!(wake_for(90 * 60, NOW + 600, NOW), 601);
  // Due after the next check: the check comes first.
  assert_eq!(wake_for(600, NOW + 3600, NOW), 600);
  // Already due: at once.
  assert_eq!(wake_for(600, NOW - 5, NOW), 1);
}

/// A release build's notice and state never name a rehearsal release, and a
/// rehearsal build's never name a production release (`policy::visible`).
#[cfg(not(feature = "rehearsal"))]
#[test]
fn the_notice_and_the_state_ignore_invisible_releases() {
  use crate::updates::check::{assess, Verdict};
  // A rehearsal build reading a production list sees nothing newer; a
  // release build reading a list with a (higher) rehearsal entry neither.
  let f = feed(vec![
    release("9.0.900-rehearsal.1", "stable"),
    release("0.1.0-rc.2", "stable"),
  ]);
  assert!(matches!(
    assess(&f, "0.1.0-rc.2", "stable", NOW),
    Ok(Verdict::Current { .. })
  ));
  let dir = temp("state-invisible");
  let apply = ok_apply();
  let mut u = updater(&dir, "https://6529.io/desktop/releases.json", &GOOD, &apply);
  u.running = "0.1.0-rc.2".into();
  assert_eq!(u.facts(Some(&f), None, None, None, NOW).newer, None);
}

// ---- website contract additions (2026-11-17) ----

#[test]
fn the_state_says_when_the_person_must_update_and_carries_the_notes() {
  let s = State::default();
  let mut f = facts();
  f.newer = Some(("0.1.0-rc.3".into(), false));
  f.notes = Some("What changed.".into());
  f.notes_url = Some("https://6529.io/desktop/releases#0.1.0-rc.3".into());
  let v = super::status::state(&s, &f, NOW);
  assert_eq!(v["mustUpdate"], false);
  assert!(v["mustUpdateWhy"].is_null());
  assert_eq!(v["releaseNotes"], "What changed.");
  assert_eq!(v["notesUrl"], "https://6529.io/desktop/releases#0.1.0-rc.3");
  f.below_min = true;
  let v = super::status::state(&s, &f, NOW);
  assert_eq!(
    (v["id"].as_str(), v["mustUpdate"].as_bool()),
    (Some("U5"), Some(true))
  );
  assert_eq!(v["mustUpdateWhy"], "below_minimum");
  f.unsafe_reason = Some("broken".into());
  let v = super::status::state(&s, &f, NOW);
  assert_eq!(v["mustUpdateWhy"], "unsafe");
  // From a list: the newest release's notes; a non-https notes_url is dropped.
  let dir = temp("state-notes");
  let apply = ok_apply();
  let mut u = updater(&dir, "https://6529.io/desktop/releases.json", &GOOD, &apply);
  u.running = RUNNING.into();
  let mut l = two();
  l.releases[0].notes_url = Some(format!("https://6529.io/desktop/releases#{NEXT}"));
  let fx = u.facts(Some(&l), None, None, None, NOW);
  assert_eq!(fx.notes, Some(format!("What changed in {NEXT}.")));
  assert_eq!(
    fx.notes_url,
    Some(format!("https://6529.io/desktop/releases#{NEXT}"))
  );
  l.releases[0].notes_url = Some("http://6529.io/x".into());
  assert_eq!(u.facts(Some(&l), None, None, None, NOW).notes_url, None);
}

/// U6 names when the download really starts: after a failed download's
/// retry time, and after the daily hold (rehearsal defect 4).
#[test]
fn waiting_shows_the_real_start_after_a_failure_or_in_the_hold() {
  let mut f = facts();
  f.newer = Some(("0.1.0-rc.3".into(), false));
  let mut s = State {
    due: Some(NOW - 60),
    retry_at: Some(NOW + 3600),
    ..State::default()
  };
  let v = super::status::state(&s, &f, NOW);
  assert_eq!(v["id"], "U6");
  assert_eq!(v["due"], NOW + 3600);
  // Due now, but inside the hold (23:15-02:00 UTC): its end.
  let midnight = NOW - NOW % DAY + DAY;
  s.retry_at = None;
  s.due = Some(midnight - 600);
  let v = super::status::state(&s, &f, midnight);
  assert_eq!(
    (v["id"].as_str(), v["due"].as_u64()),
    (Some("U6"), Some(midnight + 2 * 3600))
  );
  // Due and outside both: available (the download is about to start).
  let v = super::status::state(&s, &f, midnight + 3 * 3600);
  assert_eq!(v["id"], "U4");
}

/// The macOS rehearsal: refusals named the file under the user's home.
#[test]
fn refusals_carry_no_local_paths() {
  use super::osverify::without_paths;
  let home = Path::new("/Users/alice");
  let dmg =
    Path::new("/Users/alice/Library/Application Support/io.6529.desktop/update/download/x.dmg");
  let app = Path::new(
    "/Users/alice/Library/Application Support/io.6529.desktop/update/mac/mnt/6529 Desktop.app",
  );
  assert_eq!(
    without_paths(
      &format!("{}: code object is not signed at all", dmg.display()),
      &[dmg],
      Some(home)
    ),
    "x.dmg: code object is not signed at all"
  );
  assert_eq!(
    without_paths(
      &format!("{}/Contents/MacOS/node: invalid signature", app.display()),
      &[app],
      Some(home)
    ),
    "6529 Desktop.app/Contents/MacOS/node: invalid signature"
  );
  assert_eq!(
    without_paths(
      "hdiutil: attach failed - /Users/alice/tmp/m: No such file",
      &[],
      Some(home)
    ),
    "hdiutil: attach failed - ~/tmp/m: No such file"
  );
  // No home known, or "/" as home: the text stays as it is.
  assert_eq!(
    without_paths("/a/b: bad", &[], Some(Path::new("/"))),
    "/a/b: bad"
  );
  assert_eq!(without_paths("/a/b: bad", &[], None), "/a/b: bad");
}

#[cfg(feature = "auto-install")]
#[test]
fn a_busy_reason_is_one_plain_short_line() {
  use crate::bridge::updater::busy_reason;
  assert_eq!(
    busy_reason(Some("An upload is in progress")),
    "An upload is in progress"
  );
  assert_eq!(busy_reason(Some("a\nb\u{7}c")), "abc");
  assert_eq!(busy_reason(Some(&"x".repeat(500))).len(), 120);
  assert_eq!(
    busy_reason(None),
    "Something is still in progress in 6529 Desktop"
  );
  assert_eq!(
    busy_reason(Some("   ")),
    "Something is still in progress in 6529 Desktop"
  );
}

/// The start order the probation depends on (lib.rs, web_server.rs): the
/// updater checks for rollback before starting the bridge and wallet,
/// then the web server, window and engine can start,
/// and the health watch waits for the page.
#[test]
fn the_updater_runs_before_node_and_the_window_and_sees_readiness() {
  let lib = include_str!("../../lib.rs");
  let at = |s: &str| lib.find(s).unwrap_or_else(|| panic!("lib.rs lost {s}"));
  assert!(at("bridge::updater::recover(&handle)") < at("bridge::setup(&handle)"));
  assert!(at("bridge::setup(&handle)") < at("web_server::start_in_background("));
  assert!(at("bridge::setup(&handle)") < at("window::build_main_window("));
  assert!(at("bridge::setup(&handle)") < at("engine::setup(&handle)"));
  let ws = include_str!("../../web_server.rs");
  assert!(!ws.contains("updater::web_ready"));
  assert!(include_str!("../../deeplink.rs").contains("PageSignal::Interactive"));
  assert!(include_str!("../../window.rs").contains("PageSignal::Loaded"));
}

#[test]
fn a_ready_retry_shows_restart_to_update_not_the_failed_try() {
  // The macOS rehearsal: the app killed during its install; at the next
  // start the try counts as failed, the release is checked and ready again.
  let mut s = State {
    result: Some(super::machine::Outcome {
      word: "FAILED".into(),
      version: "0.1.0-rc.3".into(),
      at: NOW,
      why: "the installer ended without installing it".into(),
    }),
    ..State::default()
  };
  let mut f = facts();
  f.newer = Some(("0.1.0-rc.3".into(), false));
  assert_eq!(id_of(&s, &f, NOW).0, "U11");
  s.ready = Some(super::machine::Ready {
    version: "0.1.0-rc.3".into(),
    name: "6529-Desktop_0.1.0-rc.3_macos-arm64.dmg".into(),
    size: 1,
    sha256: "a".repeat(64),
  });
  assert_eq!(id_of(&s, &f, NOW).0, "U8");
  // Ready, but running from the disk image: U14, never "Restart to update".
  f.cannot_install = Some("move it to Applications".into());
  assert_eq!(id_of(&s, &f, NOW).0, "U14");
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn appimage_installs_then_requires_the_main_page_or_a_permitted_rollback() {
  use super::linux::LinuxSwap;
  use std::os::unix::fs::PermissionsExt;
  const OLD: &[u8] = b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0\x02\0\x3e\0previous";
  const NEW: &[u8] = b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0\x02\0\x3e\0replacement";
  for case in [
    "healthy",
    "recover",
    "disallowed",
    "changed",
    "corrupt",
    "cleanup",
    "retry",
    "withdrawn",
    "different-copy",
    "swap-failed",
    "undo-failed",
  ] {
    let dir = temp(&format!("appimage-{case}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.join("Desktop.AppImage");
    std::fs::write(&path, OLD).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut list = two();
    for r in &mut list.releases {
      r.files = vec![file(
        &format!("6529-Desktop_{}_linux-x86_64.AppImage", r.version),
        if r.version == RUNNING { OLD } else { NEW },
      )];
    }
    let (base, _) = serve(move |_, _| ok(NEW));
    let apply = LinuxSwap(Ok(path.clone()));
    let fake = ok_apply();
    let mut u = updater(&dir, &format!("{base}/desktop/releases.json"), &GOOD, &fake);
    u.platform = Some(Platform::LinuxX64);
    u.apply = &apply;
    if case == "healthy" {
      let mut missing = list.clone();
      missing.releases[1].files.clear();
      let status = u.facts(Some(&missing), Some(Ok(())), Some(NOW), None, NOW);
      assert_eq!(id_of(&u.load(), &status, NOW).0, "U14");
      assert!(status.cannot_install.unwrap().contains("manually"));
      missing.unsafe_versions.push(UnsafeVersion {
        version: RUNNING.into(),
        reason: "The publisher withdrew this version".into(),
      });
      let facts = u.facts(Some(&missing), Some(Ok(())), Some(NOW), None, NOW);
      let state = super::status::state(&u.load(), &facts, NOW);
      assert_eq!(state["id"], "U12");
      assert_eq!(state["canInstall"], false);
      assert!(state["note"].as_str().unwrap().contains("manually"));
    }
    let download = u.on_list(&list, NOW, true, &mut zero_rng, &mut |_, _| {});
    assert!(matches!(download, Outcome::Ready(_)), "{download:?}");
    if case == "changed" {
      let status = || u.facts(Some(&list), Some(Ok(())), Some(NOW), None, NOW);
      assert!(status().cannot_install.is_none());
      std::fs::write(
        &path,
        b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0\x02\0\x3e\0other",
      )
      .unwrap();
      assert!(status().cannot_install.is_some());
      assert!(u.install(&list, NOW, true).is_err());
      assert_eq!(
        std::fs::read(&path).unwrap(),
        b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0\x02\0\x3e\0other"
      );
      std::fs::remove_dir_all(&dir).unwrap();
      continue;
    }
    let slot = std::fs::read_dir(&dir)
      .unwrap()
      .flatten()
      .find(|e| e.file_name().to_string_lossy().starts_with(".6529-update-"))
      .unwrap()
      .path();
    let previous = slot.join("previous");
    if case == "healthy" {
      for pause in ["withdrawn", "busy", "expired", "hold"] {
        let mut latest = list.clone();
        let at = match pause {
          "withdrawn" => {
            latest.releases.remove(0);
            NOW
          }
          "expired" => NOW + (policy::LIST_FRESH_DAYS + 1) * DAY,
          "hold" => NOW - NOW % DAY + 23 * 3600 + 30 * 60,
          _ => NOW,
        };
        let result = u.install_if(
          &list,
          NOW,
          pause != "hold",
          || {
            assert_eq!(std::fs::read(&previous).unwrap(), NEW);
            Ok((latest.clone(), at))
          },
          || {
            assert_eq!(pause, "busy");
            Err("wallet request".into())
          },
        );
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), OLD);
        assert!(!previous.exists());
        let state = u.load();
        assert!(state.tries.is_empty());
        assert!(state.ready.is_some());
        assert!(state.image.is_none());
        assert_eq!(state.phase, Phase::Idle);
      }
    }
    if matches!(case, "swap-failed" | "undo-failed") {
      let result = u.install_if(
        &list,
        NOW,
        true,
        || Ok((list.clone(), NOW)),
        || {
          if case == "undo-failed" {
            // Reproduce the pair on disk when the exchange succeeded but undo failed.
            let saved = slot.join("saved");
            std::fs::rename(&path, &saved).unwrap();
            std::fs::rename(&previous, &path).unwrap();
            std::fs::rename(&saved, &previous).unwrap();
          }
          std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o500)).unwrap();
          Ok(())
        },
      );
      std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o700)).unwrap();
      assert!(result.is_err());
      let state = u.load();
      if case == "swap-failed" {
        assert_eq!(std::fs::read(&path).unwrap(), OLD);
        assert_eq!(state.phase, Phase::Idle);
        assert!(state.image.is_none());
        assert_eq!(state.tries.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
        continue;
      }
      assert!(matches!(state.phase, Phase::Installing { .. }));
      assert!(state.image.is_some());
      assert!(state.tries.is_empty());
    } else {
      assert_eq!(u.install(&list, NOW, case != "healthy").unwrap(), NEXT);
    }
    assert_eq!(std::fs::read(&path).unwrap(), NEW);
    assert_eq!(std::fs::read(&previous).unwrap(), OLD);
    u.running = NEXT.into();
    assert!(!u.at_start(Some(&list), NOW + 1).unwrap());
    assert!(!u.healthy(NOW + HEALTHY_SECS + 2, true));
    assert!(previous.exists());
    if matches!(case, "healthy" | "cleanup" | "different-copy") {
      if case == "different-copy" {
        const THIRD: &[u8] = b"\x7fELF\x02\x01\x01\0AI\x02\0\0\0\0\0\x02\0\x3e\0next";
        let (site, _) = serve(move |_, _| ok(THIRD));
        let mut later = list.clone();
        later.releases.insert(
          0,
          Release {
            files: vec![file(
              &format!("6529-Desktop_{LATER}_linux-x86_64.AppImage"),
              THIRD,
            )],
            ..release(LATER, "stable")
          },
        );
        let other_path = dir.join("Another.AppImage");
        std::fs::copy(&path, &other_path).unwrap();
        let other = LinuxSwap(Ok(other_path.clone()));
        let another = Updater {
          platform: Some(Platform::LinuxX64),
          running: NEXT.into(),
          apply: &other,
          ..updater(&dir, &format!("{site}/desktop/releases.json"), &GOOD, &fake)
        };
        let before = u.load();
        assert!(!another.at_start(Some(&list), NOW + 2).unwrap());
        another.web_ready(NOW + 3);
        assert!(!another.healthy(NOW + 4, true));
        assert_eq!(another.load().phase, Phase::Idle);
        assert_ne!(u.update_dir(), another.update_dir());
        u.set_switches(Some(false), Some(false)).unwrap();
        assert!(!another.load().check && !another.load().auto);
        assert!(matches!(
          another.on_list(&later, NOW, true, &mut zero_rng, &mut |_, _| {}),
          Outcome::Ready(_)
        ));
        assert!(another
          .install(&later, NOW, false)
          .unwrap_err()
          .contains("paused"));
        assert_eq!(std::fs::read(&other_path).unwrap(), NEW);
        another.set_switches(Some(true), Some(true)).unwrap();
        let facts = another.facts(Some(&later), Some(Ok(())), Some(NOW), None, NOW);
        assert_eq!(id_of(&another.load(), &facts, NOW).0, "U8");
        assert_eq!(another.install(&later, NOW, false).unwrap(), LATER);
        assert_eq!(std::fs::read(&other_path).unwrap(), THIRD);
        assert_eq!(std::fs::read(&path).unwrap(), NEW);
        assert_eq!(std::fs::read(&previous).unwrap(), OLD);
        assert_eq!(u.load(), before);
      }
      let lock =
        (case == "cleanup").then(|| updater_6529::appimage::AppImage::open(&path).unwrap());
      u.web_ready(NOW + 5);
      assert!(u.healthy(NOW + 5 + HEALTHY_SECS, false));
      if let Some(lock) = lock {
        assert!(previous.exists());
        assert!(u.load().image.unwrap().retire);
        drop(lock);
        assert!(!u.at_start(Some(&list), NOW + 6 + HEALTHY_SECS).unwrap());
      }
      assert!(!previous.exists());
      assert!(u.load().image.is_none());
      assert_eq!(u.load().result.unwrap().word, "UPDATED");
    } else {
      if case == "disallowed" {
        list.min_supported = Some(NEXT.into());
      }
      if case == "corrupt" {
        std::fs::write(&previous, b"broken").unwrap();
      }
      for n in 1..MAX_LAUNCHES {
        assert!(!u.at_start(Some(&list), NOW + 10 + u64::from(n)).unwrap());
      }
      if matches!(case, "retry" | "withdrawn") {
        // The state reached disk but the process stopped before exchange.
        let attempt = u
          .edit(|s| s.on_start_with(NEXT, NOW + 99, true, true))
          .unwrap();
        assert!(matches!(attempt, Start::GoBack { .. }));
        if case == "withdrawn" {
          list.min_supported = Some(NEXT.into());
        }
      }
      let restored = u.at_start(Some(&list), NOW + 100).unwrap();
      assert_eq!(
        restored,
        matches!(case, "recover" | "retry" | "undo-failed")
      );
      if restored {
        assert_eq!(std::fs::read(&path).unwrap(), OLD);
        u.running = RUNNING.into();
        assert!(!u.at_start(Some(&list), NOW + 101).unwrap());
        assert!(!u.healthy(NOW + 102, true));
        assert!(matches!(
          u.load().phase,
          Phase::Watching {
            back: Back::NotAllowed,
            ..
          }
        ));
        assert_eq!(std::fs::read(&previous).unwrap(), NEW);
        u.web_ready(NOW + 103);
        assert!(u.healthy(NOW + 104, true));
        assert!(!previous.exists());
        assert_eq!(u.load().result.unwrap().word, "ROLLED_BACK");
      } else {
        assert_eq!(std::fs::read(&path).unwrap(), NEW);
        assert!(previous.exists());
      }
    }
    std::fs::remove_dir_all(&dir).unwrap();
  }
}

fn appimage_after_failed_starts() -> State {
  use super::machine::ImageUpdate;
  let plan = offered(&two(), RUNNING, Platform::WindowsX64, NOW).unwrap();
  let mut state = ready_state(&plan);
  state.image = Some(ImageUpdate {
    installation: "test".into(),
    candidate: Ready::of(NEXT, &plan.file),
    previous: Ready::of(RUNNING, plan.from_file.as_ref().unwrap()),
    rollback_attempts: 0,
    restored: false,
    retire: false,
  });
  state.begin_install(&plan, NOW).unwrap();
  for _ in 0..MAX_LAUNCHES {
    assert_eq!(state.on_start(NEXT, NOW, true), Start::Watch);
  }
  state
}

#[test]
fn failed_appimage_recovery_refuses_only_the_candidate() {
  let mut state = appimage_after_failed_starts();
  assert!(matches!(
    state.on_start(NEXT, NOW, true),
    Start::GoBack { to } if to == RUNNING
  ));
  let refused = state.refused.clone();
  assert_eq!(refused.len(), 1);
  assert_eq!(refused[0].version, NEXT);
  for _ in 0..MAX_LAUNCHES {
    assert_eq!(state.on_start(RUNNING, NOW, true), Start::Watch);
  }
  let why = "the previous release also failed its startup check";
  assert_eq!(
    state.on_start(RUNNING, NOW, true),
    Start::StuckOnProbation(why.into())
  );
  assert_eq!(state.phase, Phase::Idle);
  assert_eq!(state.refused, refused);
  let result = state.result.unwrap();
  assert_eq!(result.word, "FAILED");
  assert_eq!(result.version, NEXT);
  assert_eq!(result.why, why);
}

#[test]
fn failed_appimage_rollbacks_have_a_persistent_limit() {
  let mut state = appimage_after_failed_starts();
  for attempt in 1..=MAX_TRIES {
    assert!(matches!(
      state.on_start_with(NEXT, NOW, true, true),
      Start::GoBack { .. }
    ));
    state.go_back_failed(NOW, "The drive is busy");
    state = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(state.image.as_ref().unwrap().rollback_attempts, attempt);
  }
  // The final exchange can take effect even when it reports an error.
  let mut restored = state.clone();
  assert_eq!(restored.on_start(RUNNING, NOW, true), Start::Watch);
  assert!(restored.image.as_ref().unwrap().restored);
  assert!(!restored.healthy(RUNNING, NOW, true));
  restored.web_ready(RUNNING, NOW);
  assert!(restored.healthy(RUNNING, NOW, true));
  assert_eq!(restored.result.unwrap().word, "ROLLED_BACK");

  assert_eq!(state.on_start(NEXT, NOW, true), Start::Nothing);
  assert_eq!(state.result.unwrap().word, "FAILED");
}
