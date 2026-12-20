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
// - an answer, good or bad, is reused for `MIN_INTERVAL`, so a missing or
//   unreachable list is asked for at most once per interval per app run;
// - nothing retries on its own: a check only happens when the page asks.

use super::check::Verdict;
use super::Error;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long one answer stands before a request fetches again.
pub const MIN_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// The last answer and when it was made.
#[derive(Debug, Default)]
pub struct Gate {
  last: Option<(Instant, Result<Verdict, Error>)>,
}

impl Gate {
  pub const fn new() -> Self {
    Gate { last: None }
  }

  /// The last answer, if it was made less than [`MIN_INTERVAL`] before `at`.
  pub fn recent(&self, at: Instant) -> Option<Result<Verdict, Error>> {
    let (when, answer) = self.last.as_ref()?;
    (at.saturating_duration_since(*when) < MIN_INTERVAL).then(|| answer.clone())
  }

  pub fn record(&mut self, at: Instant, answer: Result<Verdict, Error>) {
    self.last = Some((at, answer));
  }
}

/// Answers from `gate` when a recent answer stands, otherwise runs `check`
/// (holding the gate, so a concurrent request waits and then reuses it).
pub fn checked(
  gate: &Mutex<Gate>,
  clock: impl Fn() -> Instant,
  check: impl FnOnce() -> Result<Verdict, Error>,
) -> Result<Verdict, Error> {
  let mut g = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
  if let Some(answer) = g.recent(clock()) {
    return answer;
  }
  let answer = check();
  g.record(clock(), answer.clone());
  answer
}
