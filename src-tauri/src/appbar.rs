//! Registers the `bar` window as a shell AppBar on the top edge of the primary monitor, so the
//! work area shrinks and maximized windows stop below it.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{
  ABE_TOP, ABM_ACTIVATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_WINDOWPOSCHANGED, ABN_FULLSCREENAPP,
  ABN_POSCHANGED, APPBARDATA, DefSubclassProc, SHAppBarMessage, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
  GWL_EXSTYLE, GetWindowLongPtrW, HWND_BOTTOM, HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
  SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, WM_ACTIVATE, WM_APP, WM_DISPLAYCHANGE, WM_DPICHANGED,
  WM_MOUSEACTIVATE, WM_WINDOWPOSCHANGED, PostMessageW, WS_EX_NOACTIVATE,
};

use crate::hwnd;

const WM_APPBAR_CALLBACK: u32 = WM_APP + 0x101;
const WM_REDOCK: u32 = WM_APP + 0x102;
const WM_REREGISTER: u32 = WM_APP + 0x103;
const WM_ZORDER: u32 = WM_APP + 0x104;
const SUBCLASS_ID: usize = 0xC40C;

static BAR: AtomicIsize = AtomicIsize::new(0);
static REGISTERED: AtomicBool = AtomicBool::new(false);
static DOCKING: AtomicBool = AtomicBool::new(false);

pub fn bar_hwnd() -> isize {
  BAR.load(Ordering::SeqCst)
}

fn abd(h: HWND) -> APPBARDATA {
  APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: h, ..Default::default() }
}

/// Must run on the thread that owns the bar window (Tauri's main thread, i.e. in setup).
pub fn init(bar: isize) -> Result<(), Box<dyn std::error::Error>> {
  BAR.store(bar, Ordering::SeqCst);
  let h = hwnd(bar);
  unsafe {
    // Clicking the bar must not steal activation from the app the user is working in.
    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
    SetWindowLongPtrW(h, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE.0 as isize);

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
  dock();
  Ok(())
}

/// Physical height of the bar on the primary monitor and that monitor's rect.
fn primary_metrics() -> (RECT, i32) {
  unsafe {
    let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(mon, &mut mi);
    let (mut dx, mut dy) = (96u32, 96u32);
    if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_err() {
      dy = 96;
    }
    let height = (crate::settings::bar_height() * dy as f64 / 96.0).round() as i32;
    (mi.rcMonitor, height)
  }
}

/// Reserves the top strip of the primary monitor and moves the bar into it.
pub fn dock() {
  let bar = bar_hwnd();
  if bar == 0 || !REGISTERED.load(Ordering::SeqCst) || DOCKING.swap(true, Ordering::SeqCst) {
    return;
  }
  let h = hwnd(bar);
  let (mon, height) = primary_metrics();
  unsafe {
    let mut data = abd(h);
    data.uEdge = ABE_TOP;
    data.rc = RECT { left: mon.left, top: mon.top, right: mon.right, bottom: mon.top + height };
    SHAppBarMessage(ABM_QUERYPOS, &mut data);
    data.rc.bottom = data.rc.top + height;
    SHAppBarMessage(ABM_SETPOS, &mut data);
    let rc = data.rc;
    let _ = SetWindowPos(
      h,
      Some(if foreground_is_fullscreen() { HWND_BOTTOM } else { HWND_TOPMOST }),
      rc.left,
      rc.top,
      rc.right - rc.left,
      rc.bottom - rc.top,
      SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
  }
  DOCKING.store(false, Ordering::SeqCst);
  crate::backdrop::refresh_soon();
}

/// True when the foreground window (not Choc, not the desktop) covers its whole monitor:
/// a fullscreen game or video. ABN_FULLSCREENAPP alone misses apps that were already
/// fullscreen when the bar (re)started.
fn foreground_is_fullscreen() -> bool {
  use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromWindow};
  use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow, GetWindowRect};
  unsafe {
    let fg = GetForegroundWindow();
    if fg.is_invalid() || fg.0 as isize == bar_hwnd() || crate::windows_list::is_own_window(fg) {
      return false;
    }
    let mut class = [0u16; 64];
    let n = GetClassNameW(fg, &mut class) as usize;
    let class = String::from_utf16_lossy(&class[..n]);
    if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
      return false;
    }
    let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONULL);
    if mon.is_invalid() {
      return false;
    }
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let mut wr = RECT::default();
    if !GetMonitorInfoW(mon, &mut mi).as_bool() || GetWindowRect(fg, &mut wr).is_err() {
      return false;
    }
    let m = mi.rcMonitor;
    wr.left <= m.left && wr.top <= m.top && wr.right >= m.right && wr.bottom >= m.bottom
  }
}

/// Thread-safe: re-evaluates whether the bar must step behind a fullscreen app.
/// Called on every foreground change.
pub fn request_zorder() {
  let bar = bar_hwnd();
  if bar != 0 {
    unsafe {
      let _ = PostMessageW(Some(hwnd(bar)), WM_ZORDER, WPARAM(0), LPARAM(0));
    }
  }
}

/// Thread-safe: asks the bar's thread to re-dock (after the bar height setting changed).
pub fn request_redock() {
  let bar = bar_hwnd();
  if bar != 0 {
    unsafe {
      let _ = PostMessageW(Some(hwnd(bar)), WM_REDOCK, WPARAM(0), LPARAM(0));
    }
  }
}

/// Thread-safe: asks the bar's thread to re-register the AppBar (after an explorer restart).
pub fn request_reregister() {
  let bar = bar_hwnd();
  if bar != 0 {
    unsafe {
      let _ = PostMessageW(Some(hwnd(bar)), WM_REREGISTER, WPARAM(0), LPARAM(0));
    }
  }
}

/// Unregisters the AppBar so the work area is given back. Idempotent.
pub fn remove() {
  if !REGISTERED.swap(false, Ordering::SeqCst) {
    return;
  }
  let mut data = abd(hwnd(bar_hwnd()));
  unsafe {
    SHAppBarMessage(ABM_REMOVE, &mut data);
  }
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
          ABN_POSCHANGED => dock(),
          ABN_FULLSCREENAPP => {
            // A fullscreen app opened (lparam != 0) or closed on our monitor.
            let after = if lparam.0 != 0 { HWND_BOTTOM } else { HWND_TOPMOST };
            let _ = SetWindowPos(h, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
          }
          _ => {}
        }
        return LRESULT(0);
      }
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
        // Let tao process the change first (it resizes on DPI change), then re-dock.
        let r = DefSubclassProc(h, msg, wparam, lparam);
        let _ = PostMessageW(Some(h), WM_REDOCK, WPARAM(0), LPARAM(0));
        return r;
      }
      WM_REREGISTER => {
        // Explorer restarted and forgot us: register again, then re-dock.
        if REGISTERED.load(Ordering::SeqCst) {
          let mut data = abd(h);
          data.uCallbackMessage = WM_APPBAR_CALLBACK;
          SHAppBarMessage(ABM_NEW, &mut data);
          dock();
        }
        return LRESULT(0);
      }
      WM_REDOCK => {
        dock();
        return LRESULT(0);
      }
      WM_ZORDER => {
        let after = if foreground_is_fullscreen() { HWND_BOTTOM } else { HWND_TOPMOST };
        let _ = SetWindowPos(h, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        return LRESULT(0);
      }
      _ => {}
    }
    DefSubclassProc(h, msg, wparam, lparam)
  }
}
