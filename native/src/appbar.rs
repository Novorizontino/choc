//! Registers the bar windows as shell AppBars: one bar per wanted monitor, each docked to the
//! edge chosen in the settings, so the work area shrinks and maximized windows stop next to it.
//! Ported from src-tauri/src/appbar.rs.
//!
//! With `barAutoHide` the bars are not registered (they reserve no space) and only sit at their
//! docked rect, always on top; autohide.rs slides them in and out. ABM_SETAUTOHIDEBAREX is not
//! used: the shell allows one autohide AppBar per edge and monitor, and the native taskbar Choc
//! hides is itself an autohide AppBar on the bottom edge, so registering there would fail.
//!
//! Every bar window lives on the UI thread. No lock is held across SHAppBarMessage: the shell
//! may send ABN_POSCHANGED re-entrantly while we wait for it.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};

use choc_core::settings::{self, EDGE_BOTTOM, EDGE_LEFT, EDGE_RIGHT};
use choc_core::{hwnd, hwnd_val};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
  EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO,
  MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{
  ABM_ACTIVATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_WINDOWPOSCHANGED, ABN_FULLSCREENAPP, ABN_POSCHANGED,
  APPBARDATA, DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
  GWL_EXSTYLE, GetWindowLongPtrW, GetWindowRect, HWND_BOTTOM, HWND_TOPMOST, MA_NOACTIVATE, MONITORINFOF_PRIMARY,
  PostMessageW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowLongPtrW,
  SetWindowPos, WM_ACTIVATE, WM_APP, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_MOUSEACTIVATE, WM_WINDOWPOSCHANGED,
  WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::BOOL;

const WM_APPBAR_CALLBACK: u32 = WM_APP + 0x101;
const WM_REDOCK: u32 = WM_APP + 0x102;
const WM_REREGISTER: u32 = WM_APP + 0x103;
const WM_ZORDER: u32 = WM_APP + 0x104;
const SUBCLASS_ID: usize = 0xC40C;
const NO_EDGE: u32 = u32::MAX;

struct Bar {
  hwnd: isize,
  /// Device name of the monitor the bar belongs to.
  device: String,
  /// Registered with the shell (ABM_NEW sent, ABM_REMOVE not yet).
  registered: bool,
  docking: bool,
  /// Edge it was last docked to (NO_EDGE before the first dock).
  edge: u32,
  /// Auto-hide: currently slid in (keeps it above a fullscreen app while revealed).
  revealed: bool,
}

/// HWNDs currently registered with the shell, kept outside the `BARS` lock so `remove` works
/// from a panic hook even when the panicking thread holds that lock.
static REGISTERED: [AtomicIsize; 16] = [const { AtomicIsize::new(0) }; 16];

static BARS: LazyLock<Mutex<Vec<Bar>>> = LazyLock::new(|| Mutex::new(Vec::new()));

fn bars() -> MutexGuard<'static, Vec<Bar>> {
  BARS.lock().unwrap_or_else(|e| e.into_inner())
}

fn abd(h: HWND) -> APPBARDATA {
  APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: h, ..Default::default() }
}

// --- Monitors ---------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Monitor {
  pub handle: isize,
  pub device: String,
  pub primary: bool,
}

unsafe extern "system" fn enum_monitor(mon: HMONITOR, _dc: HDC, _rc: *mut RECT, data: LPARAM) -> BOOL {
  let list = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
  let mut mi = MONITORINFOEXW::default();
  mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
  if unsafe { GetMonitorInfoW(mon, &mut mi as *mut _ as *mut MONITORINFO) }.as_bool() {
    list.push(Monitor {
      handle: mon.0 as isize,
      device: choc_core::from_wide(&mi.szDevice),
      primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    });
  }
  BOOL(1)
}

/// Every active monitor.
pub fn monitors() -> Vec<Monitor> {
  let mut list: Vec<Monitor> = Vec::new();
  unsafe {
    let _ = EnumDisplayMonitors(None, None, Some(enum_monitor), LPARAM(&mut list as *mut _ as isize));
  }
  list
}

/// (monitor rect, work area) of a monitor.
fn monitor_rect(mon: HMONITOR) -> Option<(RECT, RECT)> {
  let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
  unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool().then_some((mi.rcMonitor, mi.rcWork))
}

fn bar_monitor(device: &str) -> Option<HMONITOR> {
  monitors().into_iter().find(|m| m.device == device).map(|m| HMONITOR(m.handle as *mut _))
}

/// Physical bar thickness on a monitor.
fn thickness(mon: HMONITOR) -> i32 {
  let (mut dx, mut dy) = (96u32, 96u32);
  if unsafe { GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_err() {
    dy = 96;
  }
  (settings::bar_height() * dy as f64 / 96.0).round() as i32
}

/// The strip of `m` along `edge`, `t` px thick.
fn edge_rect(m: RECT, edge: u32, t: i32) -> RECT {
  match edge {
    EDGE_BOTTOM => RECT { top: m.bottom - t, ..m },
    EDGE_LEFT => RECT { right: m.left + t, ..m },
    EDGE_RIGHT => RECT { left: m.right - t, ..m },
    _ => RECT { bottom: m.top + t, ..m },
  }
}

/// Where a new bar for `device` would sit (physical px), to place its window before the first
/// dock.
pub fn initial_rect(device: &str) -> Option<RECT> {
  let mon = bar_monitor(device)?;
  let (m, _) = monitor_rect(mon)?;
  Some(edge_rect(m, settings::bar_edge(), thickness(mon)))
}

// --- Registration and docking -----------------------------------------------------------------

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

/// Starts managing a bar window of the monitor `device`: tool window, window procedure hook,
/// registration and first dock. UI thread.
pub fn attach(h: HWND, device: &str) -> Result<(), String> {
  make_tool_window(h, true);
  unsafe {
    if !SetWindowSubclass(h, Some(subclass_proc), SUBCLASS_ID, 0).as_bool() {
      return Err("SetWindowSubclass failed".into());
    }
  }
  bars().push(Bar {
    hwnd: hwnd_val(h),
    device: device.to_string(),
    registered: false,
    docking: false,
    edge: NO_EDGE,
    revealed: true,
  });
  dock(h);
  Ok(())
}

/// Stops managing a bar window (it is going away): gives its strip back. UI thread.
pub fn detach(h: HWND) {
  let registered = {
    let mut list = bars();
    let Some(i) = list.iter().position(|b| b.hwnd == hwnd_val(h)) else { return };
    list.remove(i).registered
  };
  if registered {
    unregister(h);
  }
  unsafe {
    let _ = RemoveWindowSubclass(h, Some(subclass_proc), SUBCLASS_ID);
  }
}

fn register(h: HWND) -> bool {
  let mut data = abd(h);
  data.uCallbackMessage = WM_APPBAR_CALLBACK;
  let ok = unsafe { SHAppBarMessage(ABM_NEW, &mut data) != 0 };
  if ok {
    let v = hwnd_val(h);
    if !REGISTERED.iter().any(|s| s.load(Ordering::SeqCst) == v) {
      let _ = REGISTERED.iter().find(|s| s.compare_exchange(0, v, Ordering::SeqCst, Ordering::SeqCst).is_ok());
    }
  }
  ok
}

fn unregister(h: HWND) {
  let v = hwnd_val(h);
  for s in &REGISTERED {
    let _ = s.compare_exchange(v, 0, Ordering::SeqCst, Ordering::SeqCst);
  }
  let mut data = abd(h);
  unsafe {
    SHAppBarMessage(ABM_REMOVE, &mut data);
  }
}

fn set_registered(h: HWND, value: bool) {
  if let Some(b) = bars().iter_mut().find(|b| b.hwnd == hwnd_val(h)) {
    b.registered = value;
  }
}

/// Docks one bar to the configured edge of its monitor: reserves the strip (unless auto-hide)
/// and moves the window into it. UI thread.
fn dock(h: HWND) {
  let (device, mut registered, last_edge) = {
    let mut list = bars();
    let Some(b) = list.iter_mut().find(|b| b.hwnd == hwnd_val(h)) else { return };
    if b.docking {
      return;
    }
    b.docking = true;
    (b.device.clone(), b.registered, b.edge)
  };
  let finish = |edge: u32| {
    if let Some(b) = bars().iter_mut().find(|b| b.hwnd == hwnd_val(h)) {
      b.docking = false;
      b.edge = edge;
    }
  };
  let Some(mon) = bar_monitor(&device) else {
    finish(last_edge);
    return;
  };
  let Some((mrect, _)) = monitor_rect(mon) else {
    finish(last_edge);
    return;
  };
  let edge = settings::bar_edge();
  let t = thickness(mon);
  let mut rc = edge_rect(mrect, edge, t);
  if settings::bar_auto_hide() {
    if registered {
      set_registered(h, false);
      unregister(h);
    }
  } else {
    // Moving to another edge: start a fresh registration so the shell drops the old strip
    // (ABM_SETPOS alone sometimes leaves the previous edge reserved).
    if registered && last_edge != NO_EDGE && last_edge != edge {
      set_registered(h, false);
      unregister(h);
      registered = false;
    }
    if !registered {
      if register(h) {
        set_registered(h, true);
      } else {
        eprintln!("[appbar] SHAppBarMessage(ABM_NEW) failed");
      }
    }
    let mut data = abd(h);
    data.uEdge = edge;
    data.rc = rc;
    unsafe {
      SHAppBarMessage(ABM_QUERYPOS, &mut data);
      match edge {
        EDGE_BOTTOM => data.rc.top = data.rc.bottom - t,
        EDGE_LEFT => data.rc.right = data.rc.left + t,
        EDGE_RIGHT => data.rc.left = data.rc.right - t,
        _ => data.rc.bottom = data.rc.top + t,
      }
      SHAppBarMessage(ABM_SETPOS, &mut data);
    }
    rc = data.rc;
  }
  unsafe {
    let _ = SetWindowPos(
      h,
      Some(z_order(h)),
      rc.left,
      rc.top,
      rc.right - rc.left,
      rc.bottom - rc.top,
      SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
  }
  finish(edge);
  // The window may have moved to a monitor with another DPI: icons are sized per scale.
  crate::layout::rescale_soon();
}

/// Re-docks every bar. UI thread.
pub fn dock_all() {
  let hs: Vec<isize> = bars().iter().map(|b| b.hwnd).collect();
  for h in hs {
    dock(hwnd(h));
  }
}

// --- Fullscreen z-order -----------------------------------------------------------------------

/// The monitor covered by the foreground window when it is fullscreen (a game or video; not
/// Choc, not the desktop). ABN_FULLSCREENAPP alone misses apps that were already fullscreen
/// when the bar (re)started, and does not say which monitor.
fn fullscreen_monitor() -> Option<isize> {
  use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow};
  unsafe {
    let fg = GetForegroundWindow();
    if fg.is_invalid() || choc_core::windows_list::is_own_window(fg) {
      return None;
    }
    let mut class = [0u16; 64];
    let n = GetClassNameW(fg, &mut class) as usize;
    let class = String::from_utf16_lossy(&class[..n]);
    if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
      return None;
    }
    let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONULL);
    if mon.is_invalid() {
      return None;
    }
    let (m, _) = monitor_rect(mon)?;
    let mut wr = RECT::default();
    GetWindowRect(fg, &mut wr).ok()?;
    (wr.left <= m.left && wr.top <= m.top && wr.right >= m.right && wr.bottom >= m.bottom).then_some(mon.0 as isize)
  }
}

/// Behind everything while a fullscreen app covers this bar's monitor (unless auto-hide slid it
/// in on purpose), topmost otherwise.
fn z_order(h: HWND) -> HWND {
  let revealed = bars().iter().find(|b| b.hwnd == hwnd_val(h)).is_none_or(|b| b.revealed);
  let mon = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
  let covered = fullscreen_monitor() == Some(mon.0 as isize);
  if covered && !(revealed && settings::bar_auto_hide()) { HWND_BOTTOM } else { HWND_TOPMOST }
}

/// Auto-hide: records whether a bar is slid in and re-evaluates its z-order. UI thread.
pub fn set_revealed(h: HWND, revealed: bool) {
  {
    let mut list = bars();
    let Some(b) = list.iter_mut().find(|b| b.hwnd == hwnd_val(h)) else { return };
    b.revealed = revealed;
  }
  unsafe {
    let _ = SetWindowPos(h, Some(z_order(h)), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
  }
}

// --- Thread-safe requests ---------------------------------------------------------------------

fn post_all(msg: u32) {
  let hwnds: Vec<isize> = bars().iter().map(|b| b.hwnd).collect();
  for h in hwnds {
    unsafe {
      let _ = PostMessageW(Some(hwnd(h)), msg, WPARAM(0), LPARAM(0));
    }
  }
}

/// Re-evaluates whether each bar must step behind a fullscreen app (any thread). Called on
/// every foreground change.
pub fn request_zorder() {
  post_all(WM_ZORDER);
}

/// Re-docks every bar (any thread).
pub fn request_redock() {
  post_all(WM_REDOCK);
}

/// Re-registers the AppBars (any thread): explorer restarted and forgot them.
pub fn request_reregister() {
  post_all(WM_REREGISTER);
}

/// Unregisters every AppBar so the work area is given back. Safe from any thread, idempotent,
/// never blocks (it may run from the panic hook while the list is locked).
pub fn remove() {
  let mut any = false;
  for slot in &REGISTERED {
    let h = slot.swap(0, Ordering::SeqCst);
    if h != 0 {
      unregister(hwnd(h));
      any = true;
    }
  }
  if any {
    eprintln!("[appbar] removed");
  }
}

// --- Queries (UI thread) ----------------------------------------------------------------------

/// HWNDs and monitor device names of every bar.
pub fn list() -> Vec<(isize, String)> {
  bars().iter().map(|b| (b.hwnd, b.device.clone())).collect()
}

/// Where a bar is, in physical screen px.
#[derive(Clone, Copy, Debug)]
pub struct BarGeom {
  pub edge: u32,
  /// The bar window.
  pub bar: RECT,
  /// Its monitor.
  pub monitor: RECT,
  pub scale: f64,
}

pub fn geom(h: HWND) -> Option<BarGeom> {
  unsafe {
    let mut bar = RECT::default();
    GetWindowRect(h, &mut bar).ok()?;
    let (monitor, _) = monitor_rect(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST))?;
    let dpi = GetDpiForWindow(h);
    let scale = if dpi == 0 { 1.0 } else { dpi as f64 / 96.0 };
    Some(BarGeom { edge: settings::bar_edge(), bar, monitor, scale })
  }
}

// --- Window procedure -------------------------------------------------------------------------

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
          // Sent to every AppBar whatever the monitor: decide from the foreground window.
          ABN_FULLSCREENAPP => {
            let _ = SetWindowPos(h, Some(z_order(h)), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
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
        if bars().iter().any(|b| b.hwnd == hwnd_val(h) && b.registered) {
          let mut data = abd(h);
          SHAppBarMessage(ABM_WINDOWPOSCHANGED, &mut data);
        }
        return r;
      }
      WM_DISPLAYCHANGE | WM_DPICHANGED => {
        // Let winit process the change first (it resizes on DPI change and tells Slint the new
        // scale), then re-dock.
        let r = DefSubclassProc(h, msg, wparam, lparam);
        let _ = PostMessageW(Some(h), WM_REDOCK, WPARAM(0), LPARAM(0));
        if msg == WM_DISPLAYCHANGE {
          // Monitors may have come or gone: add / drop bars.
          crate::layout::display_changed();
        }
        return r;
      }
      WM_REREGISTER => {
        // Explorer restarted and forgot us: register again, then re-dock.
        let was = {
          let mut list = bars();
          list.iter_mut().find(|b| b.hwnd == hwnd_val(h)).map(|b| std::mem::replace(&mut b.registered, false))
        };
        if was == Some(true) {
          unregister(h);
          if register(h) {
            set_registered(h, true);
          }
          dock(h);
        }
        return LRESULT(0);
      }
      WM_REDOCK => {
        dock(h);
        return LRESULT(0);
      }
      WM_ZORDER => {
        let _ = SetWindowPos(h, Some(z_order(h)), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        return LRESULT(0);
      }
      _ => {}
    }
    DefSubclassProc(h, msg, wparam, lparam)
  }
}
