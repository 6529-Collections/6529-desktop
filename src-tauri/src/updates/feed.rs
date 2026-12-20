// OWNER: signing
//
// `releases.json`: the validator's format 1 (`docs/releases-feed.md`,
// section 2) and its rules (`crates/releases/src/feed.rs`, `Feed::check`).
// Fields this reader does not use are ignored (the validator's
// `checkpoints` and `beacon_checkpoint` among them), so the validator's
// producer tools write Desktop's list unchanged. The bytes are never
// re-encoded: the signature covers the bytes received.

use super::time;
use super::version::Version;
use super::{Error, FEED_FORMAT, MAX_FEED_BYTES};
use serde::Deserialize;

pub const MAX_RELEASES: usize = 256;
/// How far the sequence may run ahead of `published` (seconds).
pub const SEQUENCE_SLACK: u64 = 24 * 60 * 60;
pub const MAX_FILES: usize = 64;
pub const MAX_NOTES: usize = 1000;
pub const MAX_REASON: usize = 300;

/// The test channel: release candidates for testers.
pub const TEST: &str = "test";
/// The stable channel.
pub const STABLE: &str = "stable";
/// The quiet notice.
pub const NORMAL: &str = "normal";

/// The whole list (the fields Desktop reads).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Feed {
  pub format: u32,
  /// Grows with every list 6529 signs; the app never takes a lower one than
  /// it holds.
  pub sequence: u64,
  /// When the list was signed, `YYYY-MM-DDTHH:MM:SSZ`.
  pub published: String,
  #[serde(default)]
  pub download_page: Option<String>,
  #[serde(default)]
  pub min_supported: Option<String>,
  #[serde(default)]
  pub deadline: Option<String>,
  #[serde(default)]
  pub deadline_reason: Option<String>,
  #[serde(default)]
  pub unsafe_versions: Vec<UnsafeVersion>,
  /// Newest first.
  pub releases: Vec<Release>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Release {
  pub version: String,
  pub channel: String,
  #[serde(default)]
  pub severity: Option<String>,
  #[serde(default)]
  pub reason: Option<String>,
  pub date: String,
  pub commit: String,
  /// keccak-256 of the release folder's `release.json`, as the validator's
  /// tools write it.
  pub software_id: String,
  pub notes: String,
  #[serde(default)]
  pub notes_url: Option<String>,
  pub files: Vec<ReleaseFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ReleaseFile {
  pub name: String,
  pub size: u64,
  pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UnsafeVersion {
  pub version: String,
  pub reason: String,
}

impl Release {
  /// The parsed version (checked by [`Feed::parse`]).
  pub fn version(&self) -> Version {
    Version::parse(&self.version)
      .unwrap_or_else(|_| Version::parse("0.0.0").expect("a valid version"))
  }

  /// Urgent: `urgent`, or a severity this build does not know.
  pub fn is_urgent(&self) -> bool {
    self.severity.as_deref().is_some_and(|s| s != NORMAL)
  }
}

fn is_hex(s: &str, len: usize) -> bool {
  s.len() == len
    && s
      .bytes()
      .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// No control characters but line breaks (`multiline`), at most `max` characters.
fn plain(s: &str, max: usize, multiline: bool) -> bool {
  s.chars().count() <= max
    && s
      .chars()
      .all(|c| !c.is_control() || (multiline && c == '\n'))
}

pub fn https(s: &str) -> bool {
  s.len() <= 512
    && s
      .strip_prefix("https://")
      .is_some_and(|r| !r.is_empty() && !r.starts_with('/'))
    && plain(s, 512, false)
    && !s.contains(char::is_whitespace)
}

fn lowercase_word(s: &str) -> bool {
  !s.is_empty() && s.len() <= 16 && s.bytes().all(|b| b.is_ascii_lowercase())
}

impl Feed {
  /// Parses `releases.json` and checks every rule. Call it only on bytes
  /// whose signature verified ([`super::sig::verify`] does).
  pub fn parse(json: &[u8]) -> Result<Self, Error> {
    if json.len() > MAX_FEED_BYTES {
      return Err(Error::TooLarge("releases.json"));
    }
    let head: serde_json::Value =
      serde_json::from_slice(json).map_err(|e| Error::Malformed(e.to_string()))?;
    match head.get("format").and_then(serde_json::Value::as_u64) {
      Some(f) if f == u64::from(FEED_FORMAT) => {}
      Some(f) => return Err(Error::Format(u32::try_from(f).unwrap_or(u32::MAX))),
      None => return Err(Error::Malformed("no format".into())),
    }
    let feed: Feed = serde_json::from_value(head).map_err(|e| Error::Malformed(e.to_string()))?;
    feed.check()?;
    Ok(feed)
  }

  /// The validator's rules (`docs/releases-feed.md`, section 2.1).
  pub fn check(&self) -> Result<(), Error> {
    let bad = |m: String| Err(Error::Invalid(m));
    if self.sequence == 0 {
      return bad("sequence starts at 1".into());
    }
    if time::parse_utc(&self.published).is_none() {
      return bad(format!(
        "published {:?} is not YYYY-MM-DDTHH:MM:SSZ",
        self.published
      ));
    }
    // The sequence is the signing time in Unix seconds (or one more than
    // the list before): never more than a day after `published`. Clock-free,
    // so one signed list with a huge sequence can't freeze every client's
    // floor (the three products' shared rule, 2026-11-17).
    if self.sequence > self.published_unix().saturating_add(SEQUENCE_SLACK) {
      return bad(format!(
        "sequence {} is more than a day after published {}",
        self.sequence, self.published
      ));
    }
    if self.download_page.as_deref().is_some_and(|p| !https(p)) {
      return bad("download_page is not an https:// address".into());
    }
    if let Some(m) = &self.min_supported {
      Version::parse(m).map_err(|e| Error::Invalid(format!("min_supported: {e}")))?;
    }
    match (&self.deadline, &self.min_supported) {
      (Some(d), Some(_)) if time::parse_utc(d).is_some() => {}
      (Some(d), Some(_)) => return bad(format!("deadline {d:?} is not YYYY-MM-DDTHH:MM:SSZ")),
      (Some(_), None) => return bad("a deadline needs min_supported".into()),
      (None, _) => {}
    }
    if self
      .deadline_reason
      .as_deref()
      .is_some_and(|r| !plain(r, MAX_REASON, false))
    {
      return bad("deadline_reason: one line of at most 300 characters".into());
    }
    if self.releases.len() > MAX_RELEASES {
      return bad(format!("more than {MAX_RELEASES} releases"));
    }
    let mut seen: Vec<Version> = Vec::new();
    let mut ids: Vec<&str> = Vec::new();
    for r in &self.releases {
      let what = |m: &str| Error::Invalid(format!("release {:?}: {m}", r.version));
      let v = Version::parse(&r.version).map_err(Error::Invalid)?;
      if seen.contains(&v) {
        return Err(what("listed twice"));
      }
      if seen.last().is_some_and(|prev| *prev < v) {
        return Err(what("releases are listed newest first"));
      }
      seen.push(v);
      if !lowercase_word(&r.channel) {
        return Err(what("channel is a short lowercase word (test, stable)"));
      }
      if r.severity.as_deref().is_some_and(|s| !lowercase_word(s)) {
        return Err(what("severity is a short lowercase word (normal, urgent)"));
      }
      if r
        .reason
        .as_deref()
        .is_some_and(|s| !plain(s, MAX_REASON, false))
      {
        return Err(what("reason: one line of at most 300 characters"));
      }
      if time::parse_date(&r.date).is_none() {
        return Err(what("date is YYYY-MM-DD"));
      }
      if !is_hex(&r.commit, 40) {
        return Err(what("commit is 40 lowercase hex digits"));
      }
      if !r
        .software_id
        .strip_prefix("0x")
        .is_some_and(|h| is_hex(h, 64))
      {
        return Err(what("software_id is 0x and 64 lowercase hex digits"));
      }
      if ids.contains(&r.software_id.as_str()) {
        return Err(what("its software_id is another release's"));
      }
      ids.push(&r.software_id);
      if r.notes.trim().is_empty() || !plain(&r.notes, MAX_NOTES, true) {
        return Err(what("notes: plain text, at most 1,000 characters"));
      }
      if r.notes_url.as_deref().is_some_and(|u| !https(u)) {
        return Err(what("notes_url is not an https:// address"));
      }
      if r.files.is_empty() || r.files.len() > MAX_FILES {
        return Err(what("1 to 64 files"));
      }
      let mut names: Vec<&str> = Vec::new();
      for f in &r.files {
        let ok_name = !f.name.is_empty()
          && f.name.len() <= 128
          && !f.name.starts_with('.')
          && f
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b));
        if !ok_name {
          return Err(what(&format!("file name {:?}", f.name)));
        }
        if names.contains(&f.name.as_str()) {
          return Err(what(&format!("{} is listed twice", f.name)));
        }
        names.push(&f.name);
        // A listed file has bytes: the download, its progress (percent of
        // the listed size) and the checks all rely on it.
        if f.size == 0 {
          return Err(what(&format!("{}: size is 0", f.name)));
        }
        if !is_hex(&f.sha256, 64) {
          return Err(what(&format!(
            "{}: sha256 is 64 lowercase hex digits",
            f.name
          )));
        }
      }
    }
    for u in &self.unsafe_versions {
      Version::parse(&u.version).map_err(|e| Error::Invalid(format!("unsafe_versions: {e}")))?;
      if u.reason.trim().is_empty() || !plain(&u.reason, MAX_REASON, false) {
        return bad(format!(
          "unsafe_versions {}: a reason of one line, at most 300 characters",
          u.version
        ));
      }
    }
    Ok(())
  }

  /// Unix seconds of `published` (checked by [`Feed::parse`]).
  pub fn published_unix(&self) -> u64 {
    time::parse_utc(&self.published).unwrap_or(0)
  }

  pub fn download_page(&self) -> &str {
    self
      .download_page
      .as_deref()
      .unwrap_or(super::DOWNLOAD_PAGE)
  }
}
