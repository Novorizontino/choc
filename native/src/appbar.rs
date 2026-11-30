//! Registers the bar window as a shell AppBar docked to the top of the primary monitor, so the
//! work area shrinks and maximized windows sit below it. Ported from src-tauri/src/appbar.rs
//! (main bar, top edge only).
//!
//! All calls except `remove` run on the UI thread, which owns the bar window. No lock is held
//! across SHAppBarMessage: the shell may send ABN_POSCHANGED re-entrantly while we wait for it.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{
  ABE_TOP, ABM_ACTIVATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_WINDOWPOSCHANGED, ABN_FULLSCREENAPP,
  ABN_POSCHANGED, APPBARDATA, DefSubclassProc, SHAppBarMessage, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
  GWL_EXSTYLE, GetWindowLongPtrW, HWND_TOPMOST, MA_NOACTIVATE, PostMessageW, SWP_FRAMECHANGED, SWP_NOACTIVATE,
  SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, WM_ACTIVATE, WM_APP, WM_DISPLAYCHANGE,
  WM_DPICHANGED, WM_MOUSEACTIVATE, WM_WINDOWPOSCHANGED, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

/// Bar thickness in logical pixels (the `barHeight` setting).
static BAR_HEIGHT: AtomicU32 = AtomicU32::new(40);

pub fn set_height(logical: f64) {
  BAR_HEIGHT.store(logical.round().clamp(1.0, 400.0) as u32, Ordering::SeqCst);
}

const WM_APPBAR_CALLBACK: u32 = WM_APP + 0x101;
const WM_REDOCK: u32 = WM_APP + 0x102;
const WM_REREGISTER: u32 = WM_APP + 0x103;
const SUBCLASS_ID: usize = 0xC40C;

static BAR: AtomicIsize = AtomicIsize::new(0);
static REGISTERED: AtomicBool = AtomicBool::new(false);
static DOCKING: AtomicBool = AtomicBool::new(false);

fn abd(h: HWND) -> APPBARDATA {
  APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: h, ..Default::default() }
}

/// Makes `h` a tool window (no taskbar button, not in Alt+Tab) that never takes activation.
pub fn make_tool_window(h: HWND, no_activate: bool) {
  unsafe {
    let mut ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
    ex = (ex | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
    if no_activate {
      ex |= WS_EX_NOACTIVATE.0 as isize;
    }
    SetWindowLongPtrW(h, GWL_EXSTYLE, ex);
    let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED);
  }
}

/// Registers and docks the bar. UI thread.
pub fn init(h: HWND) -> Result<(), String> {
  BAR.store(h.0 as isize, Ordering::SeqCst);
  make_tool_window(h, true);
  unsafe {
    if !SetWindowSubclass(h, Some(subclass_proc), SUBCLASS_ID, 0).as_bool() {
      return Err("SetWindowSubclass failed".into());
    }
    let mut data = abd(h);
    data.uCallbackMessage = WM_APPBAR_CALLBACK;
    if SHAppBarMessage(ABM_NEW, &mut data) == 0 {
      return Err("SHAppBarMessage(ABM_NEW) failed".into());
    }
  }
  REGISTERED.store(true, Ordering::SeqCst);
  dock(h);
  Ok(())
}

/// Unregisters the AppBar (ABM_REMOVE). Safe from any thread and idempotent: used on normal
/// exit, Ctrl+C and panic.
pub fn remove() {
  if REGISTERED.swap(false, Ordering::SeqCst) {
    let h = HWND(BAR.load(Ordering::SeqCst) as *mut _);
    let mut data = abd(h);
    unsafe {
      SHAppBarMessage(ABM_REMOVE, &mut data);
    }
    eprintln!("[appbar] removed");
  }
}

/// Asks the bar to re-dock (any thread).
pub fn request_redock() {
  post(WM_REDOCK);
}

/// Asks the bar to register again (any thread): explorer restarted and forgot the AppBar.
pub fn request_reregister() {
  post(WM_REREGISTER);
}

/// Puts the bar back on top of the topmost windows (any thread).
pub fn request_zorder() {
  let h = HWND(BAR.load(Ordering::SeqCst) as *mut _);
  if !h.is_invalid() {
    unsafe {
      let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
  }
}

fn post(msg: u32) {
  let h = HWND(BAR.load(Ordering::SeqCst) as *mut _);
  if !h.is_invalid() {
    unsafe {
      let _ = PostMessageW(Some(h), msg, WPARAM(0), LPARAM(0));
    }
  }
}

/// Physical bar thickness and monitor rect of the primary monitor.
fn primary() -> (windows::Win32::Foundation::RECT, i32) {
  unsafe {
    let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(mon, &mut mi);
    let (mut dx, mut dy) = (96u32, 96u32);
    if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_err() {
      dy = 96;
    }
    (mi.rcMonitor, (BAR_HEIGHT.load(Ordering::SeqCst) as f64 * dy as f64 / 96.0).round() as i32)
  }
}

/// Reserves the top strip of the primary monitor and moves the bar into it. UI thread.
fn dock(h: HWND) {
  if DOCKING.swap(true, Ordering::SeqCst) {
    return;
  }
  let (m, t) = primary();
  let mut rc = windows::Win32::Foundation::RECT { bottom: m.top + t, ..m };
  if REGISTERED.load(Ordering::SeqCst) {
    let mut data = abd(h);
    data.uEdge = ABE_TOP;
    data.rc = rc;
    unsafe {
      SHAppBarMessage(ABM_QUERYPOS, &mut data);
      data.rc.bottom = data.rc.top + t;
      SHAppBarMessage(ABM_SETPOS, &mut data);
    }
    rc = data.rc;
  }
  unsafe {
    let _ = SetWindowPos(
      h,
      Some(HWND_TOPMOST),
      rc.left,
      rc.top,
      rc.right - rc.left,
      rc.bottom - rc.top,
      SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
  }
  DOCKING.store(false, Ordering::SeqCst);
}

unsafe extern "system" fn subclass_proc(
  h: HWND,
  msg: u32,
  wparam: WPARAM,
  lparam: LPARAM,
  _id: usize,
  _data: usize,
) -> LRESULT {
  unsafe {
    match msg {
      WM_APPBAR_CALLBACK => {
        match wparam.0 as u32 {
          ABN_POSCHANGED => dock(h),
          ABN_FULLSCREENAPP => {
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
          }
          _ => {}
        }
        return LRESULT(0);
      }
      // Clicking the bar must not steal activation from the app the user is working in.
      WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
      WM_ACTIVATE => {
        let mut data = abd(h);
        SHAppBarMessage(ABM_ACTIVATE, &mut data);
      }
      WM_WINDOWPOSCHANGED => {
        let r = DefSubclassProc(h, msg, wparam, lparam);
        if REGISTERED.load(Ordering::SeqCst) {
          let mut data = abd(h);
          SHAppBarMessage(ABM_WINDOWPOSCHANGED, &mut data);
        }
        return r;
      }
      WM_DISPLAYCHANGE | WM_DPICHANGED => {
        // Let winit process the change first (it resizes on DPI change), then re-dock.
        let r = DefSubclassProc(h, msg, wparam, lparam);
        let _ = PostMessageW(Some(h), WM_REDOCK, WPARAM(0), LPARAM(0));
        return r;
      }
      WM_REDOCK => {
        dock(h);
        return LRESULT(0);
      }
      WM_REREGISTER => {
        if REGISTERED.swap(false, Ordering::SeqCst) {
          let mut data = abd(h);
          SHAppBarMessage(ABM_REMOVE, &mut data);
          data.uCallbackMessage = WM_APPBAR_CALLBACK;
          if SHAppBarMessage(ABM_NEW, &mut data) != 0 {
            REGISTERED.store(true, Ordering::SeqCst);
          }
          dock(h);
        }
        return LRESULT(0);
      }
      _ => {}
    }
    DefSubclassProc(h, msg, wparam, lparam)
  }
}
