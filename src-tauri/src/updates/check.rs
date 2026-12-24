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
// - Notices use the same policy as installation, even on manual downloads.

use super::auto::policy::{candidate, check_publication_time, Nothing, Platform};
use super::feed::{Feed, Release};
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

fn lists_linux_appimage(release: &Release) -> bool {
  Platform::LinuxX64.pick(release).is_some()
}

pub fn assess(feed: &Feed, current: &str, channel: &str, now: u64) -> Result<Verdict, Error> {
  // The cross-platform feed fixtures contain Windows installers.
  let platform = if cfg!(test) {
    Some(Platform::WindowsX64)
  } else {
    Platform::current()
  };
  assess_with(feed, current, channel, now, platform)
}

pub(super) fn assess_with(
  feed: &Feed,
  current: &str,
  channel: &str,
  now: u64,
  platform: Option<Platform>,
) -> Result<Verdict, Error> {
  let running = Version::parse(current).map_err(Error::Invalid)?;
  check_publication_time(feed, now).map_err(Error::Invalid)?;
  if feed.published_unix().saturating_add(STALE_AFTER_SECS) < now {
    return Err(Error::Stale(feed.published.clone()));
  }
  match candidate(feed, current, channel, now) {
    Ok((_, r)) => {
      if let Some(platform) = platform {
        // A release can omit Linux. A duplicate AppImage remains an error.
        if platform == Platform::LinuxX64
          && !r.files.iter().any(|f| f.name.ends_with(platform.suffix()))
        {
          return Ok(Verdict::Current {
            version: running.as_str().to_string(),
            sequence: feed.sequence,
          });
        }
        if platform.pick(r).is_none() {
          return Err(Error::Invalid(format!(
            "the list names no installer of {} for this computer",
            r.version
          )));
        }
      }
      if platform.is_some()
        || (cfg!(any(test, all(target_os = "linux", target_arch = "x86_64")))
          && lists_linux_appimage(r))
      {
        return Ok(Verdict::Available {
          release: Box::new(r.clone()),
          download_page: feed.download_page().to_string(),
          sequence: feed.sequence,
        });
      }
    }
    Err(Nothing::NotNewer) => {}
    Err(Nothing::Unlisted) => {
      return Err(Error::Invalid("The list omits this Desktop version".into()))
    }
    Err(Nothing::StaleList) => return Err(Error::Stale(feed.published.clone())),
    Err(Nothing::NotAllowed(why)) => return Err(Error::Invalid(why)),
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
  // Reject a future publication before it can raise the saved sequence floor.
  // A stale list still raises that floor.
  let incoming = Held::verify(fetched.0, fetched.1, trust).and_then(|h| {
    check_publication_time(&h.feed, now).map_err(Error::Invalid)?;
    Ok(h)
  });
  let new = match incoming {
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

  #[cfg(not(feature = "rehearsal"))]
  #[test]
  fn publication_time_limits_the_saved_floor_and_current_verdict() {
    let (trust, json, sig) = crate::updates::tests::installer_fixture(LIST, true);
    let check = |at| decide(None, (&json, &sig), &trust, "0.2.0", "stable", at);
    let boundary = NOW - 86_400;
    let accepted = check(boundary);
    assert!(matches!(accepted.verdict, Ok(Verdict::Current { .. })));
    let held = accepted.keep.unwrap();
    let refused = check(boundary - 1);
    assert!(matches!(refused.verdict, Err(Error::Invalid(why)) if why.contains("ahead")));
    assert!(refused.keep.is_none());
    assert!(matches!(
      assess(&held.feed, "0.2.0", "stable", boundary - 1),
      Err(Error::Invalid(why)) if why.contains("ahead")
    ));
  }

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
    match assess_with(feed, current, channel, NOW, None).unwrap() {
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
        let version = format!("{}-rehearsal.1", r.version.split('-').next().unwrap());
        for file in &mut r.files {
          file.name = file.name.replace(&r.version, &version);
        }
        r.version = version;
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
    match assess_with(&feed, first, "stable", NOW, Some(Platform::WindowsX64)).unwrap() {
      Verdict::Available { release, .. } => assert_eq!(release.version, stable),
      other => panic!("{other:?}"),
    }
    let mut incomplete = feed.clone();
    incomplete
      .releases
      .iter_mut()
      .find(|r| r.version == stable)
      .unwrap()
      .files
      .clear();
    for platform in [Platform::WindowsX64, Platform::MacX64, Platform::MacArm64] {
      assert!(matches!(
        assess_with(&incomplete, first, "stable", NOW, Some(platform)),
        Err(Error::Invalid(_))
      ));
    }
    assert_eq!(offered(&feed, first, "stable"), None);
    // The current build must be listed. A missing file cannot select an older release.
    with_linux(&mut feed, first);
    let linux = Some(Platform::LinuxX64);
    assert!(matches!(
      assess_with(&feed, first, "stable", NOW, linux),
      Ok(Verdict::Current { .. })
    ));
    assert!(assess_with(&feed, "0.0.9", "stable", NOW, None).is_err());
    assert_eq!(offered(&feed, first, "stable"), None);
    // With 0.2.0's AppImage listed, Linux hears of 0.2.0.
    with_linux(&mut feed, stable);
    assert!(matches!(
      assess_with(&feed, first, "stable", NOW, linux),
      Ok(Verdict::Available { .. })
    ));
    assert_eq!(offered(&feed, first, "stable"), Some(stable.into()));
    // A test build: 0.3.0-rc.1 only once it lists the AppImage.
    assert_eq!(offered(&feed, stable, "test"), None);
    with_linux(&mut feed, test);
    assert_eq!(offered(&feed, stable, "test"), Some(test.into()));
    feed.min_supported = Some("1.0.0".into());
    assert!(assess_with(&feed, stable, "test", NOW, None).is_err());
    feed.min_supported = None;
    with_linux(&mut feed, test);
    assert!(matches!(
      assess_with(&feed, stable, "test", NOW, linux),
      Err(Error::Invalid(_))
    ));
    assert_eq!(offered(&feed, stable, "test"), None);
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
