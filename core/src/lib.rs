//! Choc core: every UI-independent system module (audio, network, tray host, keyboard hook...).
//! No UI toolkit in here: state changes leave through `events` (see `Event`), and the few calls
//! into the host app (popup state, appbar requests, hotkey actions) go through `host`.

pub mod appbar_msg;
pub mod audio;
#[cfg(not(feature = "store"))]
pub mod autostart;
#[cfg(feature = "store")]
#[path = "autostart_store.rs"]
pub mod autostart;
pub mod brightness;
pub mod cast;
pub mod clipboard;
pub mod display;
pub mod events;
pub mod host;
pub mod icons;
pub mod keyhook;
pub mod jumplist;
pub mod launcher;
pub mod logfile;
pub mod media;
pub mod network;
pub mod notifications;
pub mod pinned;
pub mod power;
pub mod powermenu;
pub mod quiet_hours;
pub mod radios;
pub mod settings;
pub mod shellexec;
pub mod startguard;
pub mod taskbar;
pub mod tray;
pub mod tray_order;
pub mod windows_list;
pub mod winrt;

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

pub use events::Event;

/// Must match `identifier` in tauri.conf.json (Tauri's app_config_dir is %APPDATA%\<identifier>).
pub const IDENTIFIER: &str = "dev.choc.bar";

/// %APPDATA%\dev.choc.bar, created on demand. Works without an AppHandle (CLI mode).
pub fn config_dir() -> PathBuf {
  let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
  let dir = base.join(IDENTIFIER);
  let _ = std::fs::create_dir_all(&dir);
  dir
}

/// Initializes COM (STA) once on the current thread. Never uninitialized: threads that call
/// this are either long-lived workers or pool threads.
pub fn com_init() {
  thread_local! { static INIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
  INIT.with(|i| {
    if !i.get() {
      // S_FALSE / RPC_E_CHANGED_MODE are fine: COM is usable either way.
      let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
      i.set(true);
    }
  });
}

/// Lets the program about to be started take the foreground. Choc launches through Explorer (or
/// directly) after its popup has already handed the focus back, so without this Windows' focus
/// stealing rules keep the new window behind the one that had the focus. Call it right before
/// the launch; Choc itself qualifies because it got the last input (the click or key).
pub fn allow_foreground() {
  use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
  let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}

pub fn wide(s: &str) -> Vec<u16> {
  s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(buf: &[u16]) -> String {
  let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
  String::from_utf16_lossy(&buf[..end])
}

pub fn hwnd(h: isize) -> HWND {
  HWND(h as *mut core::ffi::c_void)
}

pub fn hwnd_val(h: HWND) -> isize {
  h.0 as isize
}
