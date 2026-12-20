// OWNER: signing
//
// What `window.updater` hears for each answer of a check: Electron's event
// names, so the page's existing update notice works unchanged.
//
// | Answer | Event | Payload |
// | --- | --- | --- |
// | a newer release | `update-available` | `version`, `releaseDate`, `releaseName`, `releaseNotes`, `notesUrl`, `downloadPage`, `urgent`, `files: []` |
// | none newer | `update-not-available` | `version` (the running one), `files: []` |
// | no list, network, timeout | `update-error` | `message`, `kind: "unavailable"` |
// | list refused (key, signature, rules, rollback) | `update-error` | `message`, `kind: "refused"`, optional `reason` |
// | list stale | `update-error` | `message`, `kind: "stale"` |
//
// `update-error` after a background check is quiet: the website's notice
// (DesktopUpdateNotice) stays hidden unless the user is already in an update
// it showed. `kind` lets a page tell "could not check" from "refused".
// Nothing here downloads or runs anything: `files` is always empty, and the
// page is pointed at `downloadPage`.

use super::check::Verdict;
use super::Error;
use serde_json::{json, Value};

pub const AVAILABLE: &str = "update-available";
pub const NOT_AVAILABLE: &str = "update-not-available";
pub const ERROR: &str = "update-error";

/// An event for the page.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
  pub event: &'static str,
  pub payload: Value,
}

/// The event and payload for one check's answer.
pub fn notice(answer: &Result<Verdict, Error>) -> Notice {
  match answer {
    Ok(Verdict::Available {
      release,
      download_page,
      ..
    }) => Notice {
      event: AVAILABLE,
      payload: json!({
        "version": release.version,
        "releaseDate": release.date,
        "releaseName": format!("6529 Desktop {}", release.version),
        "releaseNotes": release.notes,
        "notesUrl": release.notes_url,
        "downloadPage": download_page,
        "urgent": release.is_urgent(),
        "files": [],
      }),
    },
    Ok(Verdict::Current { version, .. }) => Notice {
      event: NOT_AVAILABLE,
      payload: json!({ "version": version, "files": [] }),
    },
    Err(e) => {
      let kind = match e {
        Error::Unavailable(_) | Error::Storage(_) => "unavailable",
        Error::Stale(_) => "stale",
        _ => "refused",
      };
      let mut payload = json!({ "message": e.to_string(), "kind": kind });
      if let Some(reason) = e.refusal_reason() {
        payload["reason"] = json!(reason);
      }
      Notice {
        event: ERROR,
        payload,
      }
    }
  }
}
