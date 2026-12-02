//! `SHAppBarMessage` without shell32, for Choc's own AppBars.
//!
//! shell32 sends an AppBar message to the topmost `Shell_TrayWnd` as WM_COPYDATA (dwData = 0):
//! APPBARDATA in its 32/64-bit neutral layout, then the message, a shared-memory handle and the
//! process id of the window's owner. ABM_QUERYPOS, ABM_SETPOS and ABM_GETTASKBARPOS carry the
//! APPBARDATA a second time in shared memory (SHAllocShared into the tray's process), where the
//! shell writes its answer.
//!
//! In Choc's process that path breaks: Choc runs with package identity (the sparse package of
//! the notification listener), and shell32 then passes a pointer of Choc's address space in
//! place of the shared-memory handle. Explorer cannot read it: ABM_SETPOS returns TRUE, the
//! rectangle is never stored and the work area never shrinks, so maximized windows covered the
//! bar. The same calls from an unpackaged process work. This module builds the message itself
//! and sends it straight to explorer's `Shell_TrayWnd` (not to Choc's tray host of the same
//! class, see tray.rs), with the shared memory allocated in explorer's process, as shell32 does
//! for an unpackaged caller.

use std::ffi::c_void;

use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::Shell::{
  ABM_GETTASKBARPOS, ABM_QUERYPOS, ABM_SETPOS, APPBARDATA, SHAllocShared, SHAppBarMessage, SHFreeShared, SHLockShared,
  SHUnlockShared,
};
use windows::Win32::UI::WindowsAndMessaging::{
  GetWindowThreadProcessId, SMTO_ABORTIFHUNG, SMTO_NORMAL, SendMessageTimeoutW, WM_COPYDATA,
};

/// APPBARDATA as the shell reads it from any process: 32-bit window handle, 64-bit lParam.
#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct AppBarData3264 {
  cb_size: u32,
  hwnd: u32,
  callback_message: u32,
  edge: u32,
  rc: RECT,
  lparam: i64,
}

/// The WM_COPYDATA payload: the data, the message, the shared copy and its process.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AppBarMsg3264 {
  abd: AppBarData3264,
  message: u32,
  _pad: u32,
  shared: u64,
  process_id: u32,
  _pad2: u32,
}

const _: () = assert!(size_of::<AppBarData3264>() == 40);
const _: () = assert!(size_of::<AppBarMsg3264>() == 64);

/// Long enough for a busy explorer, short enough not to freeze the bar if it hangs.
const TIMEOUT_MS: u32 = 3000;

fn to_3264(d: &APPBARDATA) -> AppBarData3264 {
  AppBarData3264 {
    cb_size: size_of::<AppBarData3264>() as u32,
    hwnd: d.hWnd.0 as usize as u32,
    callback_message: d.uCallbackMessage,
    edge: d.uEdge,
    rc: d.rc,
    lparam: d.lParam.0 as i64,
  }
}

/// Sends an AppBar message to explorer the way shell32 does for an unpackaged process. Falls
/// back to `SHAppBarMessage` when explorer's taskbar is not there (explorer restarting).
pub fn send(message: u32, data: &mut APPBARDATA) -> usize {
  let Some(tray) = crate::taskbar::explorer_tray() else {
    return unsafe { SHAppBarMessage(message, data) };
  };
  let mut tray_pid = 0u32;
  unsafe { GetWindowThreadProcessId(tray, Some(&mut tray_pid)) };
  let abd = to_3264(data);
  let uses_shared = matches!(message, ABM_QUERYPOS | ABM_SETPOS | ABM_GETTASKBARPOS);
  let shared = if uses_shared {
    let h = unsafe { SHAllocShared(Some(&abd as *const _ as *const c_void), size_of::<AppBarData3264>() as u32, tray_pid) };
    if h.is_invalid() {
      return 0;
    }
    Some(h)
  } else {
    None
  };
  let msg = AppBarMsg3264 {
    abd,
    message,
    shared: shared.map_or(0, |h| h.0 as usize as u64),
    process_id: tray_pid,
    ..Default::default()
  };
  let cds = COPYDATASTRUCT {
    dwData: 0,
    cbData: size_of::<AppBarMsg3264>() as u32,
    lpData: &msg as *const _ as *mut c_void,
  };
  let mut result = 0usize;
  let ok = unsafe {
    SendMessageTimeoutW(
      tray,
      WM_COPYDATA,
      WPARAM(data.hWnd.0 as usize),
      LPARAM(&cds as *const _ as isize),
      SMTO_NORMAL | SMTO_ABORTIFHUNG,
      TIMEOUT_MS,
      Some(&mut result),
    )
  };
  if let Some(h) = shared {
    unsafe {
      let p = SHLockShared(h, tray_pid);
      if !p.is_null() {
        let back: AppBarData3264 = std::ptr::read_unaligned(p as *const AppBarData3264);
        data.rc = back.rc;
        let _ = SHUnlockShared(p);
      }
      let _ = SHFreeShared(h, tray_pid);
    }
  }
  if ok.0 == 0 { 0 } else { result }
}

#[cfg(test)]
mod tests {
  use super::*;
  use windows::Win32::Foundation::HWND;

  #[test]
  fn layout_matches_the_shell() {
    let d = APPBARDATA {
      cbSize: size_of::<APPBARDATA>() as u32,
      hWnd: HWND(0x2c0418 as *mut _),
      uCallbackMessage: 0x8101,
      uEdge: 3,
      rc: RECT { left: 1920, top: 1040, right: 3840, bottom: 1080 },
      lParam: LPARAM(1),
    };
    let a = to_3264(&d);
    let bytes: [u8; 40] = unsafe { std::mem::transmute(a) };
    let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
    // Same words shell32 sends (seen in the tray host): 28 hwnd cbm edge rc... lParam.
    assert_eq!(
      (0..10).map(word).collect::<Vec<_>>(),
      vec![0x28, 0x2c0418, 0x8101, 3, 1920, 1040, 3840, 1080, 1, 0]
    );
  }
}
