//! Safety net for "replace Start / Search": if Windows' own Start menu or search panel shows up
//! anyway (a key that slipped past the hook, a focus fallback, a mouse gesture), close it at once.
//! Like the native taskbar, it is kept away rather than trusted to stay closed.
//!
//! Start and search are XAML CoreWindows of `StartMenuExperienceHost.exe` / `SearchHost.exe`
//! that get uncloaked and take the foreground when they open. The window-event hook in
//! windows_list.rs forwards those events here.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
  INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

static BUSY: AtomicBool = AtomicBool::new(false);

fn pid_of(h: HWND) -> u32 {
  let mut pid = 0u32;
  unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
  pid
}

/// Which shell surface (if any) Choc replaces for this process.
fn guarded(pid: u32) -> bool {
  let Some(path) = crate::windows_list::process_path(pid) else { return false };
  let name = path.rsplit('\\').next().unwrap_or_default().to_ascii_lowercase();
  (name == "startmenuexperiencehost.exe" && crate::settings::replace_start())
    || (name == "searchhost.exe" && crate::settings::replace_search())
}

fn send_escape() {
  let key = |up: bool| INPUT {
    r#type: INPUT_KEYBOARD,
    Anonymous: INPUT_0 {
      ki: KEYBDINPUT {
        wVk: VK_ESCAPE,
        dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
        dwExtraInfo: crate::keyhook::INJECTED_MARKER,
        ..Default::default()
      },
    },
  };
  unsafe {
    SendInput(&[key(false), key(true)], size_of::<INPUT>() as i32);
  }
}

/// Called from the WinEvent hook for foreground / uncloak / show events of top-level windows.
pub fn on_window_shown(h: HWND) {
  let pid = pid_of(h);
  if pid == 0 || !guarded(pid) || BUSY.swap(true, Ordering::SeqCst) {
    return;
  }
  std::thread::spawn(move || {
    // Let it take the foreground, then dismiss it: Esc closes Start/search, and handing the
    // foreground back to the previous app makes sure it doesn't linger.
    for _ in 0..10 {
      std::thread::sleep(Duration::from_millis(30));
      let fg = unsafe { GetForegroundWindow() };
      if pid_of(fg) == pid {
        log::info!("[choc] Windows Start/search opened while replaced: closing it");
        send_escape();
        std::thread::sleep(Duration::from_millis(30));
        let prev = crate::windows_list::last_foreground();
        if prev != 0 {
          crate::windows_list::force_foreground(HWND(prev as *mut _));
        }
        break;
      }
    }
    BUSY.store(false, Ordering::SeqCst);
  });
}
