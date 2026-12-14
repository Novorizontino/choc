//! Safety net for "replace Start / Search": if Windows' own Start menu or search panel shows up
//! anyway (a key that slipped past the hook, a focus fallback, a mouse gesture), close it at once.
//! Like the native taskbar, it is kept away rather than trusted to stay closed.
//!
//! Start and search are XAML CoreWindows of `StartMenuExperienceHost.exe` / `SearchHost.exe`
//! that get uncloaked and take the foreground when they open. The window-event hook in
//! windows_list.rs forwards those events here.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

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

/// Last hook re-install requested from here, so a Start window that keeps reopening can't
/// turn into a re-install loop.
static LAST_REINSTALL: Mutex<Option<Instant>> = Mutex::new(None);
const REINSTALL_EVERY: Duration = Duration::from_secs(5);

/// Windows Start/search showing up while replaced usually means the keyboard hook was silently
/// removed after a timeout (Win then reaches the system and Choc's launcher never opens): ask
/// for a fresh hook, at most once every few seconds.
fn reinstall_hook_rate_limited() {
  let mut last = LAST_REINSTALL.lock().unwrap_or_else(|e| e.into_inner());
  if last.is_some_and(|t| t.elapsed() < REINSTALL_EVERY) {
    return;
  }
  *last = Some(Instant::now());
  drop(last);
  crate::keyhook::request_reinstall("Windows Start/search opened while replaced");
}

/// Called from the WinEvent hook for foreground / uncloak / show events of top-level windows.
pub fn on_window_shown(h: HWND) {
  let pid = pid_of(h);
  if pid == 0 || !guarded(pid) || BUSY.swap(true, Ordering::SeqCst) {
    return;
  }
  // The window-event hook notes the new foreground right after this call, so read the
  // previous app now; later it would be the Start window itself.
  let prev = crate::windows_list::last_foreground();
  std::thread::spawn(move || {
    // Let it take the foreground, then dismiss it: Esc closes Start/search, and handing the
    // foreground back to the previous app makes sure it doesn't linger.
    for _ in 0..10 {
      std::thread::sleep(Duration::from_millis(30));
      let fg = unsafe { GetForegroundWindow() };
      if pid_of(fg) == pid {
        log::info!("[choc] Windows Start/search opened while replaced: closing it");
        send_escape();
        reinstall_hook_rate_limited();
        std::thread::sleep(Duration::from_millis(30));
        // An earlier event may already have noted Start/search as the foreground: never hand
        // the focus back to it.
        if prev != 0 && pid_of(HWND(prev as *mut _)) != pid {
          crate::windows_list::force_foreground(HWND(prev as *mut _));
        }
        break;
      }
    }
    BUSY.store(false, Ordering::SeqCst);
  });
}
