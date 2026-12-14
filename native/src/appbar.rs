//! Registers the bar windows as shell AppBars: one bar per wanted monitor, each docked to the
//! edge chosen in the settings, so the work area shrinks and maximized windows stop next to it.
//! Ported from src-tauri/src/appbar.rs.
//!
//! With `barAutoHide` the bars are not registered (they reserve no space) and only sit at their
//! docked rect, always on top; autohide.rs slides them in and out. ABM_SETAUTOHIDEBAREX is not
//! used: the shell allows one autohide AppBar per edge and monitor, and the native taskbar Choc
//! hides is itself an autohide AppBar on the bottom edge, so registering there would fail.
//!
//! Choc hides the native taskbar by making it an autohide AppBar (core/src/taskbar.rs). Apps
//! such as Chrome, Edge, Electron apps and Firefox ask the shell for an autohide AppBar on each
//! edge (ABM_GETAUTOHIDEBAREX) and, when they find one, leave a 1-2 px unpainted strip at that
//! edge of their maximized windows so the bar can be revealed. That strip sat right above a
//! bottom bar: black, and hit-tested by the app as its resize border. While Choc hides the
//! taskbar, explorer's autohide registration is dropped (`release_taskbar_autohide`), and given
//! back on exit (`remove`). Electron apps, finding no autohide AppBar, fall back to ABM_GETSTATE
//! plus the taskbar's edge; the tray host (core/src/tray.rs) answers other apps' ABM_GETSTATE
//! without ABS_AUTOHIDE while the taskbar is hidden.
//!
//! AppBar messages go through `choc_core::appbar_msg::send`, never `SHAppBarMessage`: in Choc's
//! packaged process shell32 sends ABM_QUERYPOS / ABM_SETPOS in a form explorer cannot read, and
//! the strip was never reserved (see that module).
//!
//! Every bar window lives on the UI thread. No lock is held across an AppBar message: the shell
//! may send ABN_POSCHANGED re-entrantly while we wait for it.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};

use choc_core::settings::{self, BarSpec, EDGE_BOTTOM, EDGE_LEFT, EDGE_RIGHT, Role};
use choc_core::{hwnd, hwnd_val};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
  EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO,
  MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{
  ABM_ACTIVATE, ABM_GETAUTOHIDEBAREX, ABM_GETSTATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETAUTOHIDEBAREX, ABM_SETPOS,
  ABM_WINDOWPOSCHANGED, ABN_FULLSCREENAPP, ABN_POSCHANGED, ABN_STATECHANGE, ABS_AUTOHIDE, APPBARDATA, DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
  GWL_EXSTYLE, GetClassNameW, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HTBORDER, HTBOTTOM,
  HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HWND_BOTTOM, HWND_TOPMOST, MA_NOACTIVATE, MONITORINFOF_PRIMARY,
  PostMessageW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowLongPtrW,
  SetWindowPos, WM_ACTIVATE, WM_APP, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_WINDOWPOSCHANGED,
  ENDSESSION_CLOSEAPP, KillTimer, SetTimer, WM_ENDSESSION, WM_QUERYENDSESSION, WM_SETTINGCHANGE, WM_TIMER,
  WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::BOOL;

const WM_APPBAR_CALLBACK: u32 = WM_APP + 0x101;
const WM_REDOCK: u32 = WM_APP + 0x102;
const WM_REREGISTER: u32 = WM_APP + 0x103;
const WM_ZORDER: u32 = WM_APP + 0x104;
const SUBCLASS_ID: usize = 0xC40C;
const NO_EDGE: u32 = u32::MAX;
/// Timer on a bar window that retries a failed ABM_NEW.
const REGISTER_RETRY_TIMER: usize = 0xC40C_0001;
const REGISTER_RETRY_MAX: u32 = 15;
static REGISTER_RETRIES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

struct Bar {
  hwnd: isize,
  /// Device name of the monitor the bar belongs to.
  device: String,
  /// What the window is: it resolves its own edge, thickness and auto-hide (`settings::bar_spec`).
  role: Role,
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

/// Physical thickness of a bar window and its strip on a monitor: the bar plus the gaps of its
/// look (zero for classic).
fn thickness(mon: HMONITOR, spec: &BarSpec) -> i32 {
  let (mut dx, mut dy) = (96u32, 96u32);
  if unsafe { GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_err() {
    dy = 96;
  }
  thickness_px(spec.thickness(), dy)
}

/// `height` logical px at `dpi`, in whole physical px (at least 1). The reserved strip and the
/// window both use this one value, so they never differ by a rounding.
fn thickness_px(height: f64, dpi: u32) -> i32 {
  let dpi = if dpi == 0 { 96 } else { dpi };
  ((height * dpi as f64 / 96.0).round() as i32).max(1)
}

/// `rc` cut back to `t` px thick, flush with its screen-side edge: the strip of a monitor
/// rect, or what ABM_QUERYPOS left of the wanted strip (as ABM_SETPOS and the window get it).
fn edge_rect(rc: RECT, edge: u32, t: i32) -> RECT {
  match edge {
    EDGE_BOTTOM => RECT { top: rc.bottom - t, ..rc },
    EDGE_LEFT => RECT { right: rc.left + t, ..rc },
    EDGE_RIGHT => RECT { left: rc.right - t, ..rc },
    _ => RECT { bottom: rc.top + t, ..rc },
  }
}

/// Where a new bar of `role` for `device` would sit (physical px), to place its window before
/// the first dock.
pub fn initial_rect(device: &str, role: Role) -> Option<RECT> {
  let mon = bar_monitor(device)?;
  let (m, _) = monitor_rect(mon)?;
  let spec = settings::bar_spec(role);
  Some(edge_rect(m, spec.edge, thickness(mon, &spec)))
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

/// Starts managing a bar window of `role` on the monitor `device`: tool window, window procedure
/// hook, registration and first dock. UI thread.
pub fn attach(h: HWND, device: &str, role: Role) -> Result<(), String> {
  make_tool_window(h, true);
  unsafe {
    if !SetWindowSubclass(h, Some(subclass_proc), SUBCLASS_ID, 0).as_bool() {
      return Err("SetWindowSubclass failed".into());
    }
  }
  bars().push(Bar {
    hwnd: hwnd_val(h),
    device: device.to_string(),
    role,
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
  let ok = choc_core::appbar_msg::send(ABM_NEW, &mut data) != 0;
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
  choc_core::appbar_msg::send(ABM_REMOVE, &mut data);
}

fn set_registered(h: HWND, value: bool) {
  if let Some(b) = bars().iter_mut().find(|b| b.hwnd == hwnd_val(h)) {
    b.registered = value;
  }
}

/// Docks one bar to the configured edge of its monitor: reserves the strip (unless auto-hide)
/// and moves the window into it. UI thread.
fn dock(h: HWND) {
  let (device, role, mut registered, last_edge) = {
    let mut list = bars();
    let Some(b) = list.iter_mut().find(|b| b.hwnd == hwnd_val(h)) else { return };
    if b.docking {
      return;
    }
    b.docking = true;
    (b.device.clone(), b.role, b.registered, b.edge)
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
  let spec = settings::bar_spec(role);
  let edge = spec.edge;
  let t = thickness(mon, &spec);
  let mut rc = edge_rect(mrect, edge, t);
  if spec.auto_hide {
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
        REGISTER_RETRIES.store(0, Ordering::SeqCst);
      } else {
        log::warn!("[appbar] SHAppBarMessage(ABM_NEW) failed");
        // Explorer is not up yet or is restarting: without a registration maximized windows
        // cover the bar. Try again in a moment, a few times.
        if REGISTER_RETRIES.fetch_add(1, Ordering::SeqCst) < REGISTER_RETRY_MAX {
          unsafe {
            SetTimer(Some(h), REGISTER_RETRY_TIMER, 2000, None);
          }
        }
      }
    }
    let mut data = abd(h);
    data.uEdge = edge;
    data.rc = rc;
    choc_core::appbar_msg::send(ABM_QUERYPOS, &mut data);
    data.rc = edge_rect(data.rc, edge, t);
    choc_core::appbar_msg::send(ABM_SETPOS, &mut data);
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
  // Every style but classic keeps a full-size window region (no DWM shadow or frame around the
  // transparent parts); it follows the window size, which has just changed.
  if settings::bar_style() != 0 {
    apply_region(h);
  }
  finish(edge);
  release_taskbar_autohide();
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

// --- The hidden taskbar's autohide registration ---------------------------------------------

/// Set once explorer's autohide registration was dropped, so `remove` gives it back. The edge
/// and monitor it was registered for, to give it back exactly (read lock-free from `remove`).
static RELEASED: AtomicBool = AtomicBool::new(false);
static RELEASED_EDGE: AtomicIsize = AtomicIsize::new(EDGE_BOTTOM as isize);
static RELEASED_RECT: [AtomicIsize; 4] = [const { AtomicIsize::new(0) }; 4];

/// Explorer's own taskbar windows (not the tray host Choc runs under the same class name).
fn is_explorer_taskbar(h: HWND) -> bool {
  let mut class = [0u16; 32];
  let n = unsafe { GetClassNameW(h, &mut class) } as usize;
  let class = String::from_utf16_lossy(&class[..n.min(class.len())]);
  if class != "Shell_TrayWnd" && class != "Shell_SecondaryTrayWnd" {
    return false;
  }
  let mut pid = 0u32;
  unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
  pid != std::process::id()
}

/// While Choc hides the native taskbar, unregisters it as the autohide AppBar of its edge, so
/// maximized apps stop leaving their reveal strip there (see the module comment). Explorer may
/// register it again: called on every dock, on ABN_STATECHANGE and when the taskbar preference
/// changes. UI thread.
pub fn release_taskbar_autohide() {
  if !choc_core::taskbar::get_windows_taskbar_hidden() {
    return;
  }
  for m in monitors() {
    let Some((mrect, _)) = monitor_rect(HMONITOR(m.handle as *mut _)) else { continue };
    for edge in 0..4u32 {
      let mut data = abd(HWND::default());
      data.uEdge = edge;
      data.rc = mrect;
      let bar = HWND(choc_core::appbar_msg::send(ABM_GETAUTOHIDEBAREX, &mut data) as *mut _);
      if bar.is_invalid() || !is_explorer_taskbar(bar) {
        continue;
      }
      let mut data = abd(bar);
      data.uEdge = edge;
      data.rc = mrect;
      data.lParam = LPARAM(0);
      if choc_core::appbar_msg::send(ABM_SETAUTOHIDEBAREX, &mut data) != 0 && !RELEASED.swap(true, Ordering::SeqCst) {
        RELEASED_EDGE.store(edge as isize, Ordering::SeqCst);
        for (slot, v) in RELEASED_RECT.iter().zip([mrect.left, mrect.top, mrect.right, mrect.bottom]) {
          slot.store(v as isize, Ordering::SeqCst);
        }
      }
    }
  }
}

/// Exit / panic: registers explorer's taskbar again as the autohide AppBar of its edge when it
/// is (still, or again after the restore) in autohide mode. Lock-free, idempotent.
fn give_back_taskbar_autohide() {
  if !RELEASED.swap(false, Ordering::SeqCst) {
    return;
  }
  let Some(tray) = choc_core::taskbar::explorer_tray() else { return };
  let mut state = abd(tray);
  if choc_core::appbar_msg::send(ABM_GETSTATE, &mut state) as u32 & ABS_AUTOHIDE == 0 {
    return;
  }
  let r = RELEASED_RECT.each_ref().map(|s| s.load(Ordering::SeqCst) as i32);
  let mut data = abd(tray);
  data.uEdge = RELEASED_EDGE.load(Ordering::SeqCst) as u32;
  data.rc = RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] };
  data.lParam = LPARAM(1);
  choc_core::appbar_msg::send(ABM_SETAUTOHIDEBAREX, &mut data);
}

/// The "hide the Windows taskbar" preference was applied. UI thread.
pub fn taskbar_hidden_changed(hidden: bool) {
  if hidden { release_taskbar_autohide() } else { give_back_taskbar_autohide() }
}

// --- Fullscreen z-order -----------------------------------------------------------------------

/// The monitor covered by the foreground window when it is fullscreen (a game or video; not
/// Choc, not the desktop). ABN_FULLSCREENAPP alone misses apps that were already fullscreen
/// when the bar (re)started, and does not say which monitor.
fn fullscreen_monitor() -> Option<isize> {
  use windows::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetClassNameW, GetForegroundWindow, GetWindowLongW, IsZoomed, WS_CAPTION,
  };
  unsafe {
    let fg = GetForegroundWindow();
    if fg.is_invalid() || choc_core::windows_list::is_own_window(fg) {
      return None;
    }
    // A maximized window is not fullscreen: with auto-hide (no AppBar, so the work area is the
    // whole monitor) it covers the monitor too, and its bar must still slide in from the edge.
    // A browser in fullscreen (F11) stays maximized but drops its caption (Chromium removes
    // WS_CAPTION | WS_THICKFRAME). Some keep it and look exactly like a maximized window (a
    // Tauri 2 / tao app in fullscreen: same style, same rect) but mark themselves fullscreen with
    // ITaskbarList2::MarkFullscreenWindow; Windows then reports QUNS_BUSY, which is what the
    // Windows taskbar goes by. So a maximized window with a caption counts only if Windows says so.
    let style = GetWindowLongW(fg, GWL_STYLE) as u32;
    if IsZoomed(fg).as_bool() && style & WS_CAPTION.0 == WS_CAPTION.0 && !windows_says_fullscreen() {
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

/// Windows' own verdict (the taskbar's): a fullscreen app is in front. Covers apps that mark
/// themselves fullscreen without changing their window.
fn windows_says_fullscreen() -> bool {
  use windows::Win32::UI::Shell::{QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
  unsafe { SHQueryUserNotificationState() }.is_ok_and(|s| s == QUNS_BUSY || s == QUNS_RUNNING_D3D_FULL_SCREEN)
}

/// A fullscreen app (a game, a video) covers this bar's monitor. Auto-hide then never reveals
/// the bar from the screen edge, like the Windows taskbar: raising a topmost window over an
/// exclusive-fullscreen game makes it lose focus (an unwanted Alt+Tab).
pub fn fullscreen_covers(h: HWND) -> bool {
  let mon = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
  fullscreen_monitor() == Some(mon.0 as isize)
}

/// Behind everything while a fullscreen app covers this bar's monitor (unless auto-hide slid it
/// in on purpose), topmost otherwise.
fn z_order(h: HWND) -> HWND {
  let (revealed, auto_hide) = bars()
    .iter()
    .find(|b| b.hwnd == hwnd_val(h))
    .map_or((true, settings::bar_auto_hide()), |b| (b.revealed, settings::bar_spec(b.role).auto_hide));
  let mon = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
  let covered = fullscreen_monitor() == Some(mon.0 as isize);
  if covered && !(revealed && auto_hide) { HWND_BOTTOM } else { HWND_TOPMOST }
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
  give_back_taskbar_autohide();
  let mut any = false;
  for slot in &REGISTERED {
    let h = slot.swap(0, Ordering::SeqCst);
    if h != 0 {
      unregister(hwnd(h));
      any = true;
    }
  }
  if any {
    log::info!("[appbar] removed");
  }
}

// --- Queries (UI thread) ----------------------------------------------------------------------

/// A bar window as the auto-hide timer and the controller see it.
#[derive(Clone, Debug)]
pub struct BarInfo {
  pub hwnd: isize,
  /// Device name of its monitor.
  pub device: String,
  /// It slides away (its role's spec).
  pub auto_hide: bool,
}

/// Every bar.
pub fn list() -> Vec<BarInfo> {
  bars()
    .iter()
    .map(|b| BarInfo { hwnd: b.hwnd, device: b.device.clone(), auto_hide: settings::bar_spec(b.role).auto_hide })
    .collect()
}

/// Whether any bar slides away.
pub fn any_auto_hide() -> bool {
  settings::current_roles().iter().any(|r| settings::bar_spec(*r).auto_hide)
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
  let role = bars().iter().find(|b| b.hwnd == hwnd_val(h)).map_or(Role::Main, |b| b.role);
  unsafe {
    let mut bar = RECT::default();
    GetWindowRect(h, &mut bar).ok()?;
    let (monitor, _) = monitor_rect(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST))?;
    let dpi = GetDpiForWindow(h);
    let scale = if dpi == 0 { 1.0 } else { dpi as f64 / 96.0 };
    Some(BarGeom { edge: settings::bar_spec(role).edge, bar, monitor, scale })
  }
}

// --- Window region ----------------------------------------------------------------------------

/// The capsules of a bar along it, logical px: up to three (start, length) pairs, 0 long when
/// absent. Told by the bar's Slint side (bar.slint, `spans`); kept per (device, role).
pub type Spans = [f32; 6];

static SPANS: LazyLock<Mutex<Vec<(String, Role, Spans)>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// Logical px kept round a capsule: the dock's magnified end icon and rounding.
const SPAN_MARGIN: f64 = 2.0;

/// Sets (or forgets, None: a style without capsules) the capsules of a bar and applies its
/// window region. UI thread.
pub fn set_spans(device: &str, role: Role, spans: Option<Spans>) {
  {
    let mut list = SPANS.lock().unwrap();
    let at = list.iter().position(|s| s.0 == device && s.1 == role);
    match (at, spans) {
      (Some(i), Some(sp)) if list[i].2 == sp => return,
      (Some(i), Some(sp)) => list[i].2 = sp,
      (Some(i), None) => {
        list.remove(i);
      }
      (None, Some(sp)) => list.push((device.to_string(), role, sp)),
      (None, None) => return,
    }
  }
  let h = bars().iter().find(|b| b.device == device && b.role == role).map(|b| b.hwnd);
  if let Some(h) = h
    && settings::bar_style() != 0
  {
    apply_region(hwnd(h));
  }
}

/// The window rects (physical px, window coordinates) of the capsules in `spans`: each as long
/// as its capsule plus the margin, and as thick as the whole window (the dock's icons grow
/// across it, and the content slides across it for auto-hide).
fn span_rects(spans: &Spans, vertical: bool, scale: f64, w: i32, h: i32) -> Vec<(i32, i32, i32, i32)> {
  let ext = if vertical { h } else { w };
  spans
    .chunks(2)
    .filter(|c| c[1] > 0.0)
    .map(|c| {
      let a = (((c[0] as f64 - SPAN_MARGIN) * scale).floor() as i32).clamp(0, ext);
      let b = (((c[0] as f64 + c[1] as f64 + SPAN_MARGIN) * scale).ceil() as i32).clamp(0, ext);
      if vertical { (0, a, w, b) } else { (a, 0, b, h) }
    })
    .collect()
}

/// Sets the window region of a bar of the styles other than classic. With capsules: only their
/// stretch of the strip, so the empty parts beside them are not the bar's (clicks there reach
/// what is behind). Without: the whole window. Either way a window with a region gets no DWM
/// shadow or frame around its transparent parts.
pub fn apply_region(h: HWND) {
  let Some(g) = geom(h) else { return };
  let (w, ht) = (g.bar.right - g.bar.left, g.bar.bottom - g.bar.top);
  let key = bars().iter().find(|b| b.hwnd == hwnd_val(h)).map(|b| (b.device.clone(), b.role));
  let spans =
    key.and_then(|(d, r)| SPANS.lock().unwrap().iter().find(|s| s.0 == d && s.1 == r).map(|s| s.2));
  match spans {
    Some(sp) => {
      let vertical = matches!(g.edge, EDGE_LEFT | EDGE_RIGHT);
      crate::dwm::clip_rects(h, &span_rects(&sp, vertical, g.scale, w, ht));
    }
    None => crate::dwm::clip(h, Some((0, 0, w, ht))),
  }
}

/// What the bar answers to WM_NCHITTEST, from what the default procedure said: frame and border
/// codes become the client (the bar is never resized by hand); anything else (client,
/// transparent, nowhere) stands.
fn bar_hit(code: u32) -> u32 {
  match code {
    HTLEFT | HTRIGHT | HTTOP | HTTOPLEFT | HTTOPRIGHT | HTBOTTOM | HTBOTTOMLEFT | HTBOTTOMRIGHT | HTBORDER => HTCLIENT,
    c => c,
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
          // The taskbar's autohide / always-on-top state changed: explorer may have registered
          // its autohide bar again.
          ABN_STATECHANGE => release_taskbar_autohide(),
          // Sent to every AppBar whatever the monitor: decide from the foreground window.
          ABN_FULLSCREENAPP => {
            let _ = SetWindowPos(h, Some(z_order(h)), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
          }
          _ => {}
        }
        return LRESULT(0);
      }
      // The window keeps WS_THICKFRAME (winit): no part of it may act as a resize border.
      WM_NCHITTEST => return LRESULT(bar_hit(DefSubclassProc(h, msg, wparam, lparam).0 as u32) as isize),
      // Clicking the bar must not steal activation from the app the user is working in.
      WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
      WM_ACTIVATE => {
        let mut data = abd(h);
        choc_core::appbar_msg::send(ABM_ACTIVATE, &mut data);
      }
      WM_WINDOWPOSCHANGED => {
        let r = DefSubclassProc(h, msg, wparam, lparam);
        if bars().iter().any(|b| b.hwnd == hwnd_val(h) && b.registered) {
          let mut data = abd(h);
          choc_core::appbar_msg::send(ABM_WINDOWPOSCHANGED, &mut data);
        }
        return r;
      }
      // Broadcast to every top-level window, so every bar gets it: `refresh` only reports the
      // change once. Re-applied outside the window procedure (Slint and every window).
      WM_SETTINGCHANGE => {
        if crate::motion::refresh() {
          slint::Timer::single_shot(std::time::Duration::ZERO, crate::apply_motion);
        }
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
        // A bar whose registration had failed (Choc started before explorer) gets it here too:
        // `dock` registers what is not registered, unless the bar auto-hides.
        if let Some(was) = was {
          if was {
            unregister(h);
          }
          dock(h);
        }
        return LRESULT(0);
      }
      WM_TIMER if wparam.0 == REGISTER_RETRY_TIMER => {
        let _ = KillTimer(Some(h), REGISTER_RETRY_TIMER);
        dock(h);
        return LRESULT(0);
      }
      // Logoff, shutdown, a Store update or uninstall (Restart Manager): Windows ends the process
      // without running main's exit path. Give the Windows taskbar and the work area back first,
      // then leave cleanly (exit code 0, so the watchdog leaves too).
      WM_QUERYENDSESSION => return LRESULT(1),
      WM_ENDSESSION => {
        if wparam.0 != 0 {
          // A logoff or shutdown with Choc starting again at the next logon leaves Explorer's
          // taskbar auto-hidden, so it does not flash before Choc hides it; the Restart Manager
          // (ENDSESSION_CLOSEAPP: Store update, uninstall) gets everything back.
          let close_app = lparam.0 as u32 & ENDSESSION_CLOSEAPP != 0;
          if choc_core::taskbar::keep_for_next_logon(close_app, choc_core::autostart::cached()) {
            log::info!("[exit] session end: the Windows taskbar stays auto-hidden for the next logon");
          }
          crate::quit();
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

#[cfg(test)]
mod tests {
  use super::*;
  use choc_core::settings::EDGE_TOP;

  const MON: RECT = RECT { left: 1920, top: 0, right: 3840, bottom: 1080 };

  fn h(r: RECT) -> i32 {
    r.bottom - r.top
  }
  fn w(r: RECT) -> i32 {
    r.right - r.left
  }

  #[test]
  fn thickness_rounds_once_per_scale() {
    assert_eq!(thickness_px(36.0, 96), 36);
    assert_eq!(thickness_px(36.0, 120), 45);
    assert_eq!(thickness_px(36.0, 144), 54);
    assert_eq!(thickness_px(36.0, 168), 63);
    assert_eq!(thickness_px(37.0, 120), 46); // 46.25
    assert_eq!(thickness_px(37.0, 168), 65); // 64.75
    assert_eq!(thickness_px(36.0, 0), 36);
    assert_eq!(thickness_px(0.0, 96), 1);
  }

  #[test]
  fn edge_strip_is_flush_and_exactly_t_thick() {
    for t in [36, 45, 54, 63] {
      let b = edge_rect(MON, EDGE_BOTTOM, t);
      assert_eq!((b.left, b.right, b.bottom, h(b)), (MON.left, MON.right, MON.bottom, t));
      let tp = edge_rect(MON, EDGE_TOP, t);
      assert_eq!((tp.left, tp.right, tp.top, h(tp)), (MON.left, MON.right, MON.top, t));
      let l = edge_rect(MON, EDGE_LEFT, t);
      assert_eq!((l.top, l.bottom, l.left, w(l)), (MON.top, MON.bottom, MON.left, t));
      let r = edge_rect(MON, EDGE_RIGHT, t);
      assert_eq!((r.top, r.bottom, r.right, w(r)), (MON.top, MON.bottom, MON.right, t));
    }
  }

  #[test]
  fn queried_rect_is_cut_back_to_the_thickness() {
    // ABM_QUERYPOS moved the strip off another AppBar on the same edge.
    let q = RECT { left: 1920, top: 1000, right: 3840, bottom: 1032 };
    assert_eq!(edge_rect(q, EDGE_BOTTOM, 45), RECT { left: 1920, top: 987, right: 3840, bottom: 1032 });
    let q = RECT { left: 1968, top: 0, right: 2100, bottom: 1080 };
    assert_eq!(edge_rect(q, EDGE_LEFT, 54), RECT { left: 1968, top: 0, right: 2022, bottom: 1080 });
    let q = RECT { left: 3700, top: 0, right: 3792, bottom: 1080 };
    assert_eq!(edge_rect(q, EDGE_RIGHT, 54), RECT { left: 3738, top: 0, right: 3792, bottom: 1080 });
    let q = RECT { left: 1920, top: 48, right: 3840, bottom: 200 };
    assert_eq!(edge_rect(q, EDGE_TOP, 36), RECT { left: 1920, top: 48, right: 3840, bottom: 84 });
  }

  #[test]
  fn region_follows_the_capsules() {
    // Islands on a 1920 px bar at 100 %: three capsules, 2 px of margin each side.
    let sp = [8.0, 100.0, 800.0, 320.0, 1600.0, 312.0];
    assert_eq!(span_rects(&sp, false, 1.0, 1920, 50), vec![(6, 0, 110, 50), (798, 0, 1122, 50), (1598, 0, 1914, 50)]);
    // The mac dock at 150 %: one capsule, the others absent; clamped to the window.
    let sp = [500.0, 280.0, 0.0, 0.0, 0.0, 0.0];
    assert_eq!(span_rects(&sp, false, 1.5, 1920, 120), vec![(747, 0, 1173, 120)]);
    assert_eq!(span_rects(&[0.0, 2000.0, 0.0, 0.0, 0.0, 0.0], false, 1.0, 1920, 50), vec![(0, 0, 1920, 50)]);
    // A vertical bar: the spans run down the window.
    assert_eq!(span_rects(&[10.0, 50.0, 0.0, 0.0, 0.0, 0.0], true, 1.0, 50, 1080), vec![(0, 8, 50, 62)]);
    assert!(span_rects(&[0.0; 6], false, 1.0, 1920, 50).is_empty());
  }

  #[test]
  fn border_hits_become_the_client() {
    for c in [HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTBORDER] {
      assert_eq!(bar_hit(c), HTCLIENT);
    }
    assert_eq!(bar_hit(HTCLIENT), HTCLIENT);
    // HTTRANSPARENT (-1) and HTNOWHERE (0) stand.
    assert_eq!(bar_hit(-1i32 as u32), -1i32 as u32);
    assert_eq!(bar_hit(0), 0);
  }
}
