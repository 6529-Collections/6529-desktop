// OWNER: auto-update
//
// The automatic update's state and its decisions, pure: the caller gives
// it the plan of a verified list (policy.rs), the time and a random
// source, does what the answer says (download, install, go back) and
// saves the state (store.rs) before acting on it.
//
// The validator's model (release/0.1.0-rc.21: `validator::autodl`,
// `service_sm::auto`), with Desktop's differences named:
//
// - Spread: a normal release is downloaded at a uniform random time
//   `NORMAL_DELAY` after this computer first held a list offering it; an
//   urgent one within `URGENT_DELAY`. (The validator also holds downloads
//   back around its daily vote; Desktop has no vote.)
// - A download that fails is tried again `RETRY` later.
// - "Update now" (`downloadUpdate`) downloads at once, even with automatic
//   updates off, as the validator's Update now does.
// - Install: before an installer runs, the state says `Installing` (saved
//   first). The next start of the app reads it: the new release running
//   begins its probation (`Watching`); the old one still running means the
//   install did not take, which counts one of `MAX_TRIES`.
// - Probation: the new release must reach a healthy run (its main page
//   ready, then `HEALTHY_SECS` up, or a clean quit after ready) before
//   `MAX_LAUNCHES` starts. More starts without one: it goes back, if the
//   list allows (policy::Back::Yes) and the way back is at hand, and the
//   release is never offered again with the same file. (The validator's
//   longer probation judges its first vote; Desktop has no vote, so the
//   watch is the whole probation.)
// - A release that failed, went back or was refused is never retried while
//   the list offers the same file (version and SHA-256).

use super::policy::{Back, Plan};
use crate::updates::feed::ReleaseFile;
use serde::{Deserialize, Serialize};

/// A normal release downloads at a uniform random time this long after it
/// was first seen: 30 minutes to 12 hours (the validator's).
pub const NORMAL_DELAY: (u64, u64) = (30 * 60, 12 * 60 * 60);
/// An urgent release downloads within 30 minutes (the validator's).
pub const URGENT_DELAY: (u64, u64) = (0, 30 * 60);
/// A failed download is tried again 1 to 2 hours later (the validator's
/// `RETRY`).
pub const RETRY: (u64, u64) = (60 * 60, 2 * 60 * 60);
/// Installs of one release that did not take before it is refused (the
/// validator's `MAX_TRIES`).
pub const MAX_TRIES: u32 = 3;
/// Starts of a new release without a healthy run before it goes back (the
/// validator's `MAX_RESTARTS`).
pub const MAX_LAUNCHES: u32 = 3;
/// How long a new release must run after its main page is ready to be
/// healthy (the validator's `HEALTHY_SECS`).
pub const HEALTHY_SECS: u64 = 2 * 60;
/// "Update now" after a failed download waits this long.
pub const USER_RETRY: u64 = 10 * 60;
/// How long a result line stays on show (the validator's 3 days).
pub const RESULT_SECS: u64 = 3 * 24 * 60 * 60;
/// The validator's daily hold around its vote, in seconds of the UTC day:
/// from 23:15 until 02:00 no automatic download starts and nothing installs
/// by itself (`validator::autodl::HOLD`). Desktop cannot know whether a
/// validator runs on the same computer, so it keeps the fixed window
/// always. "Update now" and "Restart to update" still work in it.
pub const HOLD: (u64, u64) = (23 * 3600 + 15 * 60, 2 * 3600);
const DAY_SECS: u64 = 24 * 3600;

/// Within the daily hold (`HOLD`; a rehearsal build may move it,
/// hooks.rs).
pub fn in_hold(now: u64) -> bool {
  in_window(now, super::hooks::hold())
}

/// Within the window `(start, end)` of the UTC day; `start > end` wraps
/// past midnight.
pub fn in_window(now: u64, (start, end): (u64, u64)) -> bool {
  let t = now % DAY_SECS;
  if start <= end {
    t >= start && t < end
  } else {
    t >= start || t < end
  }
}

/// The end of the hold that `now` is in (or `now` when it is not).
pub fn hold_end(now: u64) -> u64 {
  window_end(now, super::hooks::hold())
}

/// The end of the window `w` that `now` is in (or `now` when it is not).
pub fn window_end(now: u64, w: (u64, u64)) -> u64 {
  if !in_window(now, w) {
    return now;
  }
  let t = now % DAY_SECS;
  let day = now - t;
  if t < w.1 {
    day + w.1
  } else {
    day + DAY_SECS + w.1
  }
}

/// The schedule's next sleep in seconds: `wait` (the next hourly check),
/// or less when a download is due sooner, one second after `due`. Without
/// it a download due in 10 minutes would wait for the next check, up to two
/// hours away, and "urgent: within 30 minutes" would not hold.
pub fn wake_for(wait: u64, due: u64, now: u64) -> u64 {
  if due >= now {
    wait.min(due - now + 1)
  } else {
    wait.min(1)
  }
}

/// A file the list names, as downloaded and checked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ready {
  pub version: String,
  pub name: String,
  pub size: u64,
  pub sha256: String,
}

impl Ready {
  pub fn artifact(&self) -> updater_6529::Artifact<'_> {
    updater_6529::Artifact {
      size: self.size,
      sha256: &self.sha256,
    }
  }

  pub fn of(version: &str, f: &ReleaseFile) -> Self {
    Ready {
      version: version.to_string(),
      name: f.name.clone(),
      size: f.size,
      sha256: f.sha256.clone(),
    }
  }

  pub fn is(&self, version: &str, f: &ReleaseFile) -> bool {
    self.version == version && self.name == f.name && self.size == f.size && self.sha256 == f.sha256
  }
}

/// A release and its file, by version and SHA-256.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
  pub version: String,
  pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tries {
  pub version: String,
  pub sha256: String,
  pub count: u32,
}

/// Only the restored Windows or macOS app can start this check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryWatch {
  launches: u32,
  ready_at: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum Phase {
  #[default]
  Idle,
  /// The installer of `to` was started over `from` at `at`.
  Installing {
    from: String,
    to: String,
    sha256: String,
    at: u64,
    back: Back,
  },
  /// `to` runs on probation since `at`.
  Watching {
    from: String,
    to: String,
    sha256: String,
    at: u64,
    back: Back,
    /// Starts of `to` so far.
    launches: u32,
    /// When its main page was ready in this run.
    ready_at: Option<u64>,
  },
  /// `to` failed its probation; the installer of `from` was asked to put
  /// it back at `at`.
  GoingBack {
    from: String,
    to: String,
    at: u64,
    /// Keep the original phase and fields so older releases can read the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    watch: Option<RecoveryWatch>,
  },
}

/// The last outcome, shown for `RESULT_SECS`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
  /// `UPDATED`, `FAILED` or `ROLLED_BACK` (the validator's words).
  pub word: String,
  pub version: String,
  pub at: u64,
  pub why: String,
}

fn yes() -> bool {
  true
}

/// A file exchange may outlive the process. Keep both identities until
/// the running copy passes its startup check and the saved file is gone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageUpdate {
  pub installation: String,
  pub candidate: Ready,
  pub previous: Ready,
  pub rollback_attempts: u32,
  pub restored: bool,
  pub retire: bool,
}

impl ImageUpdate {
  pub fn files(&self) -> (&Ready, &Ready) {
    if self.restored {
      (&self.previous, &self.candidate)
    } else {
      (&self.candidate, &self.previous)
    }
  }
}

/// Everything kept on disk (`<app data>/update/auto.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
  /// "Check for new releases" (on unless the user turned it off).
  #[serde(default = "yes")]
  pub check: bool,
  /// "Install updates automatically" (on unless turned off; needs `check`).
  #[serde(default = "yes")]
  pub auto: bool,
  /// The release offered and when it was first seen.
  #[serde(default)]
  pub seen: Option<(Mark, u64)>,
  /// When its download is due.
  #[serde(default)]
  pub due: Option<u64>,
  /// No download before this (after a failure).
  #[serde(default)]
  pub retry_at: Option<u64>,
  /// When the last download failed: "Update now" waits `USER_RETRY` after
  /// it (review note 12: the page can't force repeated downloads).
  #[serde(default)]
  pub failed_at: Option<u64>,
  #[serde(default)]
  pub tries: Vec<Tries>,
  /// Never again while the list offers the same file.
  #[serde(default)]
  pub refused: Vec<Mark>,
  /// The downloaded, checked installer.
  #[serde(default)]
  pub ready: Option<Ready>,
  /// The Windows installer or Linux AppImage kept for recovery.
  #[serde(default)]
  pub way_back: Option<Ready>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub image: Option<ImageUpdate>,
  #[serde(default)]
  pub phase: Phase,
  #[serde(default)]
  pub result: Option<Outcome>,
}

impl Default for State {
  fn default() -> Self {
    State {
      check: true,
      auto: true,
      seen: None,
      due: None,
      retry_at: None,
      failed_at: None,
      tries: Vec::new(),
      refused: Vec::new(),
      ready: None,
      way_back: None,
      image: None,
      phase: Phase::Idle,
      result: None,
    }
  }
}

/// What to do after a verified list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
  /// Nothing (with why, for the log).
  Nothing(&'static str),
  /// Wait until then.
  Wait(u64),
  /// Download the plan's file (and, when `back` is yes, the way back).
  Download,
  /// Already downloaded and checked: ready to install.
  Ready,
}

/// What to do at a start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
  Nothing,
  /// The new release runs: watch it.
  Watch,
  /// The install did not take.
  InstallFailed,
  /// Too many starts without a healthy run: go back to `to`.
  GoBack {
    to: String,
  },
  /// Too many starts, and going back is not possible.
  StuckOnProbation(String),
}

/// A uniform number in `lo..=hi` from `rng(n)`, which returns `0..n`.
fn pick(rng: &mut dyn FnMut(u64) -> u64, (lo, hi): (u64, u64)) -> u64 {
  lo + rng(hi - lo + 1).min(hi - lo)
}

impl State {
  fn mark(plan: &Plan) -> Mark {
    Mark {
      version: plan.version.clone(),
      sha256: plan.file.sha256.clone(),
    }
  }

  pub fn is_refused(&self, plan: &Plan) -> bool {
    self.refused.contains(&Self::mark(plan))
  }

  fn tries_of(&self, m: &Mark) -> u32 {
    self
      .tries
      .iter()
      .find(|t| t.version == m.version && t.sha256 == m.sha256)
      .map_or(0, |t| t.count)
  }

  fn refuse(&mut self, m: Mark) {
    if !self.refused.contains(&m) {
      self.refused.push(m);
    }
    // At most 32 remembered: an old refusal stops nothing the list offers.
    if self.refused.len() > 32 {
      self.refused.remove(0);
    }
  }

  fn finish(&mut self, word: &str, version: &str, at: u64, why: &str) {
    self.result = Some(Outcome {
      word: word.to_string(),
      version: version.to_string(),
      at,
      why: why.to_string(),
    });
  }

  /// After a verified list whose plan is `plan` (or why there is none).
  /// `user` is "Update now": download at once, even with automatic
  /// updates off.
  pub fn on_plan(
    &mut self,
    plan: Option<&Plan>,
    now: u64,
    user: bool,
    rng: &mut dyn FnMut(u64) -> u64,
  ) -> Step {
    if self.phase != Phase::Idle {
      return Step::Nothing("an install is under way");
    }
    let Some(plan) = plan else {
      self.seen = None;
      self.due = None;
      return Step::Nothing("nothing to install");
    };
    if self.is_refused(plan) {
      return Step::Nothing("this release failed here before");
    }
    if self
      .ready
      .as_ref()
      .is_some_and(|r| r.is(&plan.version, &plan.file))
    {
      return Step::Ready;
    }
    // Another file than the one downloaded: that one is stale.
    self.ready = None;
    let m = Self::mark(plan);
    let first = match &self.seen {
      Some((s, at)) if *s == m => *at,
      _ => {
        self.seen = Some((m, now));
        self.due = None;
        self.retry_at = None;
        now
      }
    };
    if user {
      if let Some(f) = self.failed_at {
        if now < f.saturating_add(USER_RETRY) {
          return Step::Wait(f.saturating_add(USER_RETRY));
        }
      }
      return Step::Download;
    }
    if !self.auto || !self.check {
      return Step::Nothing("automatic updates are off");
    }
    if let Some(r) = self.retry_at {
      if now < r {
        return Step::Wait(r);
      }
    }
    let due = match self.due {
      Some(d) => d,
      None => {
        let d = first.saturating_add(pick(
          rng,
          if plan.urgent {
            super::hooks::urgent_delay()
          } else {
            super::hooks::normal_delay()
          },
        ));
        self.due = Some(d);
        d
      }
    };
    // An urgent release seen after a normal due was set: within 30 minutes.
    let due = if plan.urgent {
      due.min(first.saturating_add(super::hooks::urgent_delay().1))
    } else {
      due
    };
    if now < due {
      Step::Wait(due)
    } else if in_hold(now) {
      Step::Wait(hold_end(now))
    } else {
      Step::Download
    }
  }

  /// The download (and its checks) of `plan` succeeded.
  pub fn downloaded(&mut self, plan: &Plan, way_back: Option<Ready>) {
    self.ready = Some(Ready::of(&plan.version, &plan.file));
    self.way_back = way_back;
    self.retry_at = None;
    self.failed_at = None;
  }

  /// The download or its checks failed: again `RETRY` later.
  pub fn download_failed(&mut self, now: u64, rng: &mut dyn FnMut(u64) -> u64) {
    self.retry_at = Some(now.saturating_add(pick(rng, RETRY)));
    self.failed_at = Some(now);
  }

  /// The installer of the ready file is about to run, over `from`. Saved
  /// before it runs. None: nothing is ready for `plan`.
  pub fn begin_install(&mut self, plan: &Plan, now: u64) -> Option<()> {
    if self.phase != Phase::Idle
      || super::policy::same(&plan.from, &plan.version)
      || !self
        .ready
        .as_ref()
        .is_some_and(|r| r.is(&plan.version, &plan.file))
      || self.is_refused(plan)
    {
      return None;
    }
    self.phase = Phase::Installing {
      from: plan.from.clone(),
      to: plan.version.clone(),
      sha256: plan.file.sha256.clone(),
      at: now,
      back: plan.back,
    };
    Some(())
  }

  /// The installer could not even be started: back to idle, one try.
  pub fn install_not_started(&mut self, now: u64, why: &str) {
    if let Phase::Installing { to, sha256, .. } = self.phase.clone() {
      self.phase = Phase::Idle;
      self.count_try(
        Mark {
          version: to.clone(),
          sha256,
        },
        now,
        why,
      );
    }
  }

  fn count_try(&mut self, m: Mark, now: u64, why: &str) {
    let n = self.tries_of(&m) + 1;
    self
      .tries
      .retain(|t| !(t.version == m.version && t.sha256 == m.sha256));
    self.tries.push(Tries {
      version: m.version.clone(),
      sha256: m.sha256.clone(),
      count: n,
    });
    self.finish("FAILED", &m.version, now, why);
    if n >= MAX_TRIES {
      self.ready = None;
      self.refuse(m);
    }
  }

  fn recovery_failed(&mut self, candidate: &str, now: u64) -> Start {
    self.phase = Phase::Idle;
    let why = "the previous release also failed its startup check";
    self.finish("FAILED", candidate, now, why);
    Start::StuckOnProbation(why.into())
  }

  /// At every start of the app, running `running`.
  pub fn on_start(&mut self, running: &str, now: u64, way_back_at_hand: bool) -> Start {
    self.on_start_with(running, now, way_back_at_hand, true)
  }

  /// [`State::on_start`], where `list_allows` says whether the list held
  /// now still allows going back (review finding 5); when it does not, a
  /// failed probation stays and says so.
  pub fn on_start_with(
    &mut self,
    running: &str,
    now: u64,
    way_back_at_hand: bool,
    list_allows: bool,
  ) -> Start {
    if let (Phase::GoingBack { from, to, .. }, Some(image)) = (&self.phase, &mut self.image) {
      if super::policy::same(running, from) && image.previous.version == *from {
        // The restored AppImage must reach the main page as well. Never
        // exchange it back for the release that failed.
        image.restored = true;
        self.ready = None;
        self.way_back = None;
        self.phase = Phase::Watching {
          from: to.clone(),
          to: from.clone(),
          sha256: image.previous.sha256.clone(),
          at: now,
          back: Back::NotAllowed,
          launches: 1,
          ready_at: None,
        };
        return Start::Watch;
      }
      if super::policy::same(running, to)
        && image.candidate.version == *to
        && image.rollback_attempts < MAX_TRIES
        && !image.restored
      {
        // A crash before the exchange leaves the candidate running.
        // Apply the current list and file checks again before each retry.
        self.phase = Phase::Watching {
          from: from.clone(),
          to: to.clone(),
          sha256: image.candidate.sha256.clone(),
          at: now,
          back: Back::Yes,
          launches: MAX_LAUNCHES,
          ready_at: None,
        };
      }
    }
    match self.phase.clone() {
      Phase::Idle => Start::Nothing,
      Phase::GoingBack {
        from,
        to,
        at,
        watch,
      } => {
        self.ready = None;
        self.way_back = None;
        if self.image.is_none() && super::policy::same(running, &from) {
          // The failed release stays refused. A failed recovery must never
          // trigger another exchange with it.
          let launches = watch.map_or(0, |w| w.launches);
          if launches < MAX_LAUNCHES {
            self.phase = Phase::GoingBack {
              from,
              to,
              at,
              watch: Some(RecoveryWatch {
                launches: launches + 1,
                ready_at: None,
              }),
            };
            return Start::Watch;
          }
          return self.recovery_failed(&to, now);
        }
        self.phase = Phase::Idle;
        self.finish(
          "FAILED",
          &to,
          now,
          "it did not start properly, and going back did not take",
        );
        Start::Nothing
      }
      Phase::Installing {
        from,
        to,
        sha256,
        at: _,
        back,
      } => {
        if super::policy::same(running, &to) {
          self.phase = Phase::Watching {
            from,
            to,
            sha256,
            at: now,
            back,
            launches: 1,
            ready_at: None,
          };
          self.ready = None;
          Start::Watch
        } else if super::policy::same(running, &from) {
          self.phase = Phase::Idle;
          self.count_try(
            Mark {
              version: to,
              sha256,
            },
            now,
            "the installer ended without installing it",
          );
          Start::InstallFailed
        } else {
          // Installed by hand meanwhile: nothing of ours is under way.
          self.phase = Phase::Idle;
          Start::Nothing
        }
      }
      Phase::Watching {
        from,
        to,
        sha256,
        at,
        back,
        launches,
        ready_at: _,
      } => {
        if !super::policy::same(running, &to) {
          self.phase = Phase::Idle;
          return Start::Nothing;
        }
        let launches = launches + 1;
        if launches <= MAX_LAUNCHES {
          self.phase = Phase::Watching {
            from,
            to,
            sha256,
            at,
            back,
            launches,
            ready_at: None,
          };
          return Start::Watch;
        }
        if self.image.as_ref().is_some_and(|image| image.restored) {
          return self.recovery_failed(&from, now);
        }
        // Probation failed.
        self.refuse(Mark {
          version: to.clone(),
          sha256: sha256.clone(),
        });
        let back = if list_allows { back } else { Back::NotAllowed };
        if back == Back::Yes && way_back_at_hand {
          if let Some(image) = self.image.as_mut() {
            image.rollback_attempts = image.rollback_attempts.saturating_add(1);
          }
          let _ = (sha256, at);
          self.phase = Phase::GoingBack {
            from: from.clone(),
            to,
            at: now,
            watch: None,
          };
          Start::GoBack { to: from }
        } else {
          self.phase = Phase::Idle;
          let why = match back {
            Back::Yes => "it did not start properly, and the way back is not at hand",
            Back::Between => {
              "it did not start properly; going back is not possible past a release in between"
            }
            Back::NotAllowed => {
              "it did not start properly; the list no longer allows the release before"
            }
          };
          self.finish("FAILED", &to, now, why);
          Start::StuckOnProbation(why.to_string())
        }
      }
    }
  }

  /// An AppImage rollback may have replaced the file before reporting an
  /// error. Check which release starts next, even after the last attempt.
  pub fn go_back_failed(&mut self, now: u64, why: &str) {
    if let Phase::GoingBack { to, .. } = self.phase.clone() {
      if self.image.is_none() {
        self.phase = Phase::Idle;
      }
      self.finish("FAILED", &to, now, why);
    }
  }

  /// The main page of `running` is ready.
  pub fn web_ready(&mut self, running: &str, now: u64) {
    let ready_at = match &mut self.phase {
      Phase::Watching { to, ready_at, .. } if super::policy::same(running, to) => ready_at,
      Phase::GoingBack {
        from,
        watch: Some(watch),
        ..
      } if super::policy::same(running, from) => &mut watch.ready_at,
      _ => return,
    };
    ready_at.get_or_insert(now);
  }

  /// A healthy run of `running` (ready, then `HEALTHY_SECS` up, or a clean
  /// quit after ready): the probation passed. True when it did now.
  pub fn healthy(&mut self, running: &str, now: u64, clean_quit: bool) -> bool {
    let passed = |version: &str, ready_at: Option<u64>| {
      super::policy::same(running, version)
        && ready_at.is_some_and(|r| clean_quit || now.saturating_sub(r) >= HEALTHY_SECS)
    };
    let rollback = match &self.phase {
      Phase::GoingBack {
        from,
        to,
        watch: Some(watch),
        ..
      } if passed(from, watch.ready_at) => Some(to.clone()),
      Phase::Watching { to, ready_at, .. } if passed(to, *ready_at) => {
        self.image.as_mut().and_then(|image| {
          image.retire = true;
          image.restored.then(|| image.candidate.version.clone())
        })
      }
      _ => return false,
    };
    self.phase = Phase::Idle;
    self.ready = None;
    self.way_back = None;
    self.seen = None;
    self.due = None;
    if let Some(failed) = rollback {
      self.finish(
        "ROLLED_BACK",
        &failed,
        now,
        "The previous release passed its startup check",
      );
    } else {
      self.finish("UPDATED", running, now, "");
    }
    true
  }

  /// Whether the ready installer may install by itself now (at quit).
  pub fn installs_by_itself(&self, now: u64) -> bool {
    self.auto && self.check && self.phase == Phase::Idle && self.ready.is_some() && !in_hold(now)
  }

  /// The result line, while it is fresh.
  pub fn fresh_result(&self, now: u64) -> Option<&Outcome> {
    self
      .result
      .as_ref()
      .filter(|o| now.saturating_sub(o.at) <= RESULT_SECS)
  }
}
