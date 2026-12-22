// OWNER: auto-update
//
// The update state the page shows, in the shared release standard's words
// (STANDARD-v0 R53, states U1 to U15, the same in the Validator, 6529 AI
// and 6529 Desktop). One function from what the app knows to one state:
// `window.updater.getState()` returns it and the `update-state` event
// carries it (src/bridge/updater.rs). Times are Unix seconds; the page
// writes them in UTC (R58).

use super::machine::{Phase, State};
use serde_json::{json, Value};

/// What the app knows besides the saved state.
#[derive(Clone, Debug, Default)]
pub struct Facts {
  /// The running release.
  pub running: String,
  /// The last check: None before any; Some(Ok) a verified, fresh list.
  pub checked: Option<Result<(), crate::updates::Error>>,
  pub checked_at: Option<u64>,
  /// A newer release the list offers this build (version, urgent).
  pub newer: Option<(String, bool)>,
  /// The latest compatible file already failed on this installation.
  pub refused: Option<String>,
  /// The running release is listed unsafe, with the reason.
  pub unsafe_reason: Option<String>,
  /// The list's deadline applies to this build (Unix seconds).
  pub deadline: Option<u64>,
  /// This build is below the list's `min_supported`.
  pub below_min: bool,
  /// A download under way: bytes so far and in all.
  pub downloading: Option<(u64, u64)>,
  /// Why this copy can't install by itself, if it can't.
  pub cannot_install: Option<String>,
  /// The newer release's notes and notes page (an https address the
  /// signed list gives), for "notes before installing".
  pub notes: Option<String>,
  pub notes_url: Option<String>,
}

/// Why the person must update: the running release is listed unsafe, or
/// below the list's minimum. None: no update is required of them.
pub fn must_update(f: &Facts) -> Option<&'static str> {
  if f.unsafe_reason.is_some() {
    Some("unsafe")
  } else if f.below_min {
    Some("below_minimum")
  } else {
    None
  }
}

const SELF: &str = "6529 Desktop";

fn mb(b: u64) -> String {
  format!("{:.1}", b as f64 / 1_000_000.0)
}

/// The state, U1 to U15.
pub fn state(s: &State, f: &Facts, now: u64) -> Value {
  let base = |id: &str, state: &str, label: Option<&str>, headline: String| {
    json!({
      "id": id,
      "state": state,
      "label": label,
      "headline": headline,
      "running": f.running,
      "check": s.check,
      "auto": s.auto,
      "canInstall": f.cannot_install.is_none(),
      "cannotInstallWhy": f.cannot_install,
      "checkedAt": f.checked_at,
    })
  };
  let mut v = state_of(s, f, now, &base);
  if let Some(obj) = v.as_object_mut() {
    if let Some((ver, urgent)) = &f.newer {
      obj.insert("version".into(), json!(ver));
      obj.insert("urgent".into(), json!(urgent));
      obj.insert("releaseNotes".into(), json!(f.notes));
      obj.insert("notesUrl".into(), json!(f.notes_url));
    }
    let must = must_update(f);
    obj.insert("mustUpdate".into(), json!(must.is_some()));
    obj.insert("mustUpdateWhy".into(), json!(must));
  }
  v
}

/// Builds a state: id, state word, short label, headline.
type Base<'a> = &'a dyn Fn(&str, &str, Option<&str>, String) -> Value;

fn state_of(s: &State, f: &Facts, now: u64, base: Base<'_>) -> Value {
  // An action only the person can take, or an unsafe release, first.
  if let Some(reason) = &f.unsafe_reason {
    let note = match &f.cannot_install {
      Some(why) => format!("{} {}", sentence(reason), sentence(why)),
      None => reason.clone(),
    };
    return with(
      base(
        "U12",
        "unsafe",
        Some("Needs you"),
        format!("{} is listed as unsafe.", f.running),
      ),
      // `note` too: the page shows a state's note under its headline (the
      // macOS rehearsal: the reason was in the state but never shown).
      &[("reason", json!(reason)), ("note", json!(note))],
    );
  }
  if f.below_min && f.newer.is_none() {
    if let Some(why) = &f.cannot_install {
      return with(
        base(
          "U14",
          "cannot_install",
          Some("Needs you"),
          format!(
            "{} is below the minimum supported version. {}",
            f.running,
            sentence(why)
          ),
        ),
        &[("why", json!(why)), ("deadline", json!(f.deadline))],
      );
    }
  }
  match &s.phase {
    Phase::Installing { to, .. } => {
      return base(
        "U9",
        "installing",
        Some("Updating"),
        format!("Installing {to}."),
      )
    }
    Phase::Watching { to, .. }
    | Phase::GoingBack {
      from: to,
      watch: Some(_),
      ..
    } => {
      return base(
        "U9",
        "checking",
        Some("Updating"),
        format!("Checking that {to} runs properly."),
      )
    }
    Phase::GoingBack { from, to, .. } => {
      return base(
        "U9",
        "going_back",
        Some("Updating"),
        format!("{to} didn't run properly, so {SELF} is going back to {from}."),
      )
    }
    Phase::Idle => {}
  }
  if let Some(o) = s.fresh_result(now) {
    match o.word.as_str() {
      // A newer release found since (seen in the rc3 rehearsal: "Updated
      // to .22" hid .25, its retry time and "Update now" for three days)
      // is shown instead; so is any other release than the one refused.
      "UPDATED" if super::policy::same(&o.version, &f.running) && f.newer.is_none() => {
        return base("U10", "updated", None, format!("Updated to {}.", o.version))
      }
      "ROLLED_BACK" if f.newer.as_ref().is_none_or(|(v, _)| *v == o.version) => {
        return with(
          base(
            "U11",
            "went_back",
            Some("Update failed"),
            format!(
              "{} didn't run properly, so {SELF} went back to {}.",
              o.version, f.running
            ),
          ),
          &[("failedVersion", json!(o.version))],
        )
      }
      // A try that did not take (an install cut short, seen in the macOS
      // rehearsal) is shown only while that release is not ready again:
      // while it is, U8 offers "Restart to update" (tries remain; after
      // the last one the release is refused and its download dropped).
      "FAILED"
        if (f.newer.as_ref().is_some_and(|(v, _)| *v == o.version) || f.newer.is_none())
          && s.ready.as_ref().is_none_or(|r| r.version != o.version) =>
      {
        return with(
          base(
            "U11",
            "failed",
            Some("Update failed"),
            format!(
              "{} couldn't be installed: {}. {SELF} still runs {}.",
              o.version, o.why, f.running
            ),
          ),
          &[("failedVersion", json!(o.version)), ("why", json!(o.why))],
        )
      }
      _ => {}
    }
  }
  if let Some(v) = &f.refused {
    return with(
      base(
        "U11",
        "failed",
        Some("Update failed"),
        format!("Desktop couldn't use {v}. Check for a newer release."),
      ),
      &[("failedVersion", json!(v))],
    );
  }
  if let Some((have, total)) = f.downloading {
    let v = f.newer.as_ref().map_or("the update", |(v, _)| v.as_str());
    return with(
      base(
        "U7",
        "downloading",
        Some("Updating"),
        format!("Downloading {v}: {} MB of {} MB.", mb(have), mb(total)),
      ),
      &[
        ("transferred", json!(have)),
        ("total", json!(total)),
        (
          "percent",
          json!(if total > 0 {
            have as f64 * 100.0 / total as f64
          } else {
            0.0
          }),
        ),
      ],
    );
  }
  if let Some(r) = &s.ready {
    // Ready but not installable here (U14 below): never "Restart to update".
    if f.newer.as_ref().is_some_and(|(v, _)| *v == r.version) && f.cannot_install.is_none() {
      return base(
        "U8",
        "ready",
        Some("Restart to update"),
        format!(
          "{} is ready to install. Restart {SELF} to finish.",
          r.version
        ),
      );
    }
  }
  match (&f.checked, &f.newer) {
    (None, _) => base("U2", "not_checked", None, "Not checked yet.".into()),
    (Some(Err(error)), None) => {
      let why = check_why(&error.to_string());
      let mut state = with(
        base(
          "U3",
          "couldnt_check",
          None,
          format!("Couldn't check for updates. {why}. {SELF} keeps working."),
        ),
        &[("why", json!(why))],
      );
      if let Some(reason) = error.refusal_reason() {
        state["reason"] = json!(reason);
      }
      state
    }
    (_, Some((v, urgent))) => {
      if *urgent || f.below_min {
        let mut h = format!("{v} is an urgent update.");
        if let Some(d) = f.deadline {
          h.push_str(&format!(" Install it before {}.", utc(d)));
        }
        return with(
          base("U5", "urgent", Some("Urgent update"), h),
          &[("deadline", json!(f.deadline))],
        );
      }
      // "Check for new releases" off: the list is still read (for U12 and
      // U5 above), but a plain newer release is not announced.
      if !s.check {
        return base(
          "U13",
          "auto_off",
          None,
          "Automatic updates are off (Settings).".into(),
        );
      }
      if let Some(why) = &f.cannot_install {
        return with(
          base(
            "U14",
            "cannot_install",
            None,
            format!("Updates don't install by themselves now. {}", sentence(why)),
          ),
          &[("why", json!(why))],
        );
      }
      if !s.auto || !s.check {
        return with(
          base(
            "U4",
            "available",
            Some("Update available"),
            format!("{v} is available."),
          ),
          &[("note", json!("Automatic updates are off (Settings)."))],
        );
      }
      // When the download really starts: its random time, a retry after a
      // failure, and the end of the daily hold, whichever is last.
      let due = s.due.map(|d| {
        let d = d.max(s.retry_at.unwrap_or(0));
        super::machine::hold_end(d.max(now))
      });
      match due {
        Some(due) if due > now => with(
          base(
            "U6",
            "waiting",
            Some("Update available"),
            format!("{SELF} downloads {v} by itself at about {}.", utc(due)),
          ),
          &[("due", json!(due))],
        ),
        _ => base(
          "U4",
          "available",
          Some("Update available"),
          format!("{v} is available."),
        ),
      }
    }
    (Some(Ok(())), None) => base(
      "U1",
      "up_to_date",
      Some("Up to date"),
      format!(
        "You're on the newest release. Checked {}.",
        f.checked_at.map(utc).unwrap_or_default()
      ),
    ),
  }
}

fn with(mut v: Value, extra: &[(&str, Value)]) -> Value {
  if let Some(o) = v.as_object_mut() {
    for (k, x) in extra {
      o.insert((*k).to_string(), x.clone());
    }
  }
  v
}

/// `YYYY-MM-DD HH:MM UTC`.
pub fn utc(t: u64) -> String {
  let days = (t / 86_400) as i64;
  let secs = t % 86_400;
  // Civil from days (Howard Hinnant's algorithm).
  let z = days + 719_468;
  let era = z.div_euclid(146_097);
  let doe = z - era * 146_097;
  let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
  let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
  let mp = (5 * doy + 2) / 153;
  let d = doy - (153 * mp + 2) / 5 + 1;
  let m = if mp < 10 { mp + 3 } else { mp - 9 };
  let y = yoe + era * 400 + i64::from(m <= 2);
  format!(
    "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
    secs / 3600,
    (secs % 3600) / 60
  )
}

/// The reason a check failed, as U3's sentence holds it: without the
/// error's own "couldn't check for updates:" (the headline says it
/// already), first letter capitalised, no final full stop.
/// `why` as a sentence of its own: a capital first letter and a full stop
/// (seen in the rc3 rehearsal: "...now. this build is not ...").
fn sentence(why: &str) -> String {
  let t = why.trim().trim_end_matches('.');
  let mut c = t.chars();
  match c.next() {
    Some(first) => format!("{}{}.", first.to_uppercase(), c.as_str()),
    None => String::new(),
  }
}

pub fn check_why(why: &str) -> String {
  let t = why.trim();
  let prefix = "couldn't check for updates:";
  let t = match t.get(..prefix.len()) {
    Some(head) if head.eq_ignore_ascii_case(prefix) => t[prefix.len()..].trim_start(),
    _ => t,
  };
  let t = t.trim_end_matches('.');
  let mut c = t.chars();
  match c.next() {
    Some(first) => first.to_uppercase().chain(c).collect(),
    None => "No reason given".into(),
  }
}
