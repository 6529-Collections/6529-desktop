// OWNER: signing
//
// One check at a time, and at most one fetch per `MIN_INTERVAL`.
//
// The page asks for a check whenever it mounts its update notice (on start,
// on a reload, from About), and more than one page part may ask at once.
// Without this gate each request would be a fetch: a reload loop or two
// components would hit 6529.io in a burst, and while no list is published
// every one of them would wait out its own 404 or deadline. With it:
//
// - checks run one after another (the gate is held during the check), so
//   simultaneous requests make one fetch and share its answer;
// - a failed check stands for the interval. A successful one still has to
//   match the list on disk and the current time when the page asks again.

use super::check::Verdict;
use super::Error;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Minimum time between the end of a check and the next fetch.
pub const MIN_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// The last answer and when the fetch finished.
#[derive(Debug, Default)]
pub struct Gate {
  last: Option<(Instant, Result<Verdict, Error>)>,
}

impl Gate {
  pub const fn new() -> Self {
    Gate { last: None }
  }
}

/// During the interval, pass the previous verdict to the caller for a local
/// check. Keep the original fetch time even when another copy of Desktop
/// has stored a newer list. Only a call with None may fetch.
pub fn checked(
  gate: &Mutex<Gate>,
  clock: impl Fn() -> Instant,
  check: impl FnOnce(Option<&Verdict>) -> Result<Verdict, Error>,
) -> Result<Verdict, Error> {
  let mut g = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
  if let Some((when, answer)) = &mut g.last {
    if clock().saturating_duration_since(*when) < MIN_INTERVAL {
      if let Ok(previous) = answer {
        *answer = check(Some(previous));
      }
      return answer.clone();
    }
  }
  let answer = check(None);
  g.last = Some((clock(), answer.clone()));
  answer
}
