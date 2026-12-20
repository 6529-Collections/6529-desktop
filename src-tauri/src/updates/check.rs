// OWNER: signing
//
// What the app makes of a release list (docs/updates.md, "What the app
// does"). Pure: the caller hands it bytes, the list it holds and the time.
//
// - The signatures first (`sig::verify`): a list not signed with Desktop's
//   key, or (from 0.1.0-rc.6) without a post-quantum co-signature verified
//   by a key the build trusts, is refused whole. The list held on disk goes
//   through the same check whenever it is read (fetch.rs).
// - Rollback: the list held on disk is the floor. A list with a lower
//   sequence is refused (a stale or replayed copy cannot hide a newer
//   release); the same sequence changes nothing; a higher one replaces it.
// - Staleness: a list signed more than `STALE_AFTER_SECS` ago still
//   announces a newer release, but never makes the app say "up to date".
// - The answer: the newest release on this build's channel above the
//   running version, or "current". Nothing is downloaded or installed.
//   Linux builds (all but unit tests) consider only releases that list a
//   Linux AppImage.

use super::feed::{Feed, Release, STABLE, TEST};
use super::version::Version;
use super::{sig, Error, Trust, STALE_AFTER_SECS};

/// A list that verified, with its bytes (to keep on disk as the floor).
#[derive(Clone, Debug)]
pub struct Held {
  pub json: Vec<u8>,
  pub sig: Vec<u8>,
  pub feed: Feed,
}

impl Held {
  /// Verifies a pair ([`sig::verify`]: the ECDSA signature and the
  /// post-quantum co-signature) and holds it.
  pub fn verify(json: &[u8], sig: &[u8], trust: &Trust) -> Result<Self, Error> {
    let feed = sig::verify(json, sig, trust)?;
    Ok(Held {
      json: json.to_vec(),
      sig: sig.to_vec(),
      feed,
    })
  }
}

/// What the app tells the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
  /// No newer release on this build's channel.
  Current { version: String, sequence: u64 },
  /// A newer release: its entry, and where people download it.
  Available {
    release: Box<Release>,
    download_page: String,
    sequence: u64,
  },
}

/// The result of one check: the answer, and a newer verified list to keep
/// as the floor (written to disk by the caller), if any.
#[derive(Debug)]
pub struct Outcome {
  pub verdict: Result<Verdict, Error>,
  pub keep: Option<Held>,
}

/// After a failed check, only a transport failure or a replay leaves the
/// verified list eligible for a download. Never use a superseded floor if
/// its replacement could not be saved, or proceed after a content refusal.
/// The caller reads and verifies the held pair again for this step.
pub fn download_feed(answer: &Result<Verdict, Error>, held: Option<Feed>) -> Option<Feed> {
  match answer {
    Ok(_) | Err(Error::Unavailable(_) | Error::RolledBack(..)) => held,
    Err(_) => None,
  }
}

/// Whether a build on `channel` hears of a release on `release_channel`.
fn hears(channel: &str, release_channel: &str) -> bool {
  match channel {
    TEST => release_channel == TEST || release_channel == STABLE,
    _ => release_channel == STABLE,
  }
}

/// Linux builds announce only releases that list a Linux AppImage. Off in
/// unit tests, whose shared lists carry Windows and macOS files only; the
/// rule itself is tested through [`assess_with`].
const LINUX_FILE_REQUIRED: bool = cfg!(all(target_os = "linux", not(test)));

/// Whether `release` lists its Linux AppImage,
/// `6529-Desktop_<version>_linux-x86_64.AppImage` (exact name).
pub fn lists_linux_appimage(release: &Release) -> bool {
  let want = format!("6529-Desktop_{}_linux-x86_64.AppImage", release.version);
  release.files.iter().any(|f| f.name == want)
}

/// The answer from a list already chosen.
pub fn assess(feed: &Feed, current: &str, channel: &str, now: u64) -> Result<Verdict, Error> {
  assess_with(feed, current, channel, now, LINUX_FILE_REQUIRED)
}

/// [`assess`], with `linux_only`: announce only a release that lists the
/// Linux AppImage (a release for Windows and macOS alone is not offered to
/// Linux, and the newest one that has a Linux file is).
fn assess_with(
  feed: &Feed,
  current: &str,
  channel: &str,
  now: u64,
  linux_only: bool,
) -> Result<Verdict, Error> {
  let running = Version::parse(current).map_err(Error::Invalid)?;
  if let Some(r) = feed
    .releases
    .iter()
    .filter(|r| super::auto::policy::visible(r, super::REHEARSAL))
    .filter(|r| !linux_only || lists_linux_appimage(r))
    .find(|r| hears(channel, &r.channel) && r.version() > running)
  {
    return Ok(Verdict::Available {
      release: Box::new(r.clone()),
      download_page: feed.download_page().to_string(),
      sequence: feed.sequence,
    });
  }
  if feed.published_unix().saturating_add(STALE_AFTER_SECS) < now {
    return Err(Error::Stale(feed.published.clone()));
  }
  Ok(Verdict::Current {
    version: running.as_str().to_string(),
    sequence: feed.sequence,
  })
}

/// One check: `fetched` is the pair just downloaded, `held` the list on disk.
pub fn decide(
  held: Option<&Held>,
  fetched: (&[u8], &[u8]),
  trust: &Trust,
  current: &str,
  channel: &str,
  now: u64,
) -> Outcome {
  let new = match Held::verify(fetched.0, fetched.1, trust) {
    Ok(h) => h,
    Err(e) => {
      return Outcome {
        verdict: Err(e),
        keep: None,
      }
    }
  };
  match held {
    Some(h) if new.feed.sequence < h.feed.sequence => Outcome {
      verdict: Err(Error::RolledBack(h.feed.sequence, new.feed.sequence)),
      keep: None,
    },
    Some(h) if new.feed.sequence == h.feed.sequence => Outcome {
      verdict: assess(&h.feed, current, channel, now),
      keep: None,
    },
    _ => Outcome {
      verdict: assess(&new.feed, current, channel, now),
      keep: Some(new),
    },
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::updates::feed::ReleaseFile;

  const LIST: &[u8] = include_bytes!("testdata/desktop-releases.json");
  /// The list's own `published` time: fresh.
  const NOW: u64 = 1_794_657_600;

  fn with_linux(feed: &mut Feed, version: &str) {
    let r = feed
      .releases
      .iter_mut()
      .find(|r| r.version == version)
      .unwrap();
    r.files.push(ReleaseFile {
      name: format!("6529-Desktop_{version}_linux-x86_64.AppImage"),
      size: 1,
      sha256: "0".repeat(64),
    });
  }

  fn offered(feed: &Feed, current: &str, channel: &str) -> Option<String> {
    match assess_with(feed, current, channel, NOW, true).unwrap() {
      Verdict::Available { release, .. } => Some(release.version.clone()),
      Verdict::Current { .. } => None,
    }
  }

  #[test]
  fn linux_hears_only_of_releases_with_its_appimage() {
    // 0.3.0-rc.1 (test), 0.2.0 and 0.1.0 (stable): Windows and macOS files only.
    let mut feed = Feed::parse(LIST).unwrap();
    assert!(!feed.releases.iter().any(lists_linux_appimage));
    let (first, stable, test) = if crate::updates::REHEARSAL {
      for r in &mut feed.releases {
        r.version = format!("{}-rehearsal.1", r.version.split('-').next().unwrap());
      }
      (
        "0.1.0-rehearsal.1",
        "0.2.0-rehearsal.1",
        "0.3.0-rehearsal.1",
      )
    } else {
      ("0.1.0", "0.2.0", "0.3.0-rc.1")
    };
    // The other platforms hear of 0.2.0; Linux hears of nothing.
    match assess_with(&feed, "0.1.0", "stable", NOW, false).unwrap() {
      Verdict::Available { release, .. } => assert_eq!(release.version, stable),
      other => panic!("{other:?}"),
    }
    assert_eq!(offered(&feed, "0.1.0", "stable"), None);
    // 0.1.0 has a Linux file, 0.2.0 does not: a Linux 0.0.9 hears of 0.1.0.
    with_linux(&mut feed, first);
    assert_eq!(offered(&feed, "0.0.9", "stable"), Some(first.into()));
    assert_eq!(offered(&feed, "0.1.0", "stable"), None);
    // With 0.2.0's AppImage listed, Linux hears of 0.2.0.
    with_linux(&mut feed, stable);
    assert_eq!(offered(&feed, "0.1.0", "stable"), Some(stable.into()));
    // A test build: 0.3.0-rc.1 only once it lists the AppImage.
    assert_eq!(offered(&feed, "0.2.0", "test"), None);
    with_linux(&mut feed, test);
    assert_eq!(offered(&feed, "0.2.0", "test"), Some(test.into()));
  }

  #[test]
  fn the_linux_name_is_exact() {
    let mut feed = Feed::parse(LIST).unwrap();
    let r = feed
      .releases
      .iter_mut()
      .find(|r| r.version == "0.2.0")
      .unwrap();
    for name in [
      "6529-Desktop_0.2.0_linux-x86_64.AppImage.sha256",
      "6529-Desktop-Dev_0.2.0_linux-x86_64.AppImage",
      "6529-Desktop_0.2.1_linux-x86_64.AppImage",
      "6529-Desktop_0.2.0_linux-aarch64.AppImage",
    ] {
      r.files.push(ReleaseFile {
        name: name.into(),
        size: 1,
        sha256: "0".repeat(64),
      });
    }
    assert!(!lists_linux_appimage(r));
  }
}
