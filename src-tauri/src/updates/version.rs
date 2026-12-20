// OWNER: signing
//
// Release numbers and their order, as the validator orders them
// (`crates/releases/src/version.rs`): `MAJOR.MINOR.PATCH`, optionally `-`
// and a pre-release, Semantic Versioning 2.0.0's order:
// 0.1.0-rc.4 < 0.1.0-rc.10 < 0.1.0 < 0.1.1-rc.1 < 0.1.1. No build metadata.

use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
  Number(u64),
  Text(String),
}

impl Ord for Part {
  fn cmp(&self, other: &Self) -> Ordering {
    match (self, other) {
      (Part::Number(a), Part::Number(b)) => a.cmp(b),
      (Part::Number(_), Part::Text(_)) => Ordering::Less,
      (Part::Text(_), Part::Number(_)) => Ordering::Greater,
      (Part::Text(a), Part::Text(b)) => a.cmp(b),
    }
  }
}

impl PartialOrd for Part {
  fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
    Some(self.cmp(other))
  }
}

/// A release number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
  major: u64,
  minor: u64,
  patch: u64,
  pre: Vec<Part>,
  text: String,
}

/// A decimal number without leading zeros.
fn number(s: &str) -> Option<u64> {
  if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
    return None;
  }
  s.parse().ok()
}

impl Version {
  /// Parses `0.1.0` or `0.1.0-rc.5`.
  pub fn parse(s: &str) -> Result<Self, String> {
    let bad = |why: &str| format!("version {s:?}: {why}");
    if s.len() > 64 {
      return Err(bad("longer than 64 characters"));
    }
    if s.contains('+') {
      return Err(bad("build metadata (+...) is not used"));
    }
    let (core, pre) = match s.split_once('-') {
      Some((c, p)) => (c, Some(p)),
      None => (s, None),
    };
    let nums: Vec<&str> = core.split('.').collect();
    if nums.len() != 3 {
      return Err(bad("MAJOR.MINOR.PATCH"));
    }
    let mut n = [0u64; 3];
    for (i, part) in nums.iter().enumerate() {
      n[i] = number(part)
        .ok_or_else(|| bad("each of MAJOR, MINOR, PATCH is a number without leading zeros"))?;
    }
    let mut parts = Vec::new();
    if let Some(p) = pre {
      for id in p.split('.') {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
          return Err(bad(
            "a pre-release is dot-separated parts of letters, digits and hyphens",
          ));
        }
        if id.bytes().all(|b| b.is_ascii_digit()) {
          parts.push(Part::Number(
            number(id).ok_or_else(|| bad("a numeric part has no leading zeros"))?,
          ));
        } else {
          parts.push(Part::Text(id.to_string()));
        }
      }
    }
    Ok(Version {
      major: n[0],
      minor: n[1],
      patch: n[2],
      pre: parts,
      text: s.to_string(),
    })
  }

  /// A release candidate or other pre-release (`0.1.0-rc.5`).
  pub fn is_pre_release(&self) -> bool {
    !self.pre.is_empty()
  }

  /// The text it was parsed from.
  pub fn as_str(&self) -> &str {
    &self.text
  }
}

impl Ord for Version {
  fn cmp(&self, other: &Self) -> Ordering {
    (self.major, self.minor, self.patch)
      .cmp(&(other.major, other.minor, other.patch))
      .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
        (true, true) => Ordering::Equal,
        // A pre-release is below its release.
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => self.pre.cmp(&other.pre),
      })
  }
}

impl PartialOrd for Version {
  fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
    Some(self.cmp(other))
  }
}
