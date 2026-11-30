//! Registers the bar windows as shell AppBars: the main `bar` on the primary monitor and, with
//! `barAllMonitors`, one secondary bar (`bar-1`, `bar-2`, ...) per other monitor, each docked to
//! the edge chosen in the settings, so the work area shrinks and maximized windows stop next to it.
//!
//! With `barAutoHide` the bars are not registered (they reserve no space) and only sit at their
//! docked rect, always on top; autohide.rs slides them in and out. ABM_SETAUTOHIDEBAREX is not
//! used: the shell allows one autohide AppBar per edge and monitor, and the native taskbar Choc
//! hides is itself an autohide AppBar on the bottom edge, so registering there would fail.
//!
//! Every bar window lives on Tauri's main thread. No lock is held across SHAppBarMessage: the
//! shell may send us ABN_POSCHANGED re-entrantly while we wait for it.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};

use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
  EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
  MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MONITORINFOEXW, MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{
  ABM_ACTIVATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_WINDOWPOSCHANGED, ABN_FULLSCREENAPP,
  ABN_POSCHANGED, APPBARDATA, DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
  GWL_EXSTYLE, GetCursorPos, GetWindowLongPtrW, GetWindowRect, HWND_BOTTOM, HWND_TOPMOST, MA_NOACTIVATE,
  MONITORINFOF_PRIMARY, PostMessageW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowLongPtrW,
  SetWindowPos, WM_ACTIVATE, WM_APP, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_MOUSEACTIVATE, WM_WINDOWPOSCHANGED,
  WS_EX_NOACTIVATE,
};
use windows::core::BOOL;

use crate::settings::{EDGE_BOTTOM, EDGE_LEFT, EDGE_RIGHT};
use crate::{hwnd, hwnd_val};

const WM_APPBAR_CALLBACK: u32 = WM_APP + 0x101;
const WM_REDOCK: u32 = WM_APP + 0x102;
const WM_REREGISTER: u32 = WM_APP + 0x103;
const WM_ZORDER: u32 = WM_APP + 0x104;
const SUBCLASS_ID: usize = 0xC40C;
const NO_EDGE: u32 = u32::MAX;

pub const MAIN_LABEL: &str = "bar";
const SECONDARY_URL: &str = "index.html?view=bar&secondary=1";

struct Bar {
  label: String,
  hwnd: isize,
  /// Device name of the monitor (secondary bars). Empty for the main bar: primary monitor.
  device: String,
  /// Registered with the shell (ABM_NEW sent, ABM_REMOVE not yet).
  registered: bool,
  docking: bool,
  /// Edge it was last docked to (NO_EDGE before the first dock).
  edge: u32,
  /// Auto-hide: currently slid in (keeps it above a fullscreen app while revealed).
  revealed: bool,
}

static BARS: LazyLock<Mutex<Vec<Bar>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static MAIN: AtomicIsize = AtomicIsize::new(0);

fn bars() -> MutexGuard<'static, Vec<Bar>> {
  BARS.lock().unwrap_or_else(|e| e.into_inner())
}

/// HWND of the main bar (0 before setup).
pub fn bar_hwnd() -> isize {
  MAIN.load(Ordering::SeqCst)
}

/// `bar-1`, `bar-2`, ...
pub fn is_secondary_label(label: &str) -> bool {
  label.strip_prefix("bar-").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

pub fn is_bar_label(label: &str) -> bool {
  label == MAIN_LABEL || is_secondary_label(label)
}

fn abd(h: HWND) -> APPBARDATA {
  APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: h, ..Default::default() }
}

// --- Monitors ---------------------------------------------------------------------------------

#[derive(Clone)]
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
      device: crate::from_wide(&mi.szDevice),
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

fn monitor_rect(mon: HMONITOR) -> Option<(RECT, RECT)> {
  let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
  unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool().then_some((mi.rcMonitor, mi.rcWork))
}

/// The monitor a bar belongs to: primary for the main bar, by device name otherwise.
fn bar_monitor(device: &str) -> Option<HMONITOR> {
  if device.is_empty() {
    return Some(unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) });
  }
  monitors().into_iter().find(|m| m.device == device).map(|m| HMONITOR(m.handle as *mut _))
}

/// Physical bar thickness on a monitor.
fn thickness(mon: HMONITOR) -> i32 {
  let (mut dx, mut dy) = (96u32, 96u32);
  if unsafe { GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_err() {
    dy = 96;
  }
  (crate::settings::bar_height() * dy as f64 / 96.0).round() as i32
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

pub fn is_vertical(edge: u32) -> bool {
  edge == EDGE_LEFT || edge == EDGE_RIGHT
}

// --- Main-bar setup and docking ---------------------------------------------------------------

/// Makes a bar window non-activating and hooks its window procedure. Main thread.
fn attach(h: HWND) -> Result<(), String> {
  unsafe {
    // Clicking the bar must not steal activation from the app the user is working in.
    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
    SetWindowLongPtrW(h, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE.0 as isize);
    if !SetWindowSubclass(h, Some(subclass_proc), SUBCLASS_ID, 0).as_bool() {
      return Err("SetWindowSubclass failed".into());
    }
  }
  Ok(())
}

/// Must run on the thread that owns the bar window (Tauri's main thread, i.e. in setup).
pub fn init(bar: isize) -> Result<(), Box<dyn std::error::Error>> {
  MAIN.store(bar, Ordering::SeqCst);
  attach(hwnd(bar))?;
  bars().push(Bar {
    label: MAIN_LABEL.into(),
    hwnd: bar,
    device: String::new(),
    registered: false,
    docking: false,
    edge: NO_EDGE,
    revealed: true,
  });
  dock(hwnd(bar));
  if crate::settings::bar_all_monitors() {
    request_sync();
  }
  Ok(())
}

fn register(h: HWND) -> bool {
  let mut data = abd(h);
  data.uCallbackMessage = WM_APPBAR_CALLBACK;
  unsafe { SHAppBarMessage(ABM_NEW, &mut data) != 0 }
}

fn unregister(h: HWND) {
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
/// and moves the window into it. Main thread.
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
  let edge = crate::settings::bar_edge();
  let t = thickness(mon);
  let mut rc = edge_rect(mrect, edge, t);
  if crate::settings::bar_auto_hide() {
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
        log::warn!("SHAppBarMessage(ABM_NEW) failed");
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
  crate::backdrop::refresh_soon();
}

// --- Secondary bars ---------------------------------------------------------------------------

/// Creates or destroys secondary bars so there is one per non-primary monitor while
/// `barAllMonitors` is on, none otherwise. Main thread (via `request_sync`).
fn sync(app: &AppHandle) {
  let wanted: Vec<Monitor> = if crate::settings::bar_all_monitors() {
    monitors().into_iter().filter(|m| !m.primary).collect()
  } else {
    Vec::new()
  };
  let doomed: Vec<(String, isize, bool)> = {
    let mut list = bars();
    let (gone, keep): (Vec<Bar>, Vec<Bar>) = list
      .drain(..)
      .partition(|b| b.label != MAIN_LABEL && !wanted.iter().any(|m| m.device == b.device));
    *list = keep;
    gone.into_iter().map(|b| (b.label, b.hwnd, b.registered)).collect()
  };
  for (label, h, registered) in doomed {
    if registered {
      unregister(hwnd(h));
    }
    unsafe {
      let _ = RemoveWindowSubclass(hwnd(h), Some(subclass_proc), SUBCLASS_ID);
    }
    if let Some(w) = app.get_webview_window(&label)
      && let Err(e) = w.destroy()
    {
      log::warn!("destroying {label} failed: {e}");
    }
  }
  for m in wanted {
    if bars().iter().any(|b| b.device == m.device)
      || PENDING.lock().unwrap_or_else(|e| e.into_inner()).contains(&m.device)
    {
      continue;
    }
    let label = (1..)
      .map(|n| format!("bar-{n}"))
      .find(|l| !bars().iter().any(|b| &b.label == l) && app.get_webview_window(l).is_none())
      .unwrap_or_default();
    // Reserve the label/device now so a second sync doesn't create a duplicate meanwhile.
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).push(m.device.clone());
    let app = app.clone();
    // Building a webview window from the main thread (inside run_on_main_thread or an event
    // handler) deadlocks on Windows: WebView2 creation waits for messages that thread should
    // pump (wry#583). Build on a worker thread; Tauri hands the creation to the event loop.
    std::thread::spawn(move || {
      if let Err(e) = create_secondary(&app, &label, &m) {
        log::warn!("creating {label} on {} failed: {e}", m.device);
      }
      PENDING.lock().unwrap_or_else(|e| e.into_inner()).retain(|d| d != &m.device);
    });
  }
  crate::backdrop::update_targets(app);
}

/// Monitors whose secondary bar is being created on a worker thread.
static PENDING: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(Vec::new()));

fn create_secondary(app: &AppHandle, label: &str, m: &Monitor) -> Result<(), String> {
  let w = WebviewWindowBuilder::new(app, label, WebviewUrl::App(SECONDARY_URL.into()))
    .title("Choc")
    .decorations(false)
    .transparent(true)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .focused(false)
    .focusable(false)
    .visible(false)
    .inner_size(400.0, crate::settings::bar_height())
    .additional_browser_args(crate::lazy::BROWSER_ARGS)
    .build()
    .map_err(|e| e.to_string())?;
  w.on_window_event(|e| {
    if let WindowEvent::CloseRequested { api, .. } = e {
      api.prevent_close();
    }
  });
  if let Err(e) = w.set_effects(crate::settings::material_effects(&crate::settings::current().material)) {
    log::warn!("set_effects on {label} failed: {e}");
  }
  let h = hwnd_val(HWND(w.hwnd().map_err(|e| e.to_string())?.0));
  // The subclass must be installed from the window's own (main) thread.
  let label = label.to_string();
  let device = m.device.clone();
  app
    .run_on_main_thread(move || {
      if let Err(e) = finish_secondary(&w, &label, hwnd(h), device) {
        log::warn!("docking {label} failed: {e}");
      }
    })
    .map_err(|e| e.to_string())
}

/// Main thread: subclass, register and dock a freshly built secondary bar.
fn finish_secondary(w: &WebviewWindow, label: &str, h: HWND, device: String) -> Result<(), String> {
  attach(h)?;
  bars().push(Bar {
    label: label.into(),
    hwnd: hwnd_val(h),
    device,
    registered: false,
    docking: false,
    edge: NO_EDGE,
    revealed: true,
  });
  // dock() shows the window: the capture affinity must be right before that.
  crate::settings::sync_affinity(w);
  dock(h);
  crate::autohide::announce(label);
  Ok(())
}

// --- Fullscreen z-order -----------------------------------------------------------------------

/// The monitor covered by the foreground window when it is fullscreen (a game or video; not
/// Choc, not the desktop). ABN_FULLSCREENAPP alone misses apps that were already fullscreen
/// when the bar (re)started, and does not say which monitor.
pub fn fullscreen_monitor() -> Option<isize> {
  use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow};
  unsafe {
    let fg = GetForegroundWindow();
    if fg.is_invalid() || crate::windows_list::is_own_window(fg) {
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
  if covered && !(revealed && crate::settings::bar_auto_hide()) { HWND_BOTTOM } else { HWND_TOPMOST }
}

/// Auto-hide: records whether a bar is slid in and re-evaluates its z-order. Any thread.
pub fn set_revealed(label: &str, revealed: bool) {
  let h = {
    let mut list = bars();
    let Some(b) = list.iter_mut().find(|b| b.label == label) else { return };
    b.revealed = revealed;
    b.hwnd
  };
  unsafe {
    let _ = PostMessageW(Some(hwnd(h)), WM_ZORDER, WPARAM(0), LPARAM(0));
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

/// Re-evaluates whether each bar must step behind a fullscreen app. Called on every foreground
/// change.
pub fn request_zorder() {
  post_all(WM_ZORDER);
}

/// Re-docks every bar (bar height, position or auto-hide changed).
pub fn request_redock() {
  post_all(WM_REDOCK);
}

/// Re-registers the AppBars (after an explorer restart).
pub fn request_reregister() {
  post_all(WM_REREGISTER);
}

/// Creates / destroys the secondary bars to match the setting and the monitors.
pub fn request_sync() {
  if let Some(app) = crate::app() {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || sync(&handle));
  }
}

/// Unregisters every AppBar so the work area is given back. Idempotent; never blocks (may run
/// from the panic hook while the list is locked).
pub fn remove() {
  let hwnds: Vec<isize> = match BARS.try_lock() {
    Ok(mut list) => list.iter_mut().filter_map(|b| std::mem::replace(&mut b.registered, false).then_some(b.hwnd)).collect(),
    Err(_) => vec![bar_hwnd()],
  };
  for h in hwnds.into_iter().filter(|&h| h != 0) {
    unregister(hwnd(h));
  }
}

// --- Queries for popups and auto-hide (any thread) --------------------------------------------

/// Labels and HWNDs of every bar.
pub fn list() -> Vec<(String, isize)> {
  bars().iter().map(|b| (b.label.clone(), b.hwnd)).collect()
}

/// The bar on the monitor under the mouse pointer, else the main bar.
pub fn bar_at_cursor() -> String {
  let mut pt = POINT::default();
  unsafe {
    if GetCursorPos(&mut pt).is_err() {
      return MAIN_LABEL.into();
    }
    let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
    bars()
      .iter()
      .find(|b| MonitorFromWindow(hwnd(b.hwnd), MONITOR_DEFAULTTONEAREST) == mon)
      .map(|b| b.label.clone())
      .unwrap_or_else(|| MAIN_LABEL.into())
  }
}

/// The bar a command came from: the invoking window when it is a bar, else the bar under the
/// mouse pointer (hotkeys, popups).
pub fn bar_for_window(w: &WebviewWindow) -> String {
  let label = w.label();
  if is_bar_label(label) && bars().iter().any(|b| b.label == label) { label.to_string() } else { bar_at_cursor() }
}

/// Where a bar is, in physical screen px.
#[derive(Clone, Copy, Debug)]
pub struct BarGeom {
  pub edge: u32,
  /// The bar window.
  pub bar: RECT,
  /// Its monitor.
  pub monitor: RECT,
  /// The monitor's work area minus the bar's strip (the bar may not reserve it: auto-hide).
  pub avail: RECT,
  pub scale: f64,
}

impl BarGeom {
  pub fn vertical(&self) -> bool {
    is_vertical(self.edge)
  }
}

pub fn geom(label: &str) -> Option<BarGeom> {
  let h = {
    let list = bars();
    list.iter().find(|b| b.label == label).or_else(|| list.iter().find(|b| b.label == MAIN_LABEL))?.hwnd
  };
  let h = hwnd(h);
  unsafe {
    let mut bar = RECT::default();
    GetWindowRect(h, &mut bar).ok()?;
    let (monitor, work) = monitor_rect(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST))?;
    let dpi = GetDpiForWindow(h);
    let scale = if dpi == 0 { 1.0 } else { dpi as f64 / 96.0 };
    let edge = crate::settings::bar_edge();
    let mut avail = work;
    match edge {
      EDGE_BOTTOM => avail.bottom = avail.bottom.min(bar.top),
      EDGE_LEFT => avail.left = avail.left.max(bar.right),
      EDGE_RIGHT => avail.right = avail.right.min(bar.left),
      _ => avail.top = avail.top.max(bar.bottom),
    }
    if avail.right <= avail.left || avail.bottom <= avail.top {
      avail = work;
    }
    Some(BarGeom { edge, bar, monitor, avail, scale })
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
        // Let tao process the change first (it resizes on DPI change), then re-dock.
        let r = DefSubclassProc(h, msg, wparam, lparam);
        let _ = PostMessageW(Some(h), WM_REDOCK, WPARAM(0), LPARAM(0));
        if msg == WM_DISPLAYCHANGE && hwnd_val(h) == bar_hwnd() {
          // Monitors may have come or gone: add / drop secondary bars.
          request_sync();
        }
        return r;
      }
      WM_REREGISTER => {
        // Explorer restarted and forgot us: register again, then re-dock.
        if bars().iter().any(|b| b.hwnd == hwnd_val(h) && b.registered) {
          register(h);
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
