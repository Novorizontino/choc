//! Notification-area host and the tray flyout window.
//!
//! Windows 11 does not expose tray icons, so (like ManagedShell / RetroBar / Cairo) we create a
//! hidden top-level `Shell_TrayWnd` and keep it above explorer's in the z-order. Shell_NotifyIcon
//! finds it with FindWindow and sends us WM_COPYDATA (dwData = 1, SHELLTRAYDATA). Every
//! WM_COPYDATA is also forwarded to explorer's real Shell_TrayWnd and its answer returned, so
//! explorer's tray and AppBar bookkeeping stay intact. The window lives on its own thread with
//! its own message loop and never blocks for long.
//!
//! `Shell_NotifyIconGetRect` (WM_COPYDATA, dwData = 3) is answered here with the icon's cell in
//! the host's flyout (`set_icon_rects`) instead of explorer's answer: explorer only knows its own
//! hidden tray, and apps that place their menu by it open it in a screen corner.

use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::ABS_AUTOHIDE;
use windows::Win32::UI::WindowsAndMessaging::{
  AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CopyIcon, CreateWindowExW, DefWindowProcW, DestroyIcon,
  DestroyWindow, DispatchMessageW, GetMessageW, GetPropW, GetWindowThreadProcessId, HICON, HWND_BROADCAST, HWND_TOPMOST, IsWindow,
  KillTimer, MSG, MSGFLT_ALLOW, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, RemovePropW,
  SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageTimeoutW, SendNotifyMessageW, SetPropW, SetTimer,
  SetWindowPos, TranslateMessage, WM_APP, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_COPYDATA, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
  WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WM_USER, WNDCLASSEXW,
  WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{GUID, PCWSTR, w};

use crate::{hwnd, hwnd_val};

#[derive(Serialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TrayIcon {
  pub id: String,
  /// Stable across restarts (`TrayItem::key`): what the saved order (tray_order.rs) goes by.
  pub key: String,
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

  /// The icon's GUID, or its app's executable name with the icon id: unlike `id`, the same
  /// after the app or Windows restarts.
  fn key(&self) -> String {
    if let Some(g) = self.guid {
      return format!("guid:{g:?}");
    }
    format!("exe:{}:{}", self.exe_name(), self.uid)
  }

  /// The file name of the owner window's executable, lowercase ("" when unknown).
  fn exe_name(&self) -> String {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd(self.owner), Some(&mut pid)) };
    let exe = crate::windows_list::process_path(pid).unwrap_or_default();
    exe.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase()
  }
}

/// Icons Windows' own shell registers (volume, network, battery, ...): in Choc's tray they do
/// nothing when clicked, and Choc's bar already shows that status itself.
fn is_shell_icon(exe_name: &str) -> bool {
  exe_name == "explorer.exe"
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

/// `Shell_NotifyIconGetRect`'s request (WINNOTIFYICONIDENTIFIER, 32-bit handles), dwData = 3.
/// `message` 1 asks for the top-left corner, 2 for the size, each packed like MAKELONG.
#[repr(C)]
#[derive(Clone, Copy)]
struct NotifyIconIdentifier32 {
  magic: u32,
  message: u32,
  cb_size: u32,
  padding: u32,
  hwnd: u32,
  uid: u32,
  guid_item: GUID,
}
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
const WM_CHOC_REEMIT: u32 = WM_APP + 0x202;
const TIMER_TICK: usize = 1;
const TIMER_EXPLORER_RESTART: usize = 2;
const TIMER_EMIT: usize = 3;
const FORWARD_TIMEOUT_MS: u32 = 2000;

static ITEMS: LazyLock<Mutex<Vec<TrayItem>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static LAST_EMITTED: LazyLock<Mutex<Vec<TrayIcon>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static DONE: LazyLock<Mutex<Option<Receiver<()>>>> = LazyLock::new(|| Mutex::new(None));
/// Where each icon is on screen (id, (left, top, right, bottom) physical px), from the host's UI.
type IconRect = (String, (i32, i32, i32, i32));
static ICON_RECTS: Mutex<Vec<IconRect>> = Mutex::new(Vec::new());

thread_local! {
  static SELF_BROADCAST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn visible_icons() -> Vec<TrayIcon> {
  let mut icons = ITEMS
    .lock()
    .unwrap()
    .iter()
    .filter(|i| !i.hidden && !is_shell_icon(&i.exe_name()))
    .filter_map(|i| Some(TrayIcon { id: i.id(), key: i.key(), tooltip: i.tooltip.clone(), icon: i.icon.clone()? }))
    .collect::<Vec<_>>();
  crate::tray_order::sort_by_saved(&mut icons, &crate::tray_order::get(), |t| t.key.as_str());
  icons
}

/// The user reordered the icons in the flyout: `keys` are the visible icons' keys in the new
/// order. Saves it and sends the reordered list (`Event::TrayChanged`). Any thread.
pub fn set_tray_order(keys: Vec<String>) {
  crate::tray_order::set_visible(&keys);
  let h = TRAY_HWND.load(Ordering::SeqCst);
  if h != 0 {
    unsafe {
      let _ = PostMessageW(Some(hwnd(h)), WM_CHOC_REEMIT, WPARAM(0), LPARAM(0));
    }
  }
}

fn emit_if_changed() {
  let icons = visible_icons();
  let mut last = LAST_EMITTED.lock().unwrap();
  if *last != icons {
    *last = icons.clone();
    drop(last);
    crate::events::emit(crate::Event::TrayChanged(icons));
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

/// The window property of `Shell_TrayWnd` that holds the task band's window. `ITaskbarList`
/// (taskbar progress, thumbnail buttons, WPF's `TaskbarItemInfo`) reads it from the topmost
/// `Shell_TrayWnd`, which is this host: without it `HrInit` fails with E_NOTIMPL, and a WPF
/// window with a `TaskbarItemInfo` then dies of an unhandled exception (the splash of
/// Squirrel installers: TIDAL's setup failed while Choc ran).
const TASKBAND_PROP: PCWSTR = w!("TaskbandHWND");

/// Keeps the host's `TaskbandHWND` equal to explorer's. Cheap enough for every tick: it only
/// reads explorer's again when ours is missing or its window is gone (explorer restarted).
fn mirror_taskband(h: HWND) {
  unsafe {
    let ours = GetPropW(h, TASKBAND_PROP);
    if !ours.is_invalid() && IsWindow(Some(HWND(ours.0))).as_bool() {
      return;
    }
    let band = crate::taskbar::explorer_tray().map(|t| GetPropW(t, TASKBAND_PROP)).filter(|b| !b.is_invalid());
    match band {
      Some(b) => {
        let _ = SetPropW(h, TASKBAND_PROP, Some(b));
      }
      None if !ours.is_invalid() => {
        let _ = RemovePropW(h, TASKBAND_PROP);
      }
      None => {}
    }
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

/// The host's answer to a `Shell_NotifyIconGetRect` request; None when it does not know the icon
/// (explorer is asked then).
fn icon_rect_answer(req: &NotifyIconIdentifier32) -> Option<LRESULT> {
  if req.magic != SHELLTRAY_SIGNATURE {
    return None;
  }
  let owner = req.hwnd as i32 as isize;
  let id = ITEMS
    .lock()
    .unwrap()
    .iter()
    .find(|i| match i.guid {
      Some(g) if req.guid_item != GUID::zeroed() => g == req.guid_item,
      _ => req.guid_item == GUID::zeroed() && i.owner == owner && i.uid == req.uid,
    })
    .map(|i| i.id())?;
  let (l, t, r, b) = ICON_RECTS.lock().unwrap().iter().find(|(i, _)| *i == id).map(|(_, r)| *r)?;
  let packed = match req.message {
    1 => make_long(l as i16 as u16, t as i16 as u16),
    2 => make_long((r - l) as i16 as u16, (b - t) as i16 as u16),
    _ => return None,
  };
  Some(LRESULT(packed as i32 as isize))
}

/// The host's UI tells where the icons are (its flyout's cells, physical screen px), for
/// `Shell_NotifyIconGetRect`. Icons not listed are answered by explorer.
pub fn set_icon_rects(rects: Vec<(String, (i32, i32, i32, i32))>) {
  *ICON_RECTS.lock().unwrap() = rects;
}

fn handle_copydata(h: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  let cds = lparam.0 as *const COPYDATASTRUCT;
  let mut is_tray = false;
  if !cds.is_null() {
    let cds = unsafe { &*cds };
    if cds.dwData == 3 && !cds.lpData.is_null() && cds.cbData as usize >= size_of::<NotifyIconIdentifier32>() {
      let req: NotifyIconIdentifier32 = unsafe { std::ptr::read_unaligned(cds.lpData as *const NotifyIconIdentifier32) };
      if let Some(r) = icon_rect_answer(&req) {
        return r;
      }
    }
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
  let hide_autohide = !cds.is_null() && is_foreign_getstate(unsafe { &*cds });
  match forward(WM_COPYDATA, wparam, lparam) {
    Some(r) if hide_autohide => LRESULT(r.0 & !(ABS_AUTOHIDE as isize)),
    Some(r) => r,
    None => LRESULT(is_tray as isize),
  }
}

/// An `SHAppBarMessage(ABM_GETSTATE)` from another process while Choc hides the taskbar through
/// its forced auto-hide. shell32 sends AppBar messages to the topmost `Shell_TrayWnd` (us) as
/// WM_COPYDATA, dwData = 0: APPBARDATA3264 (40 bytes), then the message (offset 40) and the
/// caller's process id (offset 48, or 56 in the 64-byte layout). Electron apps, failing to find
/// an autohide AppBar (appbar.rs drops explorer's registration), still inset maximized windows by
/// a 1 px reveal strip when this reports ABS_AUTOHIDE and the taskbar sits on that edge; Choc
/// keeps the taskbar hidden, so the strip is a black line above its bar. Other apps are told the
/// taskbar is not auto-hide; Choc's own queries get the real state.
fn is_foreign_getstate(cds: &COPYDATASTRUCT) -> bool {
  const ABM_GETSTATE: u32 = 4;
  let len = cds.cbData as usize;
  if cds.dwData != 0 || cds.lpData.is_null() || len < 52 || !crate::taskbar::hides_autohide_from_apps() {
    return false;
  }
  let at = |off: usize| unsafe { std::ptr::read_unaligned((cds.lpData as *const u8).add(off) as *const u32) };
  // 64-byte layout (native 64-bit APPBARDATA, 8-byte hWnd): message at 48, pid at 56.
  // 56-byte layout (APPBARDATA3264, 4-byte hWnd): message at 40, pid at 48.
  let (msg, pid) = if len >= 64 && at(48) == ABM_GETSTATE { (at(48), at(56)) } else { (at(40), at(48)) };
  msg == ABM_GETSTATE && !crate::taskbar::is_own_pid(pid)
}

fn tick(h: HWND) {
  raise(h);
  mirror_taskband(h);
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
            crate::host::request_reregister();
          }
          _ => {}
        }
        LRESULT(0)
      }
      WM_CHOC_REEMIT => {
        emit_if_changed();
        LRESULT(0)
      }
      WM_CHOC_QUIT => {
        let _ = DestroyWindow(h);
        LRESULT(0)
      }
      WM_DESTROY => {
        let _ = RemovePropW(h, TASKBAND_PROP);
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
      // Someone else closing "the taskbar" must not end the tray host: DefWindowProc would
      // destroy it and the tray icons and taskbar enforcement would die for the session.
      // Choc's own shutdown destroys the window through WM_CHOC_QUIT, not WM_CLOSE.
      WM_CLOSE => LRESULT(0),
      // Commands other programs post to Shell_TrayWnd (minimize all, toggle desktop) belong to
      // explorer, which still implements them.
      WM_COMMAND => {
        if let Some(target) = crate::taskbar::explorer_tray() {
          let _ = PostMessageW(Some(target), WM_COMMAND, wparam, lparam);
        }
        LRESULT(0)
      }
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
      mirror_taskband(h);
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

pub fn get_tray_icons() -> Vec<TrayIcon> {
  visible_icons()
}

/// Last icon click: when, and the process that owns the icon. Its context menu or window takes
/// the foreground, which must not close the tray flyout of the host app.
static LAST_CLICK: Mutex<Option<(Instant, u32)>> = Mutex::new(None);

pub fn last_click() -> Option<(Instant, u32)> {
  *LAST_CLICK.lock().unwrap()
}

pub fn clear_last_click() {
  *LAST_CLICK.lock().unwrap() = None;
}

/// Remembers the process of a clicked icon.
fn note_click(pid: u32) {
  *LAST_CLICK.lock().unwrap() = Some((Instant::now(), pid));
}

fn make_long(lo: u16, hi: u16) -> u32 {
  (hi as u32) << 16 | lo as u32
}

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

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn only_the_shells_own_icons_are_dropped() {
    assert!(is_shell_icon("explorer.exe"));
    assert!(!is_shell_icon("onedrive.exe"));
    assert!(!is_shell_icon("securityhealthsystray.exe"));
    assert!(!is_shell_icon(""));
  }
}
