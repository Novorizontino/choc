//! System shortcuts: Choc's own launcher / notification center when the settings say so,
//! otherwise synthetic Win+key presses (marked so Choc's keyboard hook lets them through).

use tauri::{AppHandle, WebviewWindow};

use windows::Win32::UI::Input::KeyboardAndMouse::{
  INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_A, VK_D,
  VK_LWIN, VK_N, VK_S, VK_TAB,
};

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
  INPUT {
    r#type: INPUT_KEYBOARD,
    Anonymous: INPUT_0 {
      ki: KEYBDINPUT {
        wVk: vk,
        dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
        dwExtraInfo: crate::keyhook::INJECTED_MARKER,
        ..Default::default()
      },
    },
  }
}

pub(crate) fn win_combo(extra: Option<VIRTUAL_KEY>) {
  let mut inputs = vec![key(VK_LWIN, false)];
  if let Some(k) = extra {
    inputs.push(key(k, false));
    inputs.push(key(k, true));
  }
  inputs.push(key(VK_LWIN, true));
  unsafe {
    SendInput(&inputs, size_of::<INPUT>() as i32);
  }
}

#[tauri::command]
pub fn open_start(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
  if crate::settings::replace_start() {
    return crate::popups::toggle_launcher_impl(&app, &crate::appbar::bar_for_window(&window), "apps");
  }
  win_combo(None);
  Ok(())
}

#[tauri::command]
pub fn open_search(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
  if crate::settings::replace_search() {
    return crate::popups::toggle_launcher_impl(&app, &crate::appbar::bar_for_window(&window), "search");
  }
  win_combo(Some(VK_S));
  Ok(())
}

#[tauri::command]
pub fn open_task_view() {
  win_combo(Some(VK_TAB));
}

#[tauri::command]
pub fn open_quick_settings(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
  if crate::settings::replace_quick() {
    return crate::popups::toggle_quick_impl(&app, &crate::appbar::bar_for_window(&window), None);
  }
  win_combo(Some(VK_A));
  Ok(())
}

#[tauri::command]
pub fn open_notifications(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
  if crate::settings::replace_notifications() {
    return crate::popups::toggle_center_impl(&app, &crate::appbar::bar_for_window(&window));
  }
  win_combo(Some(VK_N));
  Ok(())
}

#[tauri::command]
pub fn show_desktop() {
  win_combo(Some(VK_D));
}
