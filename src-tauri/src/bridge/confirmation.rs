use std::sync::{mpsc, Mutex};
use tauri::{AppHandle, Runtime, WebviewWindow};

/// Called on a blocking worker. Only the main thread opens a native dialog.
pub(super) fn ask<R: Runtime>(app: &AppHandle<R>, message: String) -> bool {
  static PENDING: Mutex<()> = Mutex::new(());
  let Ok(_guard) = PENDING.try_lock() else {
    return false;
  };
  let Some(window) = crate::main_window(app) else {
    return false;
  };
  let (reply, answer) = mpsc::channel();
  let handle = app.clone();
  app
    .run_on_main_thread(move || {
      let confirmed = crate::window::main_window_at_app(&handle) && dialog(&window, &message);
      let _ = reply.send(confirmed);
    })
    .is_ok()
    && answer.recv() == Ok(true)
    && crate::window::main_window_at_app(app)
}

#[cfg(windows)]
fn dialog<R: Runtime>(window: &WebviewWindow<R>, message: &str) -> bool {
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
fn dialog<R: Runtime>(_window: &WebviewWindow<R>, message: &str) -> bool {
  use objc2::MainThreadMarker;
  use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn};
  use objc2_foundation::NSString;

  let Some(mtm) = MainThreadMarker::new() else {
    return false;
  };
  let alert = NSAlert::new(mtm);
  alert.setMessageText(&NSString::from_str("6529 Desktop"));
  alert.setInformativeText(&NSString::from_str(message));
  let _ = alert.addButtonWithTitle(&NSString::from_str("Cancel"));
  let _ = alert.addButtonWithTitle(&NSString::from_str("Continue"));
  alert.runModal() == NSAlertSecondButtonReturn
}

#[cfg(target_os = "linux")]
fn dialog<R: Runtime>(window: &WebviewWindow<R>, message: &str) -> bool {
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
  dialog.add_button("Cancel", ResponseType::Cancel);
  dialog.add_button("Continue", ResponseType::Accept);
  dialog.set_default_response(ResponseType::Cancel);
  let answer = dialog.run();
  dialog.close();
  answer == ResponseType::Accept
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn dialog<R: Runtime>(_window: &WebviewWindow<R>, _message: &str) -> bool {
  false
}
