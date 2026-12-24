// OWNER: auto-update
//
// What a verified release list lets this build install, as the 6529
// Validator decides it (its `updater::offered`, `releases::assess` and
// `releases::may_go_back`, release/0.1.0-rc.21), applied to Desktop:
//
// 1. The running build must be listed (its version in the list): an
//    unlisted build (a local or development build) installs nothing. The
//    validator finds itself by `software_id`; Desktop by its version (it
//    has no `release.json` compiled in), and the channel is the listed
//    entry's own.
// 2. The newest release offered on that channel (stable, plus test for a
//    test entry) must be newer than the running one.
// 3. The list must be at most `LIST_FRESH_DAYS` old to install anything.
// 4. That release must not be in `unsafe_versions`, nor below
//    `min_supported`. (The validator also has a chain floor; Desktop has
//    no chain.) The validator does not fall back to an older release when
//    the newest is refused; neither does Desktop.
// 5. The list must name exactly one installer for this platform, named
//    `6529-Desktop_<version>_<platform suffix>`.
// 6. Going back after a failed start (probation) is only to an adjacent
//    release (`between`) that the list still allows (`may_go_back`).

use crate::updates::feed::{Feed, Release, ReleaseFile, STABLE, TEST};
use crate::updates::version::Version;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// The pre-release prefix of rehearsal releases (`0.0.900-rehearsal.N`):
/// versions no production build ever runs (docs/release-checklist.md, 5a).
pub const REHEARSAL_PRE: &str = "rehearsal";

/// A rehearsal version: its pre-release is `rehearsal` or `rehearsal.N`.
pub fn is_rehearsal(version: &str) -> bool {
  version
    .split_once('-')
    .is_some_and(|(_, pre)| pre == REHEARSAL_PRE || pre.starts_with("rehearsal."))
}

/// Whether this build sees `r` at all: a release build only non-rehearsal
/// releases, a rehearsal build only rehearsal ones. So a rehearsal list
/// replayed to a release build lists nothing it runs or may install.
pub fn visible(r: &Release, rehearsal_build: bool) -> bool {
  is_rehearsal(&r.version) == rehearsal_build
}

/// No list dated further ahead than this counts as fresh (a signer clock
/// error must not extend the 30 days).
pub const FUTURE_SLACK: u64 = 24 * 60 * 60;

/// A list older than this installs nothing (the validator's
/// `LIST_FRESH_DAYS`): a computer held back from newer lists can't keep an
/// old one in force for ever.
pub const LIST_FRESH_DAYS: u64 = 30;

/// The first release that requires both signatures. Once running this or
/// a newer version, never go back across the boundary, even with a fresh
/// dual-signed list and a way back prepared by an older updater.
pub const FIRST_DUAL_SIGNATURE_RELEASE: &str = "0.1.0-rc.6";

/// The installers Desktop publishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
  /// The NSIS per-user installer, `_windows-x64-setup.exe`.
  WindowsX64,
  /// Apple silicon and Intel both install the universal disk image.
  /// The legacy arm64 name would also offer it to incompatible rc.4 Macs.
  MacArm64,
  MacX64,
  LinuxX64,
}

impl Platform {
  /// This build's platform; none where Desktop publishes no installer.
  pub fn current() -> Option<Platform> {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
      Some(Platform::WindowsX64)
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
      Some(Platform::MacArm64)
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
      Some(Platform::MacX64)
    } else if cfg!(all(
      target_os = "linux",
      target_arch = "x86_64",
      feature = "auto-install"
    )) {
      Some(Platform::LinuxX64)
    } else {
      None
    }
  }

  pub fn suffix(self) -> &'static str {
    match self {
      Platform::WindowsX64 => "_windows-x64-setup.exe",
      Platform::LinuxX64 => "_linux-x86_64.AppImage",
      Platform::MacArm64 | Platform::MacX64 => "_macos-universal.dmg",
    }
  }

  /// The one file of `release` for this platform, by its exact name
  /// `6529-Desktop_<version><suffix>`. Two such names, or none: none.
  pub fn pick(self, release: &Release) -> Option<&ReleaseFile> {
    let want = format!("6529-Desktop_{}{}", release.version, self.suffix());
    updater_6529::unique(&release.files, |f| f.name == want)
  }
}

/// Whether and how a release that fails its probation can be undone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Back {
  /// To the release that ran before.
  Yes,
  /// Not: the list holds a release between the two.
  Between,
  /// Not: the list no longer allows the release that ran before.
  NotAllowed,
}

/// What a list says to the running build, the validator's `assess` in
/// part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Own {
  /// The running release's version.
  pub current: String,
  /// Its version is in the list.
  pub listed: bool,
  /// The channel it follows: its entry's, or (unlisted) `test` for a
  /// pre-release and `stable` otherwise.
  pub channel: String,
}

pub fn own(feed: &Feed, running: &str) -> Own {
  own_on(feed, running, STABLE)
}

/// [`own`] for a build compiled to follow `build_channel`: a build made
/// with `DESKTOP_UPDATE_CHANNEL=test` follows `test` whatever channel its
/// own entry is listed on. Desktop's addition to the validator's rule, for
/// the one-time bridge of the release standard's Q1: 0.1.0-rc.3 is listed
/// on `stable` once (so rc.2 builds, which follow `stable`, hear of it),
/// while rc.3 builds, compiled to follow `test`, hear of rc.4 on `test`.
pub fn own_on(feed: &Feed, running: &str, build_channel: &str) -> Own {
  let mut me = own_listed(feed, running);
  if build_channel == TEST {
    me.channel = TEST.to_string();
  }
  me
}

fn own_listed(feed: &Feed, running: &str) -> Own {
  let parsed = Version::parse(running).ok();
  let entry = feed
    .releases
    .iter()
    .filter(|r| visible(r, crate::updates::REHEARSAL))
    .find(|r| same(&r.version, running));
  match entry {
    Some(r) => Own {
      current: r.version.clone(),
      listed: true,
      channel: r.channel.clone(),
    },
    None => Own {
      current: running.to_string(),
      listed: false,
      channel: if parsed.is_some_and(|v| v.is_pre_release()) {
        TEST
      } else {
        STABLE
      }
      .to_string(),
    },
  }
}

/// Two versions the same in Semantic Versioning's order (both must parse).
pub fn same(a: &str, b: &str) -> bool {
  matches!(
    (Version::parse(a), Version::parse(b)),
    (Ok(x), Ok(y)) if x.cmp(&y) == Ordering::Equal
  )
}

fn offered_on<'a>(feed: &'a Feed, channel: &str) -> impl Iterator<Item = &'a Release> {
  let channel = channel.to_string();
  feed
    .releases
    .iter()
    .filter(|r| visible(r, crate::updates::REHEARSAL))
    .filter(move |r| r.channel == STABLE || r.channel == channel)
}

fn is_unsafe(feed: &Feed, version: &str) -> bool {
  let v = Version::parse(version).ok();
  feed.unsafe_versions.iter().any(|u| {
    u.version == version
      || (v.as_ref())
        .zip(Version::parse(&u.version).ok())
        .is_some_and(|(a, b)| a.cmp(&b) == Ordering::Equal)
  })
}

fn at_least_min(feed: &Feed, v: &Version) -> bool {
  feed
    .min_supported
    .as_deref()
    .is_none_or(|m| Version::parse(m).is_ok_and(|f| *v >= f))
}

/// The validator's `releases::may_go_back` without the chain floor: the
/// list still holds `version`, it is older, not listed unsafe and not below
/// `min_supported`. Desktop also prevents recovery across the enforcement
/// boundary. Historical transitions and rehearsal pairs below that boundary
/// do not cross it.
pub fn may_go_back(feed: &Feed, version: &str, current: &str) -> bool {
  let (Ok(v), Ok(running), Ok(floor)) = (
    Version::parse(version),
    Version::parse(current),
    Version::parse(FIRST_DUAL_SIGNATURE_RELEASE),
  ) else {
    return false;
  };
  v < running
    && (running < floor || v >= floor)
    && feed
      .releases
      .iter()
      .any(|r| r.version == version && visible(r, crate::updates::REHEARSAL))
    && !is_unsafe(feed, version)
    && at_least_min(feed, &v)
}

/// The validator's `between`: the list holds a release, or names an unsafe
/// one, strictly between `low` and `high`. A bound that does not parse
/// counts as true (going back is then refused).
pub fn between(feed: &Feed, low: &str, high: &str) -> bool {
  let (Ok(lo), Ok(hi)) = (Version::parse(low), Version::parse(high)) else {
    return true;
  };
  let inside = |v: &str| Version::parse(v).is_ok_and(|x| x > lo && x < hi);
  feed.releases.iter().any(|r| inside(&r.version))
    || feed.unsafe_versions.iter().any(|u| inside(&u.version))
}

/// The going-back rule of the validator's `offered`: `between` first, then
/// `may_go_back`, then yes. `may_go_back` is passed in so the validator's
/// vectors (which give it) can drive it.
pub fn back_rule(feed: &Feed, current: &str, latest: &str, may_go_back: bool) -> Back {
  if between(feed, current, latest) {
    Back::Between
  } else if !may_go_back {
    Back::NotAllowed
  } else {
    Back::Yes
  }
}

/// A release this build may install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
  /// The running release.
  pub from: String,
  /// The release to install.
  pub version: String,
  /// Its installer for this platform, as the list names it.
  pub file: ReleaseFile,
  /// Marked urgent (any severity but `normal`).
  pub urgent: bool,
  /// Whether a failed probation can go back to `from`.
  pub back: Back,
  /// `from`'s installer for this platform, when the list names it (the
  /// Windows way back).
  pub from_file: Option<ReleaseFile>,
}

/// Why nothing installs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Nothing {
  /// The running build is not in the list.
  Unlisted,
  /// No newer release on its channel.
  NotNewer,
  /// The list is older than `LIST_FRESH_DAYS`.
  StaleList,
  /// The newest release may not be installed (unsafe, below the minimum,
  /// a version that can't be read, no installer for this platform).
  NotAllowed(String),
}

impl std::fmt::Display for Nothing {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      Nothing::Unlisted => f.write_str("this version is not in 6529's release list"),
      Nothing::NotNewer => f.write_str("no newer version"),
      Nothing::StaleList => write!(
        f,
        "the release list is more than {LIST_FRESH_DAYS} days old, so updates don't install by themselves"
      ),
      Nothing::NotAllowed(why) => f.write_str(why),
    }
  }
}

/// What `feed` (already verified) lets the build running `running` install
/// on `platform` at `now` (Unix seconds).
pub fn offered(feed: &Feed, running: &str, platform: Platform, now: u64) -> Result<Plan, Nothing> {
  offered_for(feed, running, STABLE, platform, now)
}

/// The same time bounds apply before running an installer in either direction.
/// An old cached list must not authorize a recovery after it stops authorizing
/// a forward install.
pub(super) fn check_freshness(feed: &Feed, now: u64) -> Result<(), Nothing> {
  if now.saturating_sub(feed.published_unix()) > LIST_FRESH_DAYS * 86_400 {
    return Err(Nothing::StaleList);
  }
  check_publication_time(feed, now).map_err(Nothing::NotAllowed)
}

/// Apply the same clock tolerance to incoming lists and cached installers.
pub(crate) fn check_publication_time(feed: &Feed, now: u64) -> Result<(), String> {
  if feed.published_unix() > now.saturating_add(FUTURE_SLACK) {
    return Err("the release list is dated more than a day ahead of this computer's clock".into());
  }
  Ok(())
}

/// [`offered`] for a build compiled to follow `build_channel`.
pub fn offered_for(
  feed: &Feed,
  running: &str,
  build_channel: &str,
  platform: Platform,
  now: u64,
) -> Result<Plan, Nothing> {
  let (me, latest) = candidate(feed, running, build_channel, now)?;
  let file = platform.pick(latest).cloned().ok_or_else(|| {
    Nothing::NotAllowed(format!(
      "the list names no installer of {} for this computer",
      latest.version
    ))
  })?;
  Ok(make_plan(feed, me, latest, platform, file))
}

/// Notices and installation must agree even when the newest entry is refused.
pub(crate) fn candidate<'a>(
  feed: &'a Feed,
  running: &str,
  build_channel: &str,
  now: u64,
) -> Result<(Own, &'a Release), Nothing> {
  let me = own_on(feed, running, build_channel);
  if !me.listed {
    return Err(Nothing::Unlisted);
  }
  let cur = Version::parse(&me.current)
    .map_err(|_| Nothing::NotAllowed("this version can't be read".into()))?;
  let latest = offered_on(feed, &me.channel)
    .max_by(|a, b| a.version().cmp(&b.version()))
    .ok_or(Nothing::NotNewer)?;
  let v = Version::parse(&latest.version)
    .map_err(|_| Nothing::NotAllowed("its version can't be read".into()))?;
  if v <= cur {
    return Err(Nothing::NotNewer);
  }
  check_freshness(feed, now)?;
  if is_unsafe(feed, &latest.version) {
    return Err(Nothing::NotAllowed(format!(
      "{} is listed unsafe",
      latest.version
    )));
  }
  if !at_least_min(feed, &v) {
    return Err(Nothing::NotAllowed(format!(
      "{} is below the list's minimum",
      latest.version
    )));
  }
  Ok((me, latest))
}

fn make_plan(
  feed: &Feed,
  me: Own,
  latest: &Release,
  platform: Platform,
  file: ReleaseFile,
) -> Plan {
  let back = back_rule(
    feed,
    &me.current,
    &latest.version,
    may_go_back(feed, &me.current, &latest.version),
  );
  let from_file = feed
    .releases
    .iter()
    .find(|r| r.version == me.current)
    .and_then(|r| platform.pick(r).cloned());
  Plan {
    from: me.current,
    version: latest.version.clone(),
    file,
    urgent: latest.is_urgent(),
    back,
    from_file,
  }
}
