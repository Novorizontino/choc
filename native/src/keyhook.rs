//! Low-level keyboard hook (WH_KEYBOARD_LL), adapted from src-tauri/src/keyhook.rs in its
//! "Start replaced" mode only (the spike has no settings):
//! - Win key-down is always swallowed, so the system never sees a lone Win press and Start
//!   can't open. A lone Win tap (or Ctrl+Esc) toggles Choc's popup on key-up.
//! - When another key is pressed while Win is held, that key is swallowed and re-injected as
//!   [Win down, key down] (with `INJECTED_MARKER`), so Win+E, Win+D, Win+R... keep working.
//! - Win+L can't be injected (secure desktop): it calls LockWorkStation instead.
//!
//! The hook lives on its own TIME_CRITICAL thread with a message loop and power throttling
//! disabled; the callback only updates a little state and posts work elsewhere (injection is
//! posted back to the hook thread's queue, UI work goes to the Slint event loop through the
//! `on_toggle` callback). It is re-installed on session unlock and resume from sleep.
//!
//! **Never register raw keyboard input in this process**: while any raw-input registration for
//! the keyboard exists, Windows stops calling the LL hook. See main.rs (DeviceEvents::Never).

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
  GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
  KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_L, VK_LWIN, VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
  CallNextHookEx, DispatchMessageW, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_UP, MSG,
  PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP,
};

/// dwExtraInfo of every key event Choc injects ("CHOC").
pub const INJECTED_MARKER: usize = 0x4348_4F43;

/// wParam = win vk | key vk << 16, lParam = scan | extended << 16: Win down + key down.
const WM_INJECT_COMBO: u32 = WM_APP + 0x202;
/// Re-install the hook (posted on session unlock / resume).
const WM_REINSTALL: u32 = WM_APP + 0x203;

static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
static ON_TOGGLE: OnceLock<fn(Instant)> = OnceLock::new();
/// Every hook callback (any key), for the health log.
pub static CALLBACKS: AtomicU64 = AtomicU64::new(0);
/// Lone Win taps / Ctrl+Esc that toggled the popup.
pub static TOGGLES: AtomicU64 = AtomicU64::new(0);
/// Win+key combos re-injected.
pub static COMBOS: AtomicU64 = AtomicU64::new(0);

struct State {
  /// The Win key currently held, if any.
  win: Option<u32>,
  /// Win down was re-injected for a combo, so the system now holds Win.
  combo_injected: bool,
  /// Choc consumed a Win+key combo while Win was held.
  consumed: bool,
  /// Keys whose key-down was swallowed: their key-up (and repeats) are swallowed too.
  eaten: [bool; 256],
}

thread_local! {
  static STATE: RefCell<State> =
    const { RefCell::new(State { win: None, combo_injected: false, consumed: false, eaten: [false; 256] }) };
  static HOOK: Cell<Option<HHOOK>> = const { Cell::new(None) };
}

fn toggle() {
  TOGGLES.fetch_add(1, Ordering::Relaxed);
  if let Some(f) = ON_TOGGLE.get() {
    f(Instant::now());
  }
}

fn post_hook(msg: u32, wparam: usize, lparam: isize) {
  let tid = HOOK_THREAD.load(Ordering::SeqCst);
  unsafe {
    let _ = PostThreadMessageW(tid, msg, WPARAM(wparam), LPARAM(lparam));
  }
}

fn key_down(vk: u32) -> bool {
  unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

fn is_win(vk: u32) -> bool {
  vk == VK_LWIN.0 as u32 || vk == VK_RWIN.0 as u32
}

/// Decides what to do with one key event. Returns true to swallow it.
fn handle(vk: u32, scan: u32, extended: bool, up: bool) -> bool {
  STATE.with(|cell| {
    let mut st = cell.borrow_mut();
    let idx = (vk & 0xFF) as usize;

    if is_win(vk) {
      if !up {
        // A new press (not auto-repeat). A stale state (Win+L never delivers the key-up) is
        // reset because GetAsyncKeyState still reports the key as up before this event.
        if st.win != Some(vk) || !key_down(vk) {
          st.win = Some(vk);
          st.combo_injected = false;
          st.consumed = false;
        }
        return true;
      }
      if st.win.take().is_none() {
        return false;
      }
      if st.combo_injected {
        return false; // the system holds an injected Win down: let the real key-up end it
      }
      if !st.consumed {
        toggle();
      }
      return true; // the system never saw this Win press
    }

    if up {
      if st.eaten[idx] {
        st.eaten[idx] = false;
        return true;
      }
      return false;
    }
    if st.eaten[idx] {
      return true; // auto-repeat of a swallowed key
    }

    // Ctrl+Esc is the other Start shortcut.
    if vk == VK_ESCAPE.0 as u32 && st.win.is_none() && key_down(VK_CONTROL.0 as u32) {
      st.eaten[idx] = true;
      toggle();
      return true;
    }

    let Some(win) = st.win else { return false };

    if !st.combo_injected && vk == VK_L.0 as u32 {
      st.consumed = true;
      st.eaten[idx] = true;
      unsafe {
        let _ = LockWorkStation();
      }
      return true;
    }

    if st.combo_injected {
      return false; // the system already holds Win: further keys pass through
    }
    // First foreign key of a combo: replay [Win down, this key down] in order.
    st.combo_injected = true;
    COMBOS.fetch_add(1, Ordering::Relaxed);
    let wparam = win as usize | (vk as usize) << 16;
    let lparam = (scan & 0xFFFF) as isize | (extended as isize) << 16;
    post_hook(WM_INJECT_COMBO, wparam, lparam);
    true
  })
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  unsafe {
    if code >= 0 {
      CALLBACKS.fetch_add(1, Ordering::Relaxed);
      let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
      if kb.dwExtraInfo != INJECTED_MARKER
        && handle(kb.vkCode, kb.scanCode, kb.flags.0 & LLKHF_EXTENDED.0 != 0, kb.flags.0 & LLKHF_UP.0 != 0)
      {
        return LRESULT(1);
      }
    }
    CallNextHookEx(None, code, wparam, lparam)
  }
}

fn key(vk: u16, scan: u16, extended: bool, up: bool) -> INPUT {
  let mut flags = KEYBD_EVENT_FLAGS(0);
  if up {
    flags |= KEYEVENTF_KEYUP;
  }
  if extended {
    flags |= KEYEVENTF_EXTENDEDKEY;
  }
  INPUT {
    r#type: INPUT_KEYBOARD,
    Anonymous: INPUT_0 {
      ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, dwExtraInfo: INJECTED_MARKER, ..Default::default() },
    },
  }
}

/// Win down, then the key that started the combo.
fn send_combo(win_vk: u16, vk: u16, scan: u16, extended: bool) {
  let inputs = [key(win_vk, 0, true, false), key(vk, scan, extended, false)];
  unsafe {
    SendInput(&inputs, size_of::<INPUT>() as i32);
  }
}

/// Disables EcoQoS / power throttling for the process and the calling thread, so the hook
/// keeps answering in time while Choc is in the background.
fn disable_power_throttling() {
  use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation, SetThreadInformation,
    THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
    ThreadPowerThrottling,
  };
  unsafe {
    let p = PROCESS_POWER_THROTTLING_STATE {
      Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
      ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
      StateMask: 0,
    };
    let _ = SetProcessInformation(
      GetCurrentProcess(),
      ProcessPowerThrottling,
      &p as *const _ as *const _,
      size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
    );
    let t = THREAD_POWER_THROTTLING_STATE {
      Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
      ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
      StateMask: 0,
    };
    let _ = SetThreadInformation(
      GetCurrentThread(),
      ThreadPowerThrottling,
      &t as *const _ as *const _,
      size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
    );
  }
}

/// (Re)installs the LL hook. Must run on the hook thread.
fn install_hook() {
  unsafe {
    if let Some(old) = HOOK.with(|h| h.take()) {
      let _ = UnhookWindowsHookEx(old);
    }
    let module = GetModuleHandleW(None).ok();
    match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), module.map(Into::into), 0) {
      Ok(h) => HOOK.with(|c| c.set(Some(h))),
      Err(e) => eprintln!("[keyhook] SetWindowsHookEx(WH_KEYBOARD_LL) failed: {e}"),
    }
  }
  // A press may have been cut in half: start clean.
  STATE.with(|cell| {
    let mut st = cell.borrow_mut();
    st.win = None;
    st.eaten = [false; 256];
  });
}

fn request_reinstall(why: &str) {
  eprintln!("[keyhook] re-installing ({why})");
  post_hook(WM_REINSTALL, 0, 0);
}

/// Hidden window on its own thread that re-installs the hook on session unlock and resume.
fn run_session_watch() {
  use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification};
  use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, RegisterClassW, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_POPUP,
  };
  use windows::core::w;

  unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
      match msg {
        // WTS_SESSION_UNLOCK = 8
        WM_WTSSESSION_CHANGE if wp.0 == 8 => {
          request_reinstall("session unlocked");
          LRESULT(0)
        }
        // PBT_APMRESUMEAUTOMATIC = 0x12
        WM_POWERBROADCAST if wp.0 == 0x12 => {
          request_reinstall("resumed from sleep");
          LRESULT(1)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
      }
    }
  }

  unsafe {
    let instance = GetModuleHandleW(None).unwrap_or_default();
    let class = WNDCLASSW {
      lpfnWndProc: Some(wndproc),
      hInstance: instance.into(),
      lpszClassName: w!("ChocNativeKeySession"),
      ..Default::default()
    };
    RegisterClassW(&class);
    let Ok(h) = CreateWindowExW(
      WS_EX_TOOLWINDOW,
      w!("ChocNativeKeySession"),
      w!(""),
      WS_POPUP,
      0,
      0,
      0,
      0,
      None,
      None,
      Some(instance.into()),
      None,
    ) else {
      eprintln!("[keyhook] session watch: CreateWindowEx failed");
      return;
    };
    let _ = WTSRegisterSessionNotification(h, NOTIFY_FOR_THIS_SESSION);
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
      let _ = TranslateMessage(&msg);
      DispatchMessageW(&msg);
    }
  }
}

/// Starts the hook thread and the session watch. `on_toggle` runs on the hook thread with the
/// time of the key event: it must only post work (e.g. `slint::invoke_from_event_loop`).
pub fn start(on_toggle: fn(Instant)) {
  if ON_TOGGLE.set(on_toggle).is_err() {
    return;
  }
  std::thread::Builder::new()
    .name("choc-keyhook".into())
    .spawn(|| unsafe {
      use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
      HOOK_THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
      let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
      disable_power_throttling();
      install_hook();
      let mut msg = MSG::default();
      while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        if msg.hwnd.is_invalid() {
          match msg.message {
            WM_INJECT_COMBO => {
              let (w, l) = (msg.wParam.0, msg.lParam.0);
              send_combo((w & 0xFFFF) as u16, (w >> 16) as u16, (l & 0xFFFF) as u16, l >> 16 & 1 == 1);
              continue;
            }
            WM_REINSTALL => {
              install_hook();
              continue;
            }
            _ => {}
          }
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
      }
    })
    .ok();
  std::thread::Builder::new().name("choc-keysession".into()).spawn(run_session_watch).ok();
}
