// OWNER: auto-update
//
// Test hooks for the automatic update rehearsal (docs/release-checklist.md,
// 5a), so a rehearsal does not wait out the real 30 minutes to 12 hours, the
// real vote hold or a real crash. They exist only in rehearsal builds (Cargo
// feature `rehearsal`, never shipped): in every other build each function
// below returns the production value and reads nothing from the
// environment, and the variable names are not even compiled in (tests.rs
// `release_builds_have_no_rehearsal_hooks` fails otherwise).
//
// | Variable (rehearsal builds only) | Effect |
// | --- | --- |
// | `DESKTOP_REHEARSAL_NORMAL_DELAY=<lo>-<hi>` | a normal release downloads `lo..=hi` seconds after it was first seen (instead of 30 min to 12 h) |
// | `DESKTOP_REHEARSAL_URGENT_DELAY=<lo>-<hi>` | the same for an urgent release (instead of 0 to 30 min) |
// | `DESKTOP_REHEARSAL_HOLD=<start>-<end>` | the daily hold, in seconds of the UTC day (instead of 23:15 to 02:00); `start > end` wraps past midnight |
// | `DESKTOP_REHEARSAL_FAIL_START=<version>` | a start of exactly that release quits before its web server is ready (a release that does not run properly) |
// | `DESKTOP_REHEARSAL_SETTINGS=0.0.900-rehearsal.1` | the first synthetic app agrees to the update settings prompt |
//
// Rehearsal builds also read their list and downloads over plain http from
// 127.0.0.1 (`LOOPBACK_HTTP`), so the rehearsal list can be served from the
// rehearsal computer itself; release builds are https only.

use super::machine;

/// Plain http to `http://127.0.0.1:<port>/` is allowed for the list and the
/// downloads: rehearsal builds only.
pub const LOOPBACK_HTTP: bool = cfg!(feature = "rehearsal");

/// The value of `DESKTOP_REHEARSAL_<name>` in a rehearsal build; none in
/// every other build.
pub fn var(name: &str) -> Option<String> {
  #[cfg(feature = "rehearsal")]
  {
    std::env::var(format!("DESKTOP_REHEARSAL_{name}"))
      .ok()
      .map(|v| v.trim().to_string())
      .filter(|v| !v.is_empty())
  }
  #[cfg(not(feature = "rehearsal"))]
  {
    let _ = name;
    None
  }
}

/// `<a>-<b>` as two numbers.
fn pair(name: &str) -> Option<(u64, u64)> {
  let v = var(name)?;
  let (a, b) = v.split_once('-')?;
  Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

/// A delay range `lo..=hi`, with `lo <= hi`.
fn delay(name: &str, real: (u64, u64)) -> (u64, u64) {
  pair(name).filter(|(lo, hi)| lo <= hi).unwrap_or(real)
}

pub fn normal_delay() -> (u64, u64) {
  delay("NORMAL_DELAY", machine::NORMAL_DELAY)
}

pub fn urgent_delay() -> (u64, u64) {
  delay("URGENT_DELAY", machine::URGENT_DELAY)
}

/// The daily hold, in seconds of the UTC day.
pub fn hold() -> (u64, u64) {
  const DAY: u64 = 24 * 3600;
  pair("HOLD")
    .filter(|(s, e)| *s < DAY && *e < DAY && s != e)
    .unwrap_or(machine::HOLD)
}

/// Whether this start of `running` must fail on purpose.
pub fn fail_start(running: &str) -> bool {
  var("FAIL_START").is_some_and(|v| super::policy::same(&v, running))
}

/// The packaged test exercises the bridge, persistence and upgrade. Only the
/// first synthetic host has a scripted answer to the update settings dialog.
#[cfg(feature = "rehearsal")]
pub fn settings_fixture(running: &str) -> bool {
  running == "0.0.900-rehearsal.1" && var("SETTINGS").as_deref() == Some(running)
}

#[cfg(all(test, feature = "rehearsal"))]
#[test]
fn settings_answer_only_matches_the_first_test_build() {
  let first = "0.0.900-rehearsal.1";
  std::env::set_var("DESKTOP_REHEARSAL_SETTINGS", "0.1.0-rc.11");
  assert!(!settings_fixture("0.1.0-rc.11"));
  assert!(!settings_fixture(first));
  std::env::set_var("DESKTOP_REHEARSAL_SETTINGS", first);
  assert!(settings_fixture(first));
  assert!(!settings_fixture("0.0.900-rehearsal.2"));
  std::env::remove_var("DESKTOP_REHEARSAL_SETTINGS");
  assert!(!settings_fixture(first));
}
