// OWNER: signing
//
// Fetching the list over HTTPS and keeping the newest verified one on disk.
//
// - https only, no redirects, a 20 s deadline per request, at most
//   `MAX_FEED_BYTES` and `MAX_SIG_BYTES`: a larger answer is refused, not
//   truncated. A missing list (HTTP 404 until the first one is published)
//   is `Error::Unavailable`, like a network failure. No retry, except for a
//   mixed pair: the website names each answer's pair in
//   `X-Release-List-Pair`; when the list and the signature name different
//   pairs, both are fetched again past the caches (at most twice more), and
//   a pair still mixed is `Error::Unavailable`, never a refusal.
// - The site and its certificate are not trusted for what the list says:
//   only the signature is (check.rs).
// - The list held is `<app data>/update/releases.envelope`, the validator's
//   envelope (`"6529RLS1" || u32 BE length of releases.json ||
//   releases.json || releases.json.sig`), written to a temporary file and
//   renamed over the old one, so the floor is never lost half-written. It is
//   verified again whenever it is read (`read_held`, `load_held`), with both
//   signatures; one that does not verify holds nothing. From 0.1.0-rc.6
//   that includes a list kept by an earlier release without a post-quantum
//   co-signature. Its authenticated sequence remains a rollback floor,
//   but only a newer dual-signed list can supply release information.
// - A newer list kept is said once in the host log with the key that
//   verified its post-quantum co-signature (pq.rs).

use super::check::{assess, decide, Held, Verdict};
use super::{feed, pq, Error, Trust, MAX_FEED_BYTES, MAX_SIG_BYTES};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAGIC: &[u8; 8] = b"6529RLS1";
const TIMEOUT: Duration = Duration::from_secs(20);

/// An installer holds this lock from its last policy check through the
/// exchange. Fetching and checking a new list can proceed in parallel.
pub(crate) static INSTALL_POLICY: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Reads at most `max` bytes; more is an error, never a truncated list.
pub fn read_limited<R: Read>(reader: R, max: usize, what: &'static str) -> Result<Vec<u8>, Error> {
  let mut out = Vec::new();
  reader
    .take(max as u64 + 1)
    .read_to_end(&mut out)
    .map_err(|_| Error::Unavailable(format!("could not read {what}")))?;
  if out.len() > max {
    return Err(Error::TooLarge(what));
  }
  Ok(out)
}

/// The list's address must be `https://` and a host, with no query or
/// fragment (the signature is `<url>.sig`, and a fresh query is added on a
/// mixed pair).
pub fn url_ok(url: &str) -> bool {
  feed::https(url) && !url.contains('#') && !url.contains('?')
}

/// The website's header naming the pair an answer belongs to: the same value
/// on the list and the signature of one published bundle.
pub const PAIR_HEADER: &str = "x-release-list-pair";

/// Fetches of both parts after the first, when the two answers name
/// different pairs (a publish is spreading through the site's caches).
pub const MIXED_RETRIES: usize = 2;

/// One answer: its body and the pair it names, if any.
struct Part {
  body: Vec<u8>,
  pair: Option<String>,
}

fn get(
  agent: &ureq::Agent,
  url: &str,
  max: usize,
  what: &'static str,
  fresh: bool,
) -> Result<Part, Error> {
  let mut request = agent.get(url);
  if fresh {
    request = request.header("Cache-Control", "no-cache");
  }
  let mut response = request.call().map_err(|e| {
    Error::Unavailable(match e {
      ureq::Error::StatusCode(code) => format!("{what}: HTTP {code}"),
      ureq::Error::Timeout(_) => format!("{what}: timed out"),
      _ => format!("{what}: network error"),
    })
  })?;
  let pair = response
    .headers()
    .get(PAIR_HEADER)
    .and_then(|v| v.to_str().ok())
    .map(|v| v.trim().to_string());
  let body = read_limited(response.body_mut().as_reader(), max, what)?;
  Ok(Part { body, pair })
}

/// A query string no cache has seen: the CDN keys on it (it ignores a
/// request's `no-cache`), the site ignores it.
fn fresh_query(attempt: usize) -> String {
  use sha2::Digest;
  use std::sync::atomic::{AtomicU64, Ordering};
  static COUNTER: AtomicU64 = AtomicU64::new(0);
  let nanos = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_nanos())
    .unwrap_or(0);
  let mut h = sha2::Sha256::new();
  h.update(nanos.to_be_bytes());
  h.update((attempt as u64).to_be_bytes());
  h.update(COUNTER.fetch_add(1, Ordering::Relaxed).to_be_bytes());
  h.update(std::process::id().to_be_bytes());
  format!("pair={}", super::hex(&h.finalize()[..8]))
}

/// How the list is fetched. [`Fetcher::RELEASE`] is the only one the app
/// uses; tests point a plain-HTTP one with a short deadline at a local
/// server.
#[derive(Clone, Copy, Debug)]
pub struct Fetcher {
  pub https_only: bool,
  /// For each request. A check makes at most `2 * (1 + MIXED_RETRIES)`
  /// requests, so it ends within six times this.
  pub timeout: Duration,
}

impl Fetcher {
  /// https only; a rehearsal build also reads `http://127.0.0.1:<port>/`
  /// (auto::hooks::LOOPBACK_HTTP).
  pub const RELEASE: Fetcher = Fetcher {
    https_only: !super::auto::hooks::LOOPBACK_HTTP,
    timeout: TIMEOUT,
  };

  /// Downloads `releases.json` and then `releases.json.sig`.
  ///
  /// - A list that is missing (404), refused or silent past the deadline is
  ///   `Error::Unavailable`, and the signature is then not asked for.
  /// - A part over its limit (56 KiB, 1 KiB) is `Error::TooLarge`.
  /// - When the two answers name different pairs (`X-Release-List-Pair`
  ///   differs, or only one answer has it), the pair is mixed: nothing is
  ///   verified or reported as refused. Both are fetched again with
  ///   `Cache-Control: no-cache` and one fresh query string on both
  ///   requests, at most [`MIXED_RETRIES`] times, then the check gives up as
  ///   `Error::Unavailable` until the next one.
  /// - Matching values, or none on either answer: the pair is returned, and
  ///   the caller verifies it as always.
  pub fn fetch(&self, url: &str) -> Result<(Vec<u8>, Vec<u8>), Error> {
    let address_ok = if self.https_only {
      url_ok(url)
    } else {
      (url_ok(url) || url.starts_with("http://127.0.0.1:"))
        && !url.contains('?')
        && !url.contains('#')
    };
    if !address_ok {
      return Err(Error::Unavailable(
        "the release list's address is not https".into(),
      ));
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
      .https_only(self.https_only)
      .max_redirects(0)
      .timeout_global(Some(self.timeout))
      .user_agent(concat!("6529-desktop/", env!("CARGO_PKG_VERSION")))
      .build()
      .into();
    for attempt in 0..=MIXED_RETRIES {
      let fresh = attempt > 0;
      let query = if fresh {
        format!("?{}", fresh_query(attempt))
      } else {
        String::new()
      };
      let list = get(
        &agent,
        &format!("{url}{query}"),
        MAX_FEED_BYTES,
        "releases.json",
        fresh,
      )?;
      let sig = get(
        &agent,
        &format!("{url}.sig{query}"),
        MAX_SIG_BYTES,
        "releases.json.sig",
        fresh,
      )?;
      if list.pair == sig.pair {
        return Ok((list.body, sig.body));
      }
    }
    Err(Error::Unavailable(
      "the release list is being updated (its parts do not match yet)".into(),
    ))
  }
}

/// Downloads `releases.json` and `releases.json.sig` (https, 20 s per request).
pub fn fetch(url: &str) -> Result<(Vec<u8>, Vec<u8>), Error> {
  Fetcher::RELEASE.fetch(url)
}

pub fn envelope(json: &[u8], sig: &[u8]) -> Vec<u8> {
  let mut out = Vec::with_capacity(12 + json.len() + sig.len());
  out.extend_from_slice(MAGIC);
  out.extend_from_slice(&(json.len() as u32).to_be_bytes());
  out.extend_from_slice(json);
  out.extend_from_slice(sig);
  out
}

pub fn open_envelope(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
  let rest = bytes.strip_prefix(MAGIC.as_slice())?;
  let len = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
  let json = rest.get(4..4 + len)?;
  let sig = rest.get(4 + len..)?;
  (len <= MAX_FEED_BYTES && sig.len() <= MAX_SIG_BYTES).then_some((json, sig))
}

pub fn held_path(data_dir: &Path) -> PathBuf {
  data_dir.join("update").join("releases.envelope")
}

/// The list held, verified again; none when there is none or it fails.
pub fn load_held(data_dir: &Path, trust: &Trust) -> Option<Held> {
  read_held(data_dir, trust).ok().flatten()
}

/// The list held, verified again ([`Held::verify`]): `Ok(None)` when no
/// list is held, the reason when the file is there but is not taken
/// (damaged, or it doesn't verify: from 0.1.0-rc.6, a list kept by an
/// earlier release without a post-quantum co-signature).
pub fn read_held(data_dir: &Path, trust: &Trust) -> Result<Option<Held>, Error> {
  match read_saved(data_dir, trust)? {
    Some(Saved::Verified(held)) => Ok(Some(*held)),
    Some(Saved::Legacy(_)) => Err(Error::PqAbsent),
    None => Ok(None),
  }
}

enum Saved {
  Verified(Box<Held>),
  Legacy(u64),
}

fn read_saved(data_dir: &Path, trust: &Trust) -> Result<Option<Saved>, Error> {
  let file = match std::fs::File::open(held_path(data_dir)) {
    Ok(file) => file,
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
    Err(_) => return Err(Error::Storage("could not open the saved release list")),
  };
  let bytes = read_limited(
    file,
    12 + MAX_FEED_BYTES + MAX_SIG_BYTES,
    "saved release list",
  )
  .map_err(|e| match e {
    Error::Unavailable(_) => Error::Storage("could not read the saved release list"),
    other => other,
  })?;
  let (json, sig) = open_envelope(&bytes)
    .ok_or_else(|| Error::Malformed("its copy on this computer is damaged".into()))?;
  match Held::verify(json, sig, trust) {
    Ok(held) => Ok(Some(Saved::Verified(Box::new(held)))),
    // sig::verify checks ECDSA first. Validate the legacy list's rules
    // (including the sequence bound), then discard everything but the floor.
    Err(Error::PqAbsent) => Ok(Some(Saved::Legacy(feed::Feed::parse(json)?.sequence))),
    Err(e) => Err(e),
  }
}

/// Host log only. A disk error blocks even a valid replacement until the
/// saved floor can be read. A rejected file can be replaced immediately.
pub fn held_error_line(e: &Error) -> String {
  match e {
    Error::Storage(why) => {
      format!("{why}. No new release list can be saved until the saved list can be read")
    }
    Error::PqMalformed(why) => format!("saved release list refused: {e} ({why})"),
    _ => format!("saved release list refused: {e}. Waiting for a newer verified list"),
  }
}

/// Keeps `held` as the floor: a temporary file, flushed, renamed over.
pub fn store(data_dir: &Path, held: &Held) -> Result<(), Error> {
  let path = held_path(data_dir);
  let dir = path.parent().unwrap_or(data_dir);
  let fail = |_| Error::Storage("could not save the release list");
  std::fs::create_dir_all(dir).map_err(fail)?;
  let tmp = dir.join("releases.envelope.tmp");
  {
    let mut f = std::fs::File::create(&tmp).map_err(fail)?;
    f.write_all(&envelope(&held.json, &held.sig))
      .map_err(fail)?;
    f.sync_all().map_err(fail)?;
  }
  let _guard = INSTALL_POLICY.lock().unwrap_or_else(|p| p.into_inner());
  std::fs::rename(&tmp, &path).map_err(fail)
}

/// Another copy of Desktop can replace the saved list before the next
/// scheduled fetch. Verify it and apply the release rules at the time of use.
pub fn check_saved(
  data_dir: &Path,
  trust: &Trust,
  current: &str,
  channel: &str,
  now: u64,
  previous: &Verdict,
) -> Result<Verdict, Error> {
  let held = read_held(data_dir, trust)?.ok_or(Error::Storage("no saved release list"))?;
  let floor = match previous {
    Verdict::Current { sequence, .. } | Verdict::Available { sequence, .. } => *sequence,
  };
  if held.feed.sequence < floor {
    // RolledBack permits a download using the local copy. Here it is the
    // local copy itself that went backwards.
    return Err(Error::Storage(
      "the saved release list is older than the last check",
    ));
  }
  let answer = assess(&held.feed, current, channel, now)?;
  if held.feed.sequence == floor && &answer != previous {
    return Err(Error::SameSequence);
  }
  Ok(answer)
}

/// One check, start to end: fetch, decide against the list held, keep a
/// newer list. A fetch that fails answers from nothing: the app says it
/// could not check, never "up to date". `log` gets one line for a newer
/// list ([`check_fetched_with_log`]).
pub fn check_now(
  data_dir: &Path,
  url: &str,
  trust: &Trust,
  current: &str,
  channel: &str,
  now: impl FnOnce() -> u64,
  log: &dyn Fn(&str),
) -> Result<Verdict, Error> {
  let pair = fetch(url);
  check_fetched_with_log(data_dir, pair, trust, current, channel, now(), log)
}

/// [`check_now`] after the fetch: `fetched` is its result. A failed fetch
/// leaves the list held on disk as it was.
pub fn check_fetched(
  data_dir: &Path,
  fetched: Result<(Vec<u8>, Vec<u8>), Error>,
  trust: &Trust,
  current: &str,
  channel: &str,
  now: u64,
) -> Result<Verdict, Error> {
  check_fetched_with_log(data_dir, fetched, trust, current, channel, now, &|_| {})
}

/// [`check_fetched`], and one line in `log` when it keeps a newer list: the
/// key that verified its post-quantum co-signature (pq.rs; a list is kept
/// only with one). Once a list: the same list again keeps nothing. A
/// malformed co-signature's technical detail goes only to the host log.
pub fn check_fetched_with_log(
  data_dir: &Path,
  fetched: Result<(Vec<u8>, Vec<u8>), Error>,
  trust: &Trust,
  current: &str,
  channel: &str,
  now: u64,
  log: &dyn Fn(&str),
) -> Result<Verdict, Error> {
  let (json, sig) = fetched?;
  let (held, legacy) = match read_saved(data_dir, trust) {
    Ok(Some(Saved::Verified(h))) => (Some(h), None),
    Ok(Some(Saved::Legacy(sequence))) => (None, Some(sequence)),
    // An unreadable file may still contain a valid floor.
    Err(e @ Error::Storage(_)) => return Err(e),
    Ok(None) | Err(_) => (None, None),
  };
  let outcome = decide(held.as_deref(), (&json, &sig), trust, current, channel, now);
  if let Err(Error::PqMalformed(why)) = &outcome.verdict {
    log(&format!("release list co-signature can't be read ({why})"));
  }
  if let Some(newer) = &outcome.keep {
    if let Some(floor) = legacy {
      if newer.feed.sequence < floor {
        return Err(Error::RolledBack(floor, newer.feed.sequence));
      }
      if newer.feed.sequence == floor {
        return Err(Error::SameSequence);
      }
    }
    // The installer reads this file again. Do not report success while it
    // would still see the previous (possibly superseded) release policy.
    store(data_dir, newer)?;
    log(&pq::check(&newer.json, trust.pq_keys).line(newer.feed.sequence));
  }
  outcome.verdict
}
