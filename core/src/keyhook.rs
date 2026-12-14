//! Low-level keyboard hook that routes the Windows key, Ctrl+Esc, Win+S, Win+N, Win+A and
//! Win+P/K/V/X to Choc.
//!
//! The hook lives on its own thread with a message loop. The callback only updates a little
//! state, decides whether to swallow the key, and posts work elsewhere: Tauri calls go to a
//! worker thread over a channel, and input injection is posted back to the hook thread's own
//! queue so it happens after the callback returns. (Windows silently removes LL hooks whose
//! callback exceeds LowLevelHooksTimeout.) Everything Choc injects carries `INJECTED_MARKER`
//! in dwExtraInfo, and the hook passes such events through untouched.
//!
//! **Start replaced (`replaceStartMenu`)** — the Windows Start menu is disabled entirely:
//! - Win key-down is always swallowed, so the system never sees a lone Win press and Start
//!   can't open (the old "menu mask" trick leaked when a Choc popup was hidden mid-sequence).
//! - When another key is pressed while Win is held, that key is swallowed too and re-injected
//!   as [Win down, key down], so Win+E, Win+D, Win+Shift+S, Win+arrows... keep working; the
//!   rest of the combo (more keys, the real Win key-up) then passes through normally.
//! - Win+L can't be injected (the secure desktop ignores synthetic input): it calls
//!   LockWorkStation instead.
//! - A lone Win press toggles Choc's launcher on key-up. Ctrl+Esc does the same.
//!
//! **Keeping the hook alive** - Windows silently skips (and may drop) an LL hook whose thread
//! doesn't answer within LowLevelHooksTimeout (~300 ms): the key then reaches the system and
//! Start opens. That happens when Choc is occluded by a fullscreen game and Windows throttles
//! it (EcoQoS / efficiency cores), and after lock or sleep. So: the hook thread runs at
//! TIME_CRITICAL priority with power throttling disabled, and the hook is re-installed on
//! session unlock, resume from sleep, and when startguard.rs catches Windows Start / search
//! opening while replaced (the clearest sign the hook is gone).
//!
//! **Never register raw keyboard input in this process.** While any window of the process has
//! a keyboard raw-input registration (Tao does it for focused windows unless
//! `DeviceEventFilter::Always`; RIDEV_INPUTSINK does it always), Windows stops calling this
//! process's WH_KEYBOARD_LL hook. Measured live: zero callbacks, the Win key reached the system
//! and opened Start. See tauri-apps/wry#1761.
//!
//! **Key filter (`set_key_filter`)** - the host can claim plain key presses while one of its
//! non-activating popups is open (the native clipboard history keeps the user's field focused,
//! so its arrows / Enter / Esc come from here). The filter is asked about every key-down while
//! no Win key is held; it must be as cheap as the rest of the callback (an atomic, a post). A
//! claimed key-down is swallowed with its repeats and key-up.
//!
//! **Start not replaced** — Win passes through as usual; only the Win+key combos Choc owns are
//! swallowed, and the Win key-up is then re-sent after a dummy key (VK 0xE8, the AutoHotkey
//! "menu mask") so Start doesn't open on it.

use std::cell::RefCell;

use std::sync::OnceLock;

use crate::host::Menu;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Sender, channel};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
  GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
  KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_A, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_SHIFT, VK_K, VK_L, VK_LWIN, VK_N, VK_P, VK_RWIN, VK_S, VK_V, VK_X,
};
use windows::Win32::UI::WindowsAndMessaging::{
  CallNextHookEx, DispatchMessageW, GetMessageW, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_UP, MSG, PostThreadMessageW,
  SetWindowsHookExW, TranslateMessage, WH_KEYBOARD_LL, WM_APP,
};

/// dwExtraInfo of every key event Choc injects ("CHOC").
/// Synthetic Win+key press (marked so this hook lets it through): Win down, `extra` down/up,
/// Win up.
pub fn win_combo(extra: Option<VIRTUAL_KEY>) {
  let mut inputs = vec![key(VK_LWIN.0, 0, false, false)];
  if let Some(k) = extra {
    inputs.push(key(k.0, 0, false, false));
    inputs.push(key(k.0, 0, false, true));
  }
  inputs.push(key(VK_LWIN.0, 0, false, true));
  send(&inputs);
}

pub const INJECTED_MARKER: usize = 0x4348_4F43;

const VK_MASK: u16 = 0xE8;
/// wParam = Win vk. Not-replaced mode: dummy key + the held-back Win key-up.
const WM_SEND_MASK: u32 = WM_APP + 0x201;
/// wParam = win vk | key vk << 16, lParam = scan | extended << 16. Replaced mode: Win down + key down.
const WM_INJECT_COMBO: u32 = WM_APP + 0x202;
/// Re-install the hook (posted on session unlock / resume).
const WM_REINSTALL: u32 = WM_APP + 0x203;

/// What a hotkey asks the host app to do (`Lock` is handled here).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
  /// The launcher in "apps" or "search" mode.
  Launcher(&'static str),
  Center,
  Quick,
  /// One of the Win+P/K/V/X menus.
  Menu(Menu),
  Lock,
}

/// Opens the popup for a hotkey, on the monitor under the mouse pointer. Set by the host.
pub type Handler = fn(Action) -> Result<(), String>;

static HANDLER: OnceLock<Handler> = OnceLock::new();

/// Installs the host's handler (before `start`); hotkeys do nothing until then.
pub fn set_handler(handler: Handler) {
  let _ = HANDLER.set(handler);
}

/// Asked about a key-down (`vk`; `repeat`: an auto-repeat of a key already swallowed) while no
/// Win key is held: `true` swallows it. Runs inside the hook callback: no blocking, no I/O.
pub type KeyFilter = fn(vk: u32, repeat: bool) -> bool;

static FILTER: OnceLock<KeyFilter> = OnceLock::new();

/// Installs the host's key filter (once).
pub fn set_key_filter(filter: KeyFilter) {
  let _ = FILTER.set(filter);
}

static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
static WORKER: OnceLock<Sender<Action>> = OnceLock::new();

struct State {
  /// The Win key currently held, if any.
  win: Option<u32>,
  /// The Win key-down was swallowed (Start replaced mode).
  win_swallowed: bool,
  /// Replaced mode: Win down was re-injected for a combo, so the system now holds Win.
  combo_injected: bool,
  /// Not-replaced mode: a key other than Win reached the system while Win was held.
  other_passed: bool,
  /// Choc consumed a Win+key combo (S/N/A/P/K/V/X/L) while Win was held.
  consumed: bool,
  /// Keys whose key-down was swallowed: their key-up (and repeats) are swallowed too.
  eaten: [bool; 256],
}

thread_local! {
  static STATE: RefCell<State> = const {
    RefCell::new(State {
      win: None,
      win_swallowed: false,
      combo_injected: false,
      other_passed: false,
      consumed: false,
      eaten: [false; 256],
    })
  };
}

fn post(action: Action) {
  if let Some(tx) = WORKER.get() {
    let _ = tx.send(action);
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

/// Shift, Ctrl or Alt is held. Choc's own shortcuts are only the bare ones (Win+S, Ctrl+Esc):
/// with another modifier the combo belongs to Windows or an app (Win+Shift+S, Ctrl+Shift+Esc,
/// Win+Alt+K, Win+Ctrl+Shift+B...) and must reach the system untouched.
fn other_modifier(also_ctrl: bool) -> bool {
  key_down(VK_SHIFT.0 as u32) || key_down(VK_MENU.0 as u32) || (also_ctrl && key_down(VK_CONTROL.0 as u32))
}

fn is_win(vk: u32) -> bool {
  vk == VK_LWIN.0 as u32 || vk == VK_RWIN.0 as u32
}

/// The Choc action bound to Win+<vk>, if any (given the current settings).
fn combo_action(vk: u32) -> Option<Action> {
  if vk == VK_S.0 as u32 && crate::settings::replace_search() {
    Some(Action::Launcher("search"))
  } else if vk == VK_N.0 as u32 && crate::settings::replace_notifications() {
    Some(Action::Center)
  } else if vk == VK_A.0 as u32 && crate::settings::replace_quick() {
    Some(Action::Quick)
  } else if vk == VK_P.0 as u32 && crate::settings::replace_project() {
    Some(Action::Menu(Menu::Project))
  } else if vk == VK_K.0 as u32 && crate::settings::replace_cast() {
    Some(Action::Menu(Menu::Cast))
  } else if vk == VK_V.0 as u32 && crate::settings::replace_clipboard() {
    Some(Action::Menu(Menu::Clipboard))
  } else if vk == VK_X.0 as u32 && crate::settings::replace_power() {
    Some(Action::Menu(Menu::PowerMenu))
  } else {
    None
  }
}

/// Decides what to do with one key event. Returns true to swallow it.
fn handle(vk: u32, scan: u32, extended: bool, up: bool) -> bool {
  let replace_start = crate::settings::replace_start();
  STATE.with(|cell| {
    let mut st = cell.borrow_mut();
    let idx = (vk & 0xFF) as usize;

    if is_win(vk) {
      if !up {
        // A new press (not auto-repeat). A stale state (Win+L never delivers the key-up) is
        // reset because GetAsyncKeyState still reports the key as up before this event.
        if st.win != Some(vk) || !key_down(vk) {
          st.win = Some(vk);
          st.win_swallowed = replace_start;
          st.combo_injected = false;
          st.other_passed = false;
          st.consumed = false;
        }
        return st.win_swallowed;
      }
      if st.win.take().is_none() {
        return false;
      }
      if st.win_swallowed {
        if st.combo_injected {
          return false; // the system holds an injected Win down: let the real key-up end it
        }
        if !st.consumed {
          post(Action::Launcher("apps"));
        }
        return true; // the system never saw this Win press
      }
      // Not-replaced mode: mask Start only if Choc consumed a combo during this press.
      if st.consumed && !st.other_passed {
        post_hook(WM_SEND_MASK, vk as usize, 0);
        return true;
      }
      return false;
    }

    if up {
      if st.eaten[idx] {
        st.eaten[idx] = false;
        return true;
      }
      return false;
    }
    if st.win.is_none()
      && let Some(filter) = FILTER.get()
      && filter(vk, st.eaten[idx])
    {
      st.eaten[idx] = true;
      return true;
    }
    if st.eaten[idx] {
      return true; // auto-repeat of a swallowed key
    }

    // Ctrl+Esc is the other Start shortcut (not Ctrl+Shift+Esc, Task Manager).
    if replace_start
      && vk == VK_ESCAPE.0 as u32
      && st.win.is_none()
      && key_down(VK_CONTROL.0 as u32)
      && !other_modifier(false)
    {
      st.eaten[idx] = true;
      post(Action::Launcher("apps"));
      return true;
    }

    let Some(win) = st.win else { return false };

    // Choc's own Win+key combos (before anything reached the system for this press).
    if !st.combo_injected && !st.other_passed && !other_modifier(true) {
      let action = combo_action(vk).or_else(|| (st.win_swallowed && vk == VK_L.0 as u32).then_some(Action::Lock));
      if let Some(a) = action {
        st.consumed = true;
        st.eaten[idx] = true;
        post(a);
        return true;
      }
    }

    if st.win_swallowed {
      if st.combo_injected {
        return false; // the system already holds Win: further keys pass through
      }
      // First foreign key of a combo: replay [Win down, this key down] in order.
      st.combo_injected = true;
      let wparam = win as usize | (vk as usize) << 16;
      let lparam = (scan & 0xFFFF) as isize | (extended as isize) << 16;
      post_hook(WM_INJECT_COMBO, wparam, lparam);
      return true;
    }

    st.other_passed = true;
    false
  })
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  unsafe {
    if code >= 0 {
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

fn send(inputs: &[INPUT]) {
  unsafe {
    SendInput(inputs, size_of::<INPUT>() as i32);
  }
}

/// Dummy key, then the Win key-up that was held back (not-replaced mode).
fn send_mask(win_vk: u16) {
  send(&[key(VK_MASK, 0, false, false), key(VK_MASK, 0, false, true), key(win_vk, 0, true, true)]);
}

/// Win down, then the key that started the combo (replaced mode).
fn send_combo(win_vk: u16, vk: u16, scan: u16, extended: bool) {
  send(&[key(win_vk, 0, true, false), key(vk, scan, extended, false)]);
}

fn run_worker(rx: std::sync::mpsc::Receiver<Action>) {
  while let Ok(action) = rx.recv() {
    let r = match action {
      Action::Lock => unsafe { LockWorkStation() }.map_err(|e| e.to_string()),
      other => match HANDLER.get() {
        Some(handler) => handler(other),
        None => continue,
      },
    };
    if let Err(e) = r {
      log::warn!("hotkey action failed: {e}");
    }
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

thread_local! {
  static HOOK: std::cell::Cell<Option<windows::Win32::UI::WindowsAndMessaging::HHOOK>> =
    const { std::cell::Cell::new(None) };
}

/// (Re)installs the LL hook. Must run on the hook thread.
fn install_hook() {
  use windows::Win32::UI::WindowsAndMessaging::UnhookWindowsHookEx;
  unsafe {
    if let Some(old) = HOOK.with(|h| h.take()) {
      let _ = UnhookWindowsHookEx(old);
    }
    let module = GetModuleHandleW(None).ok();
    match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), module.map(Into::into), 0) {
      Ok(h) => HOOK.with(|c| c.set(Some(h))),
      Err(e) => log::error!("SetWindowsHookEx(WH_KEYBOARD_LL) failed: {e}"),
    }
  }
  // A press may have been cut in half: start clean.
  STATE.with(|cell| {
    let mut st = cell.borrow_mut();
    st.win = None;
    st.eaten = [false; 256];
  });
}

/// Asks the hook thread to re-install the hook (it may have been dropped silently after a
/// timeout). Cheap: logs and posts a message. Callers outside the session watch rate-limit it.
pub fn request_reinstall(why: &str) {
  log::warn!("[choc] keyboard hook: re-installing ({why})");
  post_hook(WM_REINSTALL, 0, 0);
}

/// Hidden window on its own thread that re-installs the hook on session unlock and resume.
fn run_session_watch() {
  use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification};
  use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, RegisterClassW, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE,
    WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
  };
  use windows::core::w;

  unsafe extern "system" fn wndproc(h: windows::Win32::Foundation::HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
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
      lpszClassName: w!("ChocKeySession"),
      ..Default::default()
    };
    RegisterClassW(&class);
    let Ok(h) = CreateWindowExW(
      WS_EX_TOOLWINDOW,
      w!("ChocKeySession"),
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
      log::error!("keyboard session watch: CreateWindowEx failed");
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

/// Removes the LL hook and ends the hook thread (quit path). Hotkeys stop working.
pub fn stop() {
  let t = HOOK_THREAD.swap(0, Ordering::SeqCst);
  if t != 0 {
    unsafe {
      let _ = PostThreadMessageW(t, windows::Win32::UI::WindowsAndMessaging::WM_QUIT, WPARAM(0), LPARAM(0));
    }
  }
}

/// Starts the worker, the hook thread and the session watch. Call once, after the app handle is stored.
pub fn start() {
  let (tx, rx) = channel();
  if WORKER.set(tx).is_err() {
    return;
  }
  std::thread::Builder::new().name("choc-hotkeys".into()).spawn(move || run_worker(rx)).ok();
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
            WM_SEND_MASK => {
              send_mask(msg.wParam.0 as u16);
              continue;
            }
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
      // stop(): WM_QUIT ended the loop.
      if let Some(h) = HOOK.with(|h| h.take()) {
        let _ = windows::Win32::UI::WindowsAndMessaging::UnhookWindowsHookEx(h);
      }
    })
    .ok();
  std::thread::Builder::new().name("choc-keysession".into()).spawn(run_session_watch).ok();
}
