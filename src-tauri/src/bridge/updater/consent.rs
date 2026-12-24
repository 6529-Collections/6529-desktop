use std::sync::Mutex;

/// A dialog may outlast the bridge throttle. Keep the request and its
/// answer together without holding the updater's storage lock.
pub(super) fn apply(
  pending: &Mutex<()>,
  check: Option<bool>,
  auto: Option<bool>,
  confirm: impl FnOnce(String) -> bool,
  save: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
  let _guard = pending
    .try_lock()
    .map_err(|_| "Could not start another update settings change.")?;
  if check == Some(false) || auto == Some(false) {
    let message = format!(
      "Change update settings in 6529 Desktop?\n\n{}\n{}\n\n\
       Desktop will no longer install updates automatically. \
       You’ll need to install security updates yourself.",
      match check {
        Some(false) => "Turn off “Check for new releases”.",
        Some(true) => "Turn on “Check for new releases”.",
        None => "Leave “Check for new releases” unchanged.",
      },
      match auto {
        Some(false) => "Turn off “Install updates automatically”.",
        Some(true) => "Turn on “Install updates automatically”.",
        None => "Leave “Install updates automatically” unchanged.",
      },
    );
    if !confirm(message) {
      return Err("Update settings unchanged.".into());
    }
  }
  save()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn cancelling_either_switch_leaves_both_unchanged() {
    for (check, auto) in [
      (Some(false), None),
      (None, Some(false)),
      (Some(false), Some(false)),
      (Some(false), Some(true)),
      (Some(true), Some(false)),
    ] {
      let mut asked = false;
      let result = apply(
        &Mutex::new(()),
        check,
        auto,
        |message| {
          asked = true;
          for (label, value) in [
            ("Check for new releases", check),
            ("Install updates automatically", auto),
          ] {
            let expected = match value {
              Some(false) => format!("Turn off “{label}”."),
              Some(true) => format!("Turn on “{label}”."),
              None => format!("Leave “{label}” unchanged."),
            };
            assert!(message.lines().any(|line| line == expected));
          }
          false
        },
        || panic!("cancelled settings must not be saved"),
      );
      assert!(asked);
      assert!(result.is_err());
    }
  }

  #[test]
  fn enabling_updates_needs_no_dialog() {
    for check in [None, Some(true)] {
      for auto in [None, Some(true)] {
        let mut saved = false;
        apply(
          &Mutex::new(()),
          check,
          auto,
          |_| panic!("no setting is being turned off"),
          || {
            saved = true;
            Ok(())
          },
        )
        .unwrap();
        assert!(saved);
      }
    }
  }

  #[test]
  fn changing_both_settings_takes_one_confirmation() {
    let mut saved = false;
    apply(
      &Mutex::new(()),
      Some(true),
      Some(false),
      |message| {
        assert!(message.contains("Turn on “Check for new releases”."));
        assert!(message.contains("Turn off “Install updates automatically”."));
        true
      },
      || {
        saved = true;
        Ok(())
      },
    )
    .unwrap();
    assert!(saved);
  }

  #[test]
  fn one_dialog_covers_one_write_and_propagates_storage_errors() {
    let pending = Mutex::new(());
    let result = apply(
      &pending,
      Some(false),
      Some(false),
      |message| {
        assert!(message.contains("Turn off “Check for new releases”."));
        assert!(message.contains("Turn off “Install updates automatically”."));
        let other = apply(
          &pending,
          Some(false),
          None,
          |_| panic!("second dialog"),
          || panic!("overlapping save"),
        );
        assert!(other.is_err());
        true
      },
      || Err("storage unavailable".into()),
    );
    assert_eq!(result, Err("storage unavailable".into()));
    assert!(pending.try_lock().is_ok());
  }
}
