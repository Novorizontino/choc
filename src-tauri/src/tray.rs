//! Notification-area host and the tray flyout window.
//!
//! Windows 11 does not expose tray icons, so (like ManagedShell / RetroBar / Cairo) we create a
//! hidden top-level `Shell_TrayWnd` and keep it above explorer's in the z-order. Shell_NotifyIcon
//! finds it with FindWindow and sends us WM_COPYDATA (dwData = 1, SHELLTRAYDATA). Every
//! WM_COPYDATA is also forwarded to explorer's real Shell_TrayWnd and its answer returned, so
//! explorer's tray and AppBar bookkeeping stay intact. The window lives on its own thread with
//! its own message loop and never blocks for long.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, LogicalSize, Manager, WebviewWindow, WindowEvent};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
  AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CopyIcon, CreateWindowExW, DefWindowProcW, DestroyIcon,
  DestroyWindow, DispatchMessageW, GetMessageW, GetWindowThreadProcessId, HICON, HWND_BROADCAST, HWND_TOPMOST, IsWindow,
  KillTimer, MSG, MSGFLT_ALLOW, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
  SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageTimeoutW, SendNotifyMessageW, SetTimer,
  SetWindowPos, TranslateMessage, WM_APP, WM_CONTEXTMENU, WM_COPYDATA, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
  WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WM_USER, WNDCLASSEXW,
  WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{GUID, PCWSTR, w};

use crate::{hwnd, hwnd_val};

#[derive(Serialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TrayIcon {
  pub id: String,
  pub tooltip: String,
  pub icon: String,
}

#[derive(Clone)]
struct TrayItem {
  owner: isize,
  uid: u32,
  guid: Option<GUID>,
  callback: u32,
  version: u32,
  tooltip: String,
  icon: Option<String>,
  hidden: bool,
}

impl TrayItem {
  fn id(&self) -> String {
    match self.guid {
      Some(g) => format!("{g:?}"),
      None => format!("{}:{}", self.owner, self.uid),
    }
  }
}

// --- SHELLTRAYDATA (32-bit NOTIFYICONDATAW layout: every handle is 32 bits) ---------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct NotifyIconData32 {
  cb_size: u32,
  hwnd: u32,
  uid: u32,
  flags: u32,
  callback_message: u32,
  hicon: u32,
  tip: [u16; 128],
  state: u32,
  state_mask: u32,
  info: [u16; 256],
  version: u32, // union with uTimeout
  info_title: [u16; 64],
  info_flags: u32,
  guid_item: GUID,
  balloon_icon: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ShellTrayData {
  signature: u32,
  message: u32,
  nid: NotifyIconData32,
}

const SHELLTRAY_SIGNATURE: u32 = 0x3475_3423;
const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;
const NIF_MESSAGE: u32 = 0x1;
const NIF_ICON: u32 = 0x2;
const NIF_TIP: u32 = 0x4;
const NIF_STATE: u32 = 0x8;
const NIF_GUID: u32 = 0x20;
const NIS_HIDDEN: u32 = 0x1;
const NIN_SELECT: u32 = WM_USER;
/// Byte offsets (inside the nid) of the fields added by later NOTIFYICONDATA versions.
const NID_V2_SIZE: usize = 936;
const NID_V3_SIZE: usize = 952;

const WM_CHOC_QUIT: u32 = WM_APP + 0x201;
const TIMER_TICK: usize = 1;
const TIMER_EXPLORER_RESTART: usize = 2;
const TIMER_EMIT: usize = 3;
const FORWARD_TIMEOUT_MS: u32 = 2000;

static ITEMS: LazyLock<Mutex<Vec<TrayItem>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static LAST_EMITTED: LazyLock<Mutex<Vec<TrayIcon>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static DONE: LazyLock<Mutex<Option<Receiver<()>>>> = LazyLock::new(|| Mutex::new(None));

thread_local! {
  static SELF_BROADCAST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn visible_icons() -> Vec<TrayIcon> {
  ITEMS
    .lock()
    .unwrap()
    .iter()
    .filter(|i| !i.hidden)
    .filter_map(|i| Some(TrayIcon { id: i.id(), tooltip: i.tooltip.clone(), icon: i.icon.clone()? }))
    .collect()
}

fn emit_if_changed() {
  let icons = visible_icons();
  let mut last = LAST_EMITTED.lock().unwrap();
  if *last != icons {
    *last = icons.clone();
    drop(last);
    crate::emit("tray-changed", icons);
  }
}

/// Coalesces bursts of updates into one event (runs on the tray thread).
fn mark_dirty(h: HWND) {
  unsafe {
    SetTimer(Some(h), TIMER_EMIT, 50, None);
  }
}

fn broadcast_taskbar_created() {
  let msg = TASKBAR_CREATED.load(Ordering::SeqCst);
  if msg == 0 {
    return;
  }
  SELF_BROADCAST.with(|f| f.set(true));
  unsafe {
    // SendNotifyMessage returns immediately for other threads; for our own window it is
    // delivered synchronously, which the SELF_BROADCAST flag filters out.
    let _ = SendNotifyMessageW(HWND_BROADCAST, msg, WPARAM(0), LPARAM(0));
  }
  SELF_BROADCAST.with(|f| f.set(false));
}

fn raise(h: HWND) {
  unsafe {
    let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
  }
}

/// Sends a message on to explorer's real Shell_TrayWnd and returns its answer.
fn forward(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
  let target = crate::taskbar::explorer_tray()?;
  let mut result = 0usize;
  let ok = unsafe {
    SendMessageTimeoutW(target, msg, wparam, lparam, SMTO_ABORTIFHUNG, FORWARD_TIMEOUT_MS, Some(&mut result))
  };
  (ok.0 != 0).then_some(LRESULT(result as isize))
}

fn wide_field(buf: &[u16]) -> String {
  crate::from_wide(buf)
}

/// Applies one Shell_NotifyIcon call. `len` = number of valid bytes of the nid.
fn apply(message: u32, nid: &NotifyIconData32, len: usize) -> bool {
  let owner = nid.hwnd as i32 as isize;
  let flags = nid.flags;
  let guid = (flags & NIF_GUID != 0 && len >= NID_V3_SIZE && nid.guid_item != GUID::zeroed()).then_some(nid.guid_item);
  let mut items = ITEMS.lock().unwrap();
  let idx = match guid {
    Some(g) => items.iter().position(|i| i.guid == Some(g)),
    None => items.iter().position(|i| i.owner == owner && i.uid == nid.uid),
  };
  match message {
    NIM_ADD | NIM_MODIFY => {
      let i = match idx {
        Some(i) => i,
        None => {
          if message == NIM_MODIFY && flags & NIF_ICON == 0 {
            return false;
          }
          items.push(TrayItem {
            owner,
            uid: nid.uid,
            guid,
            callback: 0,
            version: 0,
            tooltip: String::new(),
            icon: None,
            hidden: false,
          });
          items.len() - 1
        }
      };
      let item = &mut items[i];
      if owner != 0 {
        item.owner = owner;
        item.uid = nid.uid;
      }
      if flags & NIF_MESSAGE != 0 {
        item.callback = nid.callback_message;
      }
      if flags & NIF_ICON != 0 {
        item.icon = convert_icon(nid.hicon);
      }
      if flags & NIF_TIP != 0 {
        let max = if len < NID_V2_SIZE || nid.cb_size as usize <= 152 { 64 } else { 128 };
        item.tooltip = wide_field(&nid.tip[..max]);
      }
      if flags & NIF_STATE != 0 && len >= NID_V2_SIZE && nid.state_mask & NIS_HIDDEN != 0 {
        item.hidden = nid.state & NIS_HIDDEN != 0;
      }
      true
    }
    NIM_DELETE => match idx {
      Some(i) => {
        items.remove(i);
        true
      }
      None => false,
    },
    NIM_SETVERSION => {
      if let Some(i) = idx {
        items[i].version = if len >= NID_V2_SIZE { nid.version } else { 0 };
      }
      false
    }
    _ => false,
  }
}

fn convert_icon(handle: u32) -> Option<String> {
  if handle == 0 {
    return None;
  }
  unsafe {
    let copy = CopyIcon(HICON(handle as i32 as isize as *mut _)).ok()?;
    let png = crate::icons::hicon_to_data_url(copy);
    let _ = DestroyIcon(copy);
    png
  }
}

fn handle_copydata(h: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  let cds = lparam.0 as *const COPYDATASTRUCT;
  let mut is_tray = false;
  if !cds.is_null() {
    let cds = unsafe { &*cds };
    if cds.dwData == 1 && !cds.lpData.is_null() && cds.cbData as usize >= 8 + 24 {
      is_tray = true;
      let len = (cds.cbData as usize).min(size_of::<ShellTrayData>());
      let mut data: ShellTrayData = unsafe { std::mem::zeroed() };
      unsafe {
        std::ptr::copy_nonoverlapping(cds.lpData as *const u8, &mut data as *mut _ as *mut u8, len);
      }
      if data.signature == SHELLTRAY_SIGNATURE && apply(data.message, &data.nid, len - 8) {
        mark_dirty(h);
      }
    }
  }
  match forward(WM_COPYDATA, wparam, lparam) {
    Some(r) => r,
    None => LRESULT(is_tray as isize),
  }
}

fn tick(h: HWND) {
  raise(h);
  crate::taskbar::enforce();
  let mut items = ITEMS.lock().unwrap();
  let before = items.len();
  items.retain(|i| unsafe { IsWindow(Some(hwnd(i.owner))).as_bool() });
  if items.len() != before {
    drop(items);
    mark_dirty(h);
  }
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  unsafe {
    let taskbar_created = TASKBAR_CREATED.load(Ordering::SeqCst);
    match msg {
      WM_COPYDATA => handle_copydata(h, wparam, lparam),
      WM_TIMER => {
        match wparam.0 {
          TIMER_TICK => tick(h),
          TIMER_EMIT => {
            let _ = KillTimer(Some(h), TIMER_EMIT);
            emit_if_changed();
          }
          TIMER_EXPLORER_RESTART => {
            let _ = KillTimer(Some(h), TIMER_EXPLORER_RESTART);
            // Explorer restarted: get back on top, ask apps to re-add their icons to us,
            // and re-hide the new taskbar if the user wants it hidden.
            raise(h);
            broadcast_taskbar_created();
            crate::taskbar::reapply();
            crate::appbar::request_reregister();
          }
          _ => {}
        }
        LRESULT(0)
      }
      WM_CHOC_QUIT => {
        let _ = DestroyWindow(h);
        LRESULT(0)
      }
      WM_DESTROY => {
        TRAY_HWND.store(0, Ordering::SeqCst);
        PostQuitMessage(0);
        LRESULT(0)
      }
      m if m != 0 && m == taskbar_created => {
        if !SELF_BROADCAST.with(|f| f.get()) {
          SetTimer(Some(h), TIMER_EXPLORER_RESTART, 1500, None);
        }
        LRESULT(0)
      }
      m if (WM_USER..0x8000).contains(&m) => forward(m, wparam, lparam).unwrap_or(LRESULT(0)),
      _ => DefWindowProcW(h, msg, wparam, lparam),
    }
  }
}

pub fn start() {
  let (tx, rx) = channel::<()>();
  *DONE.lock().unwrap() = Some(rx);
  std::thread::Builder::new()
    .name("choc-tray".into())
    .spawn(move || unsafe {
      let instance = GetModuleHandleW(None).unwrap_or_default();
      TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::SeqCst);
      let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: instance.into(),
        lpszClassName: w!("Shell_TrayWnd"),
        ..Default::default()
      };
      RegisterClassExW(&class);
      let Ok(h) = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        w!("Shell_TrayWnd"),
        PCWSTR::null(),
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
        log::error!("tray host: CreateWindowEx failed");
        let _ = tx.send(());
        return;
      };
      TRAY_HWND.store(hwnd_val(h), Ordering::SeqCst);
      let _ = ChangeWindowMessageFilterEx(h, WM_COPYDATA, MSGFLT_ALLOW, None);
      let _ = ChangeWindowMessageFilterEx(h, TASKBAR_CREATED.load(Ordering::SeqCst), MSGFLT_ALLOW, None);
      raise(h);
      SetTimer(Some(h), TIMER_TICK, 250, None);
      broadcast_taskbar_created();

      let mut msg = MSG::default();
      while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
      }
      // Our window is gone: apps re-add their icons to explorer's tray.
      broadcast_taskbar_created();
      let _ = tx.send(());
    })
    .expect("failed to start tray thread");
}

/// Destroys the tray host and hands the icons back to explorer. Waits at most ~1.5 s.
pub fn shutdown() {
  let h = TRAY_HWND.load(Ordering::SeqCst);
  if h != 0 {
    unsafe {
      let _ = PostMessageW(Some(hwnd(h)), WM_CHOC_QUIT, WPARAM(0), LPARAM(0));
    }
  }
  if let Some(rx) = DONE.lock().unwrap().take() {
    let _ = rx.recv_timeout(Duration::from_millis(1500));
  }
}

// ---------------------------------------------------------------------------------------------
// Commands

#[tauri::command]
pub fn get_tray_icons() -> Vec<TrayIcon> {
  visible_icons()
}

fn make_long(lo: u16, hi: u16) -> u32 {
  (hi as u32) << 16 | lo as u32
}

#[tauri::command]
pub fn tray_click(id: String, button: String, x: i32, y: i32) -> Result<(), String> {
  let item = ITEMS.lock().unwrap().iter().find(|i| i.id() == id).cloned().ok_or("unknown tray icon")?;
  let owner = hwnd(item.owner);
  unsafe {
    if !IsWindow(Some(owner)).as_bool() {
      return Err("tray icon owner is gone".into());
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(owner, Some(&mut pid));
    let _ = AllowSetForegroundWindow(pid);
    note_click(pid);
  }
  if item.callback == 0 {
    return Ok(());
  }
  let (mouse, after): (&[u32], Option<u32>) = match button.as_str() {
    "left" => (&[WM_LBUTTONDOWN, WM_LBUTTONUP], Some(NIN_SELECT)),
    "right" => (&[WM_RBUTTONDOWN, WM_RBUTTONUP], Some(WM_CONTEXTMENU)),
    "double" => (&[WM_LBUTTONDBLCLK, WM_LBUTTONUP], None),
    "middle" => (&[WM_MBUTTONDOWN, WM_MBUTTONUP], None),
    other => return Err(format!("unknown button {other}")),
  };
  let v4 = item.version >= 4;
  let post = |m: u32| unsafe {
    let (wp, lp) = if v4 {
      (make_long(x as i16 as u16, y as i16 as u16) as usize, make_long(m as u16, item.uid as u16) as isize)
    } else {
      (item.uid as usize, m as isize)
    };
    let _ = PostMessageW(Some(owner), item.callback, WPARAM(wp), LPARAM(lp));
  };
  mouse.iter().copied().for_each(post);
  if v4
    && let Some(m) = after {
      post(m);
    }
  Ok(())
}

// --- Flyout window ----------------------------------------------------------------------------

struct FlyoutState {
  /// Screen coordinate (physical) along the bar's axis the flyout is centered on.
  anchor: i32,
  /// Last time the flyout hid because it lost focus.
  blur_hidden_at: Option<Instant>,
  /// Last icon click: when, and the process that owns the icon. Its context menu or window
  /// takes the foreground, which must not close the flyout.
  last_click: Option<(Instant, u32)>,
}

static FLYOUT: LazyLock<Mutex<FlyoutState>> =
  LazyLock::new(|| Mutex::new(FlyoutState { anchor: 0, blur_hidden_at: None, last_click: None }));
static WATCHING: AtomicBool = AtomicBool::new(false);
/// How long after an icon click a loss of focus is assumed to come from that click.
const CLICK_GRACE: Duration = Duration::from_secs(5);

/// Remembers the process of a clicked icon (see `on_blur`).
fn note_click(pid: u32) {
  FLYOUT.lock().unwrap().last_click = Some((Instant::now(), pid));
}

fn window_pid(h: HWND) -> u32 {
  let mut pid = 0u32;
  unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
  pid
}

/// The foreground window belongs to the clicked icon: a popup menu (class #32768), a window of
/// the icon's process, or a window owned by one.
fn foreground_is_from_click(fg: HWND, pid: u32) -> bool {
  use windows::Win32::UI::WindowsAndMessaging::{GW_OWNER, GetClassNameW, GetWindow};
  if fg.is_invalid() {
    // Nothing in front (transient while a menu opens or closes).
    return true;
  }
  let mut class = [0u16; 16];
  let n = unsafe { GetClassNameW(fg, &mut class) } as usize;
  if String::from_utf16_lossy(&class[..n]) == "#32768" || window_pid(fg) == pid {
    return true;
  }
  unsafe { GetWindow(fg, GW_OWNER) }.is_ok_and(|o| !o.is_invalid() && window_pid(o) == pid)
}

fn blur_hide(w: &WebviewWindow) {
  if w.is_visible().unwrap_or(false) {
    let _ = w.hide();
    FLYOUT.lock().unwrap().blur_hidden_at = Some(Instant::now());
  }
}

/// The flyout lost focus. Right after an icon click the app's menu or window took it: keep the
/// flyout open and hide it only once the foreground moves somewhere else.
fn on_blur(w: &WebviewWindow) {
  let click = FLYOUT.lock().unwrap().last_click;
  let pid = match click {
    Some((t, pid)) if t.elapsed() < CLICK_GRACE => pid,
    _ => return blur_hide(w),
  };
  use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
  if !foreground_is_from_click(unsafe { GetForegroundWindow() }, pid) {
    return blur_hide(w);
  }
  if WATCHING.swap(true, Ordering::SeqCst) {
    return;
  }
  let w = w.clone();
  let own = w.hwnd().map(|h| h.0 as isize).unwrap_or(0);
  let spawned = std::thread::Builder::new().name("choc-tray-watch".into()).spawn(move || {
    loop {
      std::thread::sleep(Duration::from_millis(80));
      if !crate::popups::is_shown(crate::popups::TRAY) {
        break;
      }
      let fg = unsafe { GetForegroundWindow() };
      if fg.0 as isize == own {
        // Focus came back to the flyout: the normal blur handling applies again.
        break;
      }
      // A later click on another icon changes the process to follow.
      let pid = FLYOUT.lock().unwrap().last_click.map_or(pid, |(_, p)| p);
      if !foreground_is_from_click(fg, pid) {
        blur_hide(&w);
        break;
      }
    }
    WATCHING.store(false, Ordering::SeqCst);
  });
  if spawned.is_err() {
    WATCHING.store(false, Ordering::SeqCst);
  }
}

pub fn setup_flyout(win: &WebviewWindow) -> Result<(), Box<dyn std::error::Error>> {
  let h = HWND(win.hwnd()?.0);
  unsafe {
    let pref = DWMWCP_ROUND;
    let _ = DwmSetWindowAttribute(
      h,
      DWMWA_WINDOW_CORNER_PREFERENCE,
      &pref as *const _ as *const _,
      size_of_val(&pref) as u32,
    );
  }
  let w = win.clone();
  win.on_window_event(move |e| match e {
    WindowEvent::Focused(false) => on_blur(&w),
    WindowEvent::CloseRequested { api, .. } => {
      api.prevent_close();
      let _ = w.hide();
    }
    _ => {}
  });
  Ok(())
}

/// Places the flyout next to the bar it was opened from, centered on its anchor.
fn position_flyout(tray: &WebviewWindow) -> tauri::Result<()> {
  let Some(g) = crate::appbar::geom(&crate::popups::owner()) else { return Ok(()) };
  let size = tray.outer_size()?;
  let anchor = FLYOUT.lock().unwrap().anchor;
  let pos = crate::popups::next_to_bar(&g, size.width as i32, size.height as i32, crate::popups::Along::At(anchor));
  tray.set_position(pos)
}

/// `anchor_x`: logical px along the calling bar's axis (x for a horizontal bar, y for a vertical one).
#[tauri::command]
pub fn toggle_tray_flyout(app: AppHandle, window: WebviewWindow, anchor_x: f64) -> Result<(), String> {
  toggle_flyout_impl(&app, crate::appbar::bar_for_window(&window), anchor_x)
}

/// Shows or hides the flyout next to `bar`; builds it first if needed (see lazy.rs).
fn toggle_flyout_impl(app: &AppHandle, bar: String, anchor_x: f64) -> Result<(), String> {
  let owner = bar.clone();
  let Some(tray) = crate::lazy::get_or_create(app, crate::popups::TRAY, move |app| {
    let _ = toggle_flyout_impl(app, owner, anchor_x);
  }) else {
    return Ok(());
  };
  if crate::popups::toggles_off(&tray, &bar) {
    return crate::popups::hide_returning_focus(&tray).map_err(|e| e.to_string());
  }
  {
    let mut st = FLYOUT.lock().unwrap();
    // The click that toggles the flyout may already have hidden it via blur: don't reopen.
    if st.blur_hidden_at.take().is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
      return Ok(());
    }
    let g = crate::appbar::geom(&bar).ok_or("missing bar window")?;
    st.anchor = crate::popups::anchor_on_bar(&g, if anchor_x.is_finite() { anchor_x } else { 0.0 });
    st.last_click = None;
  }
  crate::popups::hide_others(app, crate::popups::TRAY);
  crate::popups::set_owner(&bar);
  position_flyout(&tray).map_err(|e| e.to_string())?;
  crate::lazy::normal(&tray);
  crate::settings::sync_affinity(&tray);
  tray.show().map_err(|e| e.to_string())?;
  crate::backdrop::refresh_soon();
  let _ = tray.set_focus();
  if let Ok(h) = tray.hwnd() {
    crate::windows_list::force_foreground(HWND(h.0));
  }
  Ok(())
}

#[tauri::command]
pub fn resize_tray_flyout(app: AppHandle, width: f64, height: f64) -> Result<(), String> {
  let tray = app.get_webview_window("tray").ok_or("missing tray window")?;
  tray.set_size(LogicalSize::new(width, height)).map_err(|e| e.to_string())?;
  crate::backdrop::refresh_soon();
  position_flyout(&tray).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn hide_tray_flyout(app: AppHandle) -> Result<(), String> {
  match app.get_webview_window("tray") {
    Some(t) => crate::popups::hide_returning_focus(&t).map_err(|e| e.to_string()),
    None => Ok(()),
  }
}
