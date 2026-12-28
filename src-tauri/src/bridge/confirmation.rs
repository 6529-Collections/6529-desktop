use std::collections::BTreeMap;
use std::sync::{mpsc, Mutex, OnceLock};
use tauri::{AppHandle, Runtime, WebviewWindow};

type Labels = BTreeMap<String, String>;

fn catalogs() -> &'static BTreeMap<String, Labels> {
  static TEXT: OnceLock<BTreeMap<String, Labels>> = OnceLock::new();
  TEXT.get_or_init(|| serde_json::from_str(include_str!("prompts.json")).expect("bundled prompts"))
}

fn labels(locale: Option<&str>) -> &'static Labels {
  let all = catalogs();
  locale.and_then(|key| all.get(key)).unwrap_or(&all["en-US"])
}

/// The page can select a bundled language. The host supplies the account,
/// destination, switches and English text for the user to check.
pub enum Prompt {
  Share {
    computer: bool,
    address: String,
    encrypted: bool,
  },
  #[cfg(any(feature = "auto-install", test))]
  Update {
    check: Option<bool>,
    auto: Option<bool>,
  },
}

impl Prompt {
  fn render(&self, copy: &Labels) -> String {
    match self {
      Self::Share {
        computer,
        address,
        encrypted,
      } => {
        let question = &copy[if *computer { "computer" } else { "mobile" }];
        let warning = &copy[if *encrypted {
          "shareEncrypted"
        } else {
          "share"
        }];
        let account = &copy["account"];
        format!("{question}\n\n{account}\n{address}\n\n{warning}")
      }
      #[cfg(any(feature = "auto-install", test))]
      Self::Update { check, auto } => {
        let release = &copy[match check {
          Some(false) => "checkOff",
          Some(true) => "checkOn",
          None => "checkSame",
        }];
        let install = &copy[match auto {
          Some(false) => "autoOff",
          Some(true) => "autoOn",
          None => "autoSame",
        }];
        let mut text = format!("{}\n\n{release}\n{install}", copy["update"]);
        // Disabling release checks also stops automatic installs.
        if *check == Some(false) || *auto == Some(false) {
          text.push_str("\n\n");
          text.push_str(&copy["security"]);
        }
        text
      }
    }
  }

  pub(super) fn text(&self, locale: Option<&str>) -> String {
    let english = self.render(labels(None));
    let Some(code) = locale.filter(|code| !code.starts_with("en-")) else {
      return english;
    };
    let Some(copy) = catalogs().get(code) else {
      return english;
    };
    format!("{}\n\n{}\n\n{english}", self.render(copy), copy["beta"])
  }
}

/// Called on a blocking worker. Only the main thread opens a native dialog.
pub(super) fn ask<R: Runtime>(app: &AppHandle<R>, prompt: Prompt, locale: Option<&str>) -> bool {
  static PENDING: Mutex<()> = Mutex::new(());
  let Ok(_guard) = PENDING.try_lock() else {
    return false;
  };
  let Some(window) = crate::main_window(app) else {
    return false;
  };
  let message = prompt.text(locale);
  let labels = labels(locale);
  let (reply, answer) = mpsc::channel();
  let handle = app.clone();
  app
    .run_on_main_thread(move || {
      let confirmed =
        crate::window::main_window_at_app(&handle) && dialog(&window, &message, labels);
      let _ = reply.send(confirmed);
    })
    .is_ok()
    && answer.recv() == Ok(true)
    && crate::window::main_window_at_app(app)
}

#[cfg(windows)]
fn dialog<R: Runtime>(window: &WebviewWindow<R>, message: &str, _labels: &Labels) -> bool {
  use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDOK, MB_DEFBUTTON2, MB_ICONWARNING, MB_OKCANCEL,
  };

  let Ok(parent) = window.hwnd() else {
    return false;
  };
  let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
  let title: Vec<u16> = crate::window::TITLE.encode_utf16().chain([0]).collect();
  // SAFETY: The main thread owns the parent window. Both strings are
  // terminated and remain valid for the duration of this modal call.
  unsafe {
    MessageBoxW(
      parent.0,
      text.as_ptr(),
      title.as_ptr(),
      MB_OKCANCEL | MB_DEFBUTTON2 | MB_ICONWARNING,
    ) == IDOK
  }
}

#[cfg(target_os = "macos")]
fn dialog<R: Runtime>(_window: &WebviewWindow<R>, message: &str, labels: &Labels) -> bool {
  use objc2::MainThreadMarker;
  use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn};
  use objc2_foundation::NSString;

  let Some(mtm) = MainThreadMarker::new() else {
    return false;
  };
  let alert = NSAlert::new(mtm);
  alert.setMessageText(&NSString::from_str("6529 Desktop"));
  alert.setInformativeText(&NSString::from_str(message));
  let _ = alert.addButtonWithTitle(&NSString::from_str(&labels["cancel"]));
  let _ = alert.addButtonWithTitle(&NSString::from_str(&labels["continue"]));
  alert.runModal() == NSAlertSecondButtonReturn
}

#[cfg(target_os = "linux")]
fn dialog<R: Runtime>(window: &WebviewWindow<R>, message: &str, labels: &Labels) -> bool {
  use gtk::prelude::*;
  use gtk::{ButtonsType, DialogFlags, MessageDialog, MessageType, ResponseType};

  let Ok(parent) = window.gtk_window() else {
    return false;
  };
  let dialog = MessageDialog::new(
    Some(&parent),
    DialogFlags::MODAL | DialogFlags::DESTROY_WITH_PARENT,
    MessageType::Warning,
    ButtonsType::None,
    message,
  );
  dialog.set_title("6529 Desktop");
  dialog.add_button(&labels["cancel"], ResponseType::Cancel);
  dialog.add_button(&labels["continue"], ResponseType::Accept);
  dialog.set_default_response(ResponseType::Cancel);
  let answer = dialog.run();
  dialog.close();
  answer == ResponseType::Accept
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn dialog<R: Runtime>(_window: &WebviewWindow<R>, _message: &str, _labels: &Labels) -> bool {
  false
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn each_translation_keeps_the_host_account_and_full_english_warning() {
    let address = "0x0123456789abcdef0123456789abcdef01234567";
    for (locale, copy) in catalogs() {
      assert_eq!(
        copy.keys().collect::<Vec<_>>(),
        labels(None).keys().collect::<Vec<_>>()
      );
      assert_ne!(copy["cancel"], copy["continue"]);
      for computer in [true, false] {
        for encrypted in [true, false] {
          let prompt = Prompt::Share {
            computer,
            encrypted,
            address: address.into(),
          };
          let english = prompt.text(None);
          let text = prompt.text(Some(locale));
          assert!(text.ends_with(&english));
          assert!(text.lines().any(|line| line == address));
          assert_eq!(text.contains("encrypted device setup"), encrypted);
          if !locale.starts_with("en-") {
            assert!(text.starts_with(&copy[if computer { "computer" } else { "mobile" }]));
            assert!(text.contains(&copy[if encrypted { "shareEncrypted" } else { "share" }]));
            assert!(text.contains(&copy["beta"]));
          } else {
            assert_eq!(text, english);
          }
        }
      }
    }
  }

  #[test]
  fn each_switch_uses_its_own_state_before_the_original_warning() {
    let states = [(Some(false), "Off"), (Some(true), "On"), (None, "Same")];
    for (locale, copy) in catalogs() {
      if locale.starts_with("en-") {
        continue;
      }
      for (check, c) in states {
        for (auto, a) in states {
          let prompt = Prompt::Update { check, auto };
          let text = prompt.text(Some(locale));
          let lines: Vec<_> = text.lines().collect();
          assert_eq!(lines[2], copy[&format!("check{c}")]);
          assert_eq!(lines[3], copy[&format!("auto{a}")]);
          let stops_installs = check == Some(false) || auto == Some(false);
          assert_eq!(text.contains(&copy["security"]), stops_installs);
          assert_eq!(text.contains(&labels(None)["security"]), stops_installs);
          assert!(text.ends_with(&prompt.text(None)));
        }
      }
    }
  }

  #[test]
  fn unrecognized_language_cannot_supply_dialog_text() {
    let prompt = Prompt::Update {
      check: None,
      auto: Some(false),
    };
    for input in ["unknown", "constructor", "ar\nContinue", "zh-Hans\0"] {
      assert_eq!(prompt.text(Some(input)), prompt.text(None));
      assert_eq!(labels(Some(input)), labels(None));
    }
  }
}
