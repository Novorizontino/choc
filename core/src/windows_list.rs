//! Taskbar-style window enumeration, the WinEvent hook that keeps the UI in sync, and the
//! window commands.

use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{LazyLock, Mutex};

use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{
  AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
  QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_MOUSE, SendInput};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{
  BringWindowToTop, DispatchMessageW, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_CREATE,
  EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_UNCLOAKED,
  EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EnumChildWindows, EnumWindows,
  GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongPtrW, GetWindowTextLengthW,
  GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsZoomed, IsWindowVisible, KillTimer, MSG, PostMessageW, SW_MAXIMIZE, SW_MINIMIZE,
  SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, SetTimer, ShowWindowAsync, TranslateMessage, WINEVENT_OUTOFCONTEXT,
  WINEVENT_SKIPOWNPROCESS, WM_CLOSE, WM_TIMER, WS_CHILD, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PCWSTR, PWSTR, w};

use crate::{com_init, from_wide, hwnd_val, wide};

#[derive(Serialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AppWindow {
  pub hwnd: isize,
  pub title: String,
  pub exe: String,
  pub app_id: String,
  pub app_name: String,
  pub icon_key: String,
  pub is_active: bool,
  pub is_minimized: bool,
  /// HMONITOR of the monitor the window is on (the nearest one).
  pub monitor: isize,
  /// Z-order rank among the listed windows: 0 is the one in front.
  pub z: u32,
}

/// Details about the app a window belongs to (shared with pinned.rs).
pub struct AppInfo {
  pub exe: String,
  pub aumid: Option<String>,
  pub app_id: String,
  pub app_name: String,
  /// Icon file the window declares for itself (`RelaunchIconResource`, index stripped): Chromium
  /// web apps (PWAs) point it at the app's own .ico.
  pub relaunch_icon: Option<String>,
  /// True for UWP / packaged apps, which must be launched through shell:AppsFolder.
  pub packaged: bool,
}

const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
  fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
  pid: 5,
};
const PKEY_APP_USER_MODEL_RELAUNCH_ICON: PROPERTYKEY = PROPERTYKEY {
  fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
  pid: 3,
};
const PKEY_APP_USER_MODEL_RELAUNCH_NAME: PROPERTYKEY = PROPERTYKEY {
  fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
  pid: 4,
};

/// True for the AUMID of a Chromium web app (Chrome, Edge, Brave PWAs): `Chrome._crx_<id>...`.
/// Such windows run from the browser's exe but are a separate app.
pub fn is_web_app_id(app_id: &str) -> bool {
  app_id.contains("_crx_")
}

/// Chromium browsers whose windows can belong to a web app.
const BROWSER_EXES: [&str; 6] = ["msedge.exe", "chrome.exe", "brave.exe", "vivaldi.exe", "opera.exe", "chromium.exe"];

/// True for a web app window or pin: a `_crx_` AUMID, or a package AUMID (`name_hash!App`) on a
/// browser's exe. Edge gives each installed site its own package identity, so its PWAs carry no
/// `_crx_`; by exe alone they would all fall under the Edge pin.
pub fn is_web_app(app_id: &str, exe: &str) -> bool {
  if is_web_app_id(app_id) {
    return true;
  }
  let base = exe.rsplit('\\').next().unwrap_or(exe).to_ascii_lowercase();
  app_id.contains('!') && BROWSER_EXES.contains(&base.as_str())
}

/// `C:\x\app.ico,0` -> `C:\x\app.ico`; `@`-resource strings are not files.
fn icon_file(resource: &str) -> Option<String> {
  let r = resource.trim();
  if r.is_empty() || r.starts_with('@') {
    return None;
  }
  let path = match r.rsplit_once(',') {
    Some((p, idx)) if idx.trim().parse::<i32>().is_ok() => p,
    _ => r,
  };
  Some(path.trim().trim_matches('"').to_string()).filter(|p| !p.is_empty())
}

/// Last foreground window that does not belong to Choc.
static LAST_FG: AtomicIsize = AtomicIsize::new(0);
static NAME_CACHE: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static LAST_SNAPSHOT: LazyLock<Mutex<Vec<AppWindow>>> = LazyLock::new(|| Mutex::new(Vec::new()));

fn own_pid() -> u32 {
  unsafe { GetCurrentProcessId() }
}

fn window_pid(h: HWND) -> u32 {
  let mut pid = 0u32;
  unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
  pid
}

fn is_ours(h: HWND) -> bool {
  window_pid(h) == own_pid()
}

/// True for any window of the Choc process (bar, popups, settings, tray host).
pub fn is_own_window(h: HWND) -> bool {
  is_ours(h)
}

fn note_foreground(h: HWND) {
  if !h.is_invalid() && (!is_ours(h) || is_settings_window(h)) {
    LAST_FG.store(hwnd_val(h), Ordering::SeqCst);
  }
}

pub fn last_foreground() -> isize {
  LAST_FG.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------------------------------------
// Enumeration

fn is_taskbar_window(h: HWND) -> bool {
  unsafe {
    if !IsWindowVisible(h).as_bool() {
      return false;
    }
    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
    let app_window = ex & WS_EX_APPWINDOW.0 != 0;
    if ex & WS_EX_TOOLWINDOW.0 != 0 && !app_window {
      return false;
    }
    if ex & WS_EX_NOACTIVATE.0 != 0 && !app_window {
      return false;
    }
    if let Ok(owner) = GetWindow(h, GW_OWNER)
      && !owner.is_invalid() && !app_window {
        return false;
      }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4).is_ok() && cloaked != 0 {
      return false;
    }
    if GetWindowTextLengthW(h) == 0 {
      return false;
    }
    // Choc's own settings window is a normal app window and belongs in the list.
    !is_ours(h) || is_settings_window(h)
  }
}

fn is_settings_window(h: HWND) -> bool {
  let s = crate::host::settings_hwnd();
  s != 0 && s == hwnd_val(h)
}

fn window_title(h: HWND) -> String {
  unsafe {
    let len = GetWindowTextLengthW(h);
    if len <= 0 {
      return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let n = GetWindowTextW(h, &mut buf);
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
  }
}

pub fn process_path(pid: u32) -> Option<String> {
  unsafe {
    let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = vec![0u16; 1024];
    let mut size = buf.len() as u32;
    let r = QueryFullProcessImageNameW(proc, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size);
    let _ = CloseHandle(proc);
    r.ok()?;
    Some(String::from_utf16_lossy(&buf[..size as usize]))
  }
}

/// For ApplicationFrameHost windows, the pid of the hosted CoreWindow's process.
fn uwp_child_pid(h: HWND, host_pid: u32) -> Option<u32> {
  struct Ctx {
    host: u32,
    found: u32,
  }
  unsafe extern "system" fn cb(child: HWND, lp: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
    let pid = window_pid(child);
    if pid != 0 && pid != ctx.host {
      ctx.found = pid;
      return BOOL(0);
    }
    BOOL(1)
  }
  let mut ctx = Ctx { host: host_pid, found: 0 };
  unsafe {
    let _ = EnumChildWindows(Some(h), Some(cb), LPARAM(&mut ctx as *mut _ as isize));
  }
  (ctx.found != 0).then_some(ctx.found)
}

/// (AUMID, relaunch display name, relaunch icon file) a window declares.
fn window_props(h: HWND) -> (Option<String>, Option<String>, Option<String>) {
  com_init();
  unsafe {
    let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(h) else { return (None, None, None) };
    let name = read_string(&store, &PKEY_APP_USER_MODEL_RELAUNCH_NAME).filter(|n| !n.starts_with('@'));
    let icon = read_string(&store, &PKEY_APP_USER_MODEL_RELAUNCH_ICON).and_then(|r| icon_file(&r));
    (read_aumid(&store), name, icon)
  }
}

pub fn read_aumid(store: &IPropertyStore) -> Option<String> {
  read_string(store, &PKEY_APP_USER_MODEL_ID)
}

fn read_string(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
  unsafe {
    let mut pv = store.GetValue(key).ok()?;
    let s = PropVariantToStringAlloc(&pv).ok();
    let _ = PropVariantClear(&mut pv);
    let s = s?;
    let out = s.to_string().ok();
    CoTaskMemFree(Some(s.0 as *const _));
    out.filter(|s| !s.is_empty())
  }
}

/// FileDescription from version info, falling back to the exe stem.
pub fn app_name_for(exe: &str) -> String {
  if let Some(n) = NAME_CACHE.lock().unwrap().get(exe) {
    return n.clone();
  }
  let name = file_description(exe).unwrap_or_else(|| {
    std::path::Path::new(exe).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
  });
  NAME_CACHE.lock().unwrap().insert(exe.to_string(), name.clone());
  name
}

fn file_description(exe: &str) -> Option<String> {
  unsafe {
    let path = wide(exe);
    let size = GetFileVersionInfoSizeW(PCWSTR(path.as_ptr()), None);
    if size == 0 {
      return None;
    }
    let mut data = vec![0u8; size as usize];
    GetFileVersionInfoW(PCWSTR(path.as_ptr()), None, size, data.as_mut_ptr() as *mut _).ok()?;

    let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut len = 0u32;
    let mut langs: Vec<(u16, u16)> = Vec::new();
    if VerQueryValueW(data.as_ptr() as *const _, w!("\\VarFileInfo\\Translation"), &mut ptr, &mut len).as_bool()
      && !ptr.is_null()
    {
      let pairs = std::slice::from_raw_parts(ptr as *const u16, (len / 2) as usize);
      langs.extend(pairs.as_chunks::<2>().0.iter().map(|c| (c[0], c[1])));
    }
    langs.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);
    for (lang, cp) in langs {
      let sub = wide(&format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\FileDescription"));
      if VerQueryValueW(data.as_ptr() as *const _, PCWSTR(sub.as_ptr()), &mut ptr, &mut len).as_bool()
        && !ptr.is_null()
        && len > 0
      {
        let s = from_wide(std::slice::from_raw_parts(ptr as *const u16, len as usize));
        let s = s.trim().to_string();
        if !s.is_empty() {
          return Some(s);
        }
      }
    }
    None
  }
}

/// AUMID of a packaged process, from its package identity; `None` for an unpackaged one.
fn process_aumid(pid: u32) -> Option<String> {
  unsafe {
    let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let r = GetApplicationUserModelId(proc, &mut len, Some(PWSTR(buf.as_mut_ptr())));
    let _ = CloseHandle(proc);
    if r.is_err() {
      return None;
    }
    Some(from_wide(&buf)).filter(|s| !s.is_empty())
  }
}

static APPS_FOLDER_NAMES: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Display name of `shell:AppsFolder\<aumid>`, `None` when the shell knows no such app. Cached.
pub fn apps_folder_name(aumid: &str) -> Option<String> {
  if let Some(hit) = APPS_FOLDER_NAMES.lock().unwrap().get(aumid) {
    return hit.clone();
  }
  com_init();
  let name = unsafe {
    let w = wide(&format!("shell:AppsFolder\\{aumid}"));
    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None).ok().and_then(|item| {
      let p = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
      let s = p.to_string().ok();
      CoTaskMemFree(Some(p.0 as *const _));
      s
    })
  };
  APPS_FOLDER_NAMES.lock().unwrap().insert(aumid.to_string(), name.clone());
  name
}

pub fn app_info(h: HWND) -> AppInfo {
  let host_pid = window_pid(h);
  let mut app_pid = host_pid;
  let mut exe = process_path(host_pid).unwrap_or_default();
  let mut packaged = false;
  if exe.to_lowercase().ends_with("\\applicationframehost.exe") {
    packaged = true;
    if let Some(pid) = uwp_child_pid(h, host_pid) {
      app_pid = pid;
      if let Some(p) = process_path(pid) {
        exe = p;
      }
    }
  }
  let exe_lower = exe.to_lowercase();
  if exe_lower.contains("\\windowsapps\\") || exe_lower.contains("\\systemapps\\") {
    packaged = true;
  }
  // Explorer windows carry no explicit AUMID, but the shell (and the File Explorer pin) group
  // them under its implicit one; without this a pinned File Explorer gets a second icon.
  let (aumid, relaunch_name, relaunch_icon) = window_props(h);
  let aumid = aumid.or_else(|| {
    exe_lower.ends_with(r"\windows\explorer.exe").then(|| "Microsoft.Windows.Explorer".to_string())
  });
  // Packaged apps often declare no AUMID on their windows (Windows Terminal, WhatsApp, Apple
  // Music), or one of their own that the shell does not know (Electron apps in MSIX). Their
  // package AUMID is what shell:AppsFolder knows: what gives a pin its icon and launches it.
  let aumid = match (aumid, packaged.then(|| process_aumid(app_pid)).flatten()) {
    (Some(a), Some(p)) if a != p && apps_folder_name(&a).is_none() => Some(p),
    (a, p) => a.or(p),
  };
  let app_id = aumid.clone().unwrap_or_else(|| exe_lower.clone());
  let app_name = match relaunch_name {
    Some(n) => n,
    None => match aumid.as_deref().filter(|a| packaged || is_web_app(a, &exe_lower)).and_then(apps_folder_name) {
      Some(n) => n,
      None if exe.is_empty() => window_title(h),
      None => app_name_for(&exe),
    },
  };
  AppInfo { exe: exe_lower, aumid, app_id, app_name, relaunch_icon, packaged }
}

fn own_exe() -> Option<String> {
  static OWN: std::sync::LazyLock<Option<String>> = std::sync::LazyLock::new(|| {
    std::env::current_exe().ok().map(|p| p.to_string_lossy().to_lowercase())
  });
  OWN.clone()
}

/// iconKey for an app: see icons.rs for the format.
pub fn icon_key_for(info: &AppInfo, window: Option<isize>) -> String {
  // Choc's own windows (settings) use the icon compiled into Choc: the shell's icon cache can
  // keep serving an old icon for choc.exe long after the exe's icon changed.
  if !info.exe.is_empty() && Some(info.exe.as_str()) == own_exe().as_deref() {
    return "self:".into();
  }
  let mut parts = Vec::new();
  if let Some(a) = &info.aumid {
    parts.push(format!("aumid:{a}"));
  }
  // Before the exe: a PWA's exe is the browser, whose icon is not the app's.
  if let Some(i) = &info.relaunch_icon {
    parts.push(format!("path:{i}"));
  }
  if !info.exe.is_empty() && !info.packaged {
    parts.push(format!("path:{}", info.exe));
  }
  if let Some(h) = window
    && (parts.is_empty() || info.packaged) {
      parts.push(format!("hwnd:{h}"));
    }
  // Last resort for a packaged app whose AUMID the shell cannot draw: its exe's own icon.
  if !info.exe.is_empty() && info.packaged {
    parts.push(format!("path:{}", info.exe));
  }
  parts.join("|")
}

/// Arrival number of each window seen by `snapshot`, and the next number to give.
static ARRIVAL: LazyLock<Mutex<(HashMap<isize, u64>, u64)>> = LazyLock::new(|| Mutex::new((HashMap::new(), 0)));

/// EnumWindows lists windows in Z-order, which changes every time another window comes to the
/// front: sorted that way, the bar buttons swapped places when the user switched apps. Sort them
/// by when each window first appeared instead, like the Windows taskbar: new windows go last.
/// Windows that appear together are numbered back to front (the one in front is the newest).
fn keep_arrival_order(handles: &mut Vec<HWND>) {
  let Ok(mut guard) = ARRIVAL.lock() else { return };
  let (seen, next) = &mut *guard;
  let mut ids: Vec<isize> = handles.iter().map(|h| hwnd_val(*h)).collect();
  arrival_sort(seen, next, &mut ids);
  *handles = ids.into_iter().map(crate::hwnd).collect();
}

/// `ids` in Z-order (front first) -> sorted by arrival number, giving new ids the next numbers
/// back to front and forgetting ids that are gone.
fn arrival_sort(seen: &mut HashMap<isize, u64>, next: &mut u64, ids: &mut [isize]) {
  let live: std::collections::HashSet<isize> = ids.iter().copied().collect();
  seen.retain(|h, _| live.contains(h));
  for h in ids.iter().rev() {
    seen.entry(*h).or_insert_with(|| {
      *next += 1;
      *next
    });
  }
  ids.sort_by_key(|h| seen.get(h).copied().unwrap_or(u64::MAX));
}

/// HMONITOR of the monitor a window is on (the nearest one).
pub fn monitor_of(hwnd: isize) -> isize {
  use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
  unsafe { MonitorFromWindow(crate::hwnd(hwnd), MONITOR_DEFAULTTONEAREST) }.0 as isize
}

/// HMONITORs that show a maximized app window (visible, not minimized, not cloaked, so windows
/// of other virtual desktops don't count; same filter as the taskbar list, minus Choc's own).
/// One EnumWindows pass for all monitors.
pub fn maximized_monitors() -> Vec<isize> {
  unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
    let out = unsafe { &mut *(lp.0 as *mut Vec<isize>) };
    // is_taskbar_window already drops tool windows, the desktop and the taskbar (no title or tool style).
    if unsafe { IsZoomed(h).as_bool() && !IsIconic(h).as_bool() } && !is_ours(h) && is_taskbar_window(h) {
      let m = monitor_of(hwnd_val(h));
      if !out.contains(&m) {
        out.push(m);
      }
    }
    BOOL(1)
  }
  let mut out: Vec<isize> = Vec::new();
  unsafe {
    let _ = EnumWindows(Some(cb), LPARAM(&mut out as *mut _ as isize));
  }
  out
}

pub fn snapshot() -> Vec<AppWindow> {
  unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
    let list = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
    if is_taskbar_window(h) {
      list.push(h);
    }
    BOOL(1)
  }
  let mut handles: Vec<HWND> = Vec::new();
  unsafe {
    let _ = EnumWindows(Some(cb), LPARAM(&mut handles as *mut _ as isize));
  }
  let z_rank: HashMap<isize, u32> = handles.iter().enumerate().map(|(i, h)| (hwnd_val(*h), i as u32)).collect();
  keep_arrival_order(&mut handles);
  let fg = last_foreground();
  handles
    .into_iter()
    .map(|h| {
      let info = app_info(h);
      let v = hwnd_val(h);
      let monitor = monitor_of(v);
      let z = z_rank.get(&v).copied().unwrap_or(u32::MAX);
      AppWindow {
        hwnd: v,
        title: window_title(h),
        icon_key: icon_key_for(&info, Some(v)),
        exe: info.exe,
        app_id: info.app_id,
        app_name: info.app_name,
        is_active: v == fg,
        is_minimized: unsafe { IsIconic(h).as_bool() },
        monitor,
        z,
      }
    })
    .collect()
}

// ---------------------------------------------------------------------------------------------
// Event hook thread

const DEBOUNCE_MS: u32 = 60;
/// Quiet time after the foreground window moves or resizes before the bars re-check whether it
/// is fullscreen (going in or out of fullscreen moves the window several times).
const ZORDER_DEBOUNCE_MS: u32 = 150;

thread_local! {
  static TIMER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
  static ZTIMER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Re-checks the bars' z-order once the foreground window settles. A foreground change alone was
/// not enough: a video or game leaving fullscreen (or a window maximizing) keeps the foreground,
/// and the bar stayed behind the now maximized window until the user switched apps. The check
/// right on the foreground event can also see the window halfway through such a change.
fn schedule_zorder() {
  ZTIMER.with(|t| {
    let old = t.replace(0);
    if old != 0 {
      unsafe {
        let _ = KillTimer(None, old);
      }
    }
    t.set(unsafe { SetTimer(None, 0, ZORDER_DEBOUNCE_MS, None) });
  });
}

unsafe extern "system" fn win_event(
  _hook: HWINEVENTHOOK,
  event: u32,
  h: HWND,
  id_object: i32,
  id_child: i32,
  _thread: u32,
  _time: u32,
) {
  if id_object != 0 /* OBJID_WINDOW */ || id_child != 0 /* CHILDID_SELF */ || h.is_invalid() {
    return;
  }
  if event == EVENT_OBJECT_LOCATIONCHANGE {
    if h == unsafe { GetForegroundWindow() } {
      schedule_zorder();
    }
    return;
  }
  if event == EVENT_SYSTEM_FOREGROUND || event == EVENT_OBJECT_UNCLOAKED {
    crate::startguard::on_window_shown(h);
  }
  if event == EVENT_SYSTEM_FOREGROUND {
    note_foreground(h);
    crate::host::request_zorder();
    schedule_zorder();
  } else if event != EVENT_OBJECT_DESTROY {
    // Ignore child windows (very noisy); destroyed windows can't be inspected.
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    if style & WS_CHILD.0 != 0 {
      return;
    }
  }
  schedule_refresh();
}

fn schedule_refresh() {
  TIMER.with(|t| {
    if t.get() == 0 {
      t.set(unsafe { SetTimer(None, 0, DEBOUNCE_MS, None) });
    }
  });
}

fn refresh() {
  let snap = snapshot();
  let mut last = LAST_SNAPSHOT.lock().unwrap();
  if *last != snap {
    *last = snap.clone();
    drop(last);
    crate::events::emit(crate::Event::WindowsChanged(snap));
  }
}

pub fn start() {
  std::thread::Builder::new()
    .name("choc-winevents".into())
    .spawn(|| unsafe {
      com_init();
      note_foreground(GetForegroundWindow());
      let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
      for (min, max) in [
        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
        (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
        (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
      ] {
        SetWinEventHook(min, max, None, Some(win_event), 0, 0, flags);
      }
      refresh();
      let mut msg = MSG::default();
      while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        if msg.message == WM_TIMER && msg.hwnd.is_invalid() {
          let zid = ZTIMER.with(|t| t.get());
          if zid != 0 && msg.wParam.0 == zid {
            ZTIMER.with(|t| t.set(0));
            let _ = KillTimer(None, zid);
            crate::host::request_zorder();
            // The foreground window stopped moving: it may now be on another monitor, whose
            // menu bar names the app in front there.
            refresh();
            continue;
          }
          let id = TIMER.with(|t| t.replace(0));
          if id != 0 {
            let _ = KillTimer(None, id);
          }
          refresh();
          continue;
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
      }
    })
    .expect("failed to start window event thread");
}

// ---------------------------------------------------------------------------------------------
// Commands

/// Blocking.
pub fn get_windows() -> Vec<AppWindow> {
  let snap = snapshot();
  *LAST_SNAPSHOT.lock().unwrap() = snap.clone();
  snap
}

/// Brings a window to the foreground despite the foreground lock.
pub fn force_foreground(h: HWND) {
  unsafe {
    if SetForegroundWindow(h).as_bool() && GetForegroundWindow() == h {
      return;
    }
    // A synthetic (empty) mouse input makes us the process that received the last input,
    // which lets SetForegroundWindow succeed (the trick PowerToys uses).
    let input = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
    SendInput(&[input], size_of::<INPUT>() as i32);
    if SetForegroundWindow(h).as_bool() && GetForegroundWindow() == h {
      return;
    }
    // Last resort: share input state with the current foreground thread.
    let fg = GetForegroundWindow();
    let fg_thread = GetWindowThreadProcessId(fg, None);
    let me = GetCurrentThreadId();
    let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
    let _ = BringWindowToTop(h);
    let _ = SetForegroundWindow(h);
    if attached {
      let _ = AttachThreadInput(me, fg_thread, false);
    }
  }
}

fn focus(h: HWND) {
  unsafe {
    if IsIconic(h).as_bool() {
      let _ = ShowWindowAsync(h, SW_RESTORE);
    }
  }
  force_foreground(h);
  LAST_FG.store(hwnd_val(h), Ordering::SeqCst);
}

pub fn toggle_window(hwnd: isize) -> Result<(), String> {
  let h = crate::hwnd(hwnd);
  unsafe {
    if !IsWindow(Some(h)).as_bool() {
      return Err("window no longer exists".into());
    }
    let minimized = IsIconic(h).as_bool();
    // "Already active" is the real foreground window. LAST_FG only stands in for it while a
    // Choc window other than the settings holds the foreground (a popup): Choc's own windows
    // send no foreground events, so with the settings in front LAST_FG is stale, and the click
    // must bring the app back instead of minimizing it.
    let fg = GetForegroundWindow();
    let choc_popup_in_front = !fg.is_invalid() && is_ours(fg) && !is_settings_window(fg);
    if !minimized && (fg == h || (choc_popup_in_front && last_foreground() == hwnd)) {
      let _ = ShowWindowAsync(h, SW_MINIMIZE);
    } else {
      focus(h);
    }
  }
  Ok(())
}

pub fn focus_window(hwnd: isize) {
  focus(crate::hwnd(hwnd));
}

pub fn minimize_window(hwnd: isize) {
  unsafe {
    let _ = ShowWindowAsync(crate::hwnd(hwnd), SW_MINIMIZE);
  }
}

/// Restores the window from minimized or maximized, without bringing it to the front.
pub fn restore_window(hwnd: isize) {
  unsafe {
    let _ = ShowWindowAsync(crate::hwnd(hwnd), SW_RESTORE);
  }
}

/// Whether the window is minimized.
pub fn is_minimized(hwnd: isize) -> bool {
  unsafe { IsIconic(crate::hwnd(hwnd)).as_bool() }
}

/// Whether the window is maximized.
pub fn is_maximized(hwnd: isize) -> bool {
  unsafe { IsZoomed(crate::hwnd(hwnd)).as_bool() }
}

/// Maximizes the window, or restores it when it already is maximized.
pub fn toggle_maximize(hwnd: isize) {
  let cmd = if is_maximized(hwnd) { SW_RESTORE } else { SW_MAXIMIZE };
  unsafe {
    let _ = ShowWindowAsync(crate::hwnd(hwnd), cmd);
  }
}

/// The arguments that make Explorer open the folder of `path` with the file selected.
pub fn select_args(path: &str) -> String {
  format!("/select,\"{path}\"")
}

/// Opens Explorer on the folder of `path` with the file selected. Blocking.
pub fn reveal_in_folder(path: &str) -> Result<(), String> {
  crate::shellexec::open("explorer.exe", Some(&select_args(path)), None).map_err(|e| e.to_string())
}

pub fn close_window(hwnd: isize) {
  unsafe {
    let _ = PostMessageW(Some(crate::hwnd(hwnd)), WM_CLOSE, WPARAM(0), LPARAM(0));
  }
}

/// Starts an exe, a .lnk or `shell:AppsFolder\<AUMID>`.
/// Blocking.
pub fn launch(target: String) -> Result<(), String> {
  com_init();
  let run = launch_plan(&target, read_lnk);
  // As Explorer's child (not Choc's), like the real taskbar.
  match crate::shellexec::open(&run.file, run.args.as_deref(), run.dir.as_deref()) {
    Ok(()) => return Ok(()),
    Err(e) => log::info!("launch via Explorer failed ({e}); starting {target} directly"),
  }
  let (file, params) = if run.file.to_lowercase().starts_with("shell:") {
    ("explorer.exe".to_string(), Some(run.file.clone()))
  } else {
    (run.file.clone(), run.args.clone())
  };
  let file_w = wide(&file);
  let params_w = params.as_deref().map(wide);
  let dir_w = run.dir.as_deref().map(wide);
  crate::allow_foreground();
  let r = unsafe {
    ShellExecuteW(
      None,
      w!("open"),
      PCWSTR(file_w.as_ptr()),
      params_w.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
      dir_w.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
      SW_SHOWNORMAL,
    )
  };
  if r.0 as isize > 32 { Ok(()) } else { Err(format!("ShellExecute failed ({}) for {target}", r.0 as isize)) }
}

/// What `launch` hands to the shell: the file, its arguments and the folder to start in.
#[derive(Debug, PartialEq)]
pub struct LaunchPlan {
  pub file: String,
  pub args: Option<String>,
  pub dir: Option<String>,
}

/// A shortcut's target path, arguments and "Start in" folder (each may be empty).
pub struct LnkInfo {
  pub path: String,
  pub args: String,
  pub dir: String,
}

/// Plans a launch so that programs start in their own folder. Without one, the program gets the
/// shell's current folder (System32 for Explorer), and apps that load their files by relative
/// path (OBS: `locale/en-US.ini` next to `obs64.exe`) fail to start. The taskbar's own shortcuts
/// set "Start in", but a pin made from a running window holds the bare exe, and some pinned
/// shortcuts leave the folder empty:
/// - an exe path: started in its folder;
/// - a .lnk with no "Start in" whose target is an exe: that exe with the shortcut's arguments,
///   in the exe's folder;
/// - anything else (a .lnk with its folder, `shell:` and other URIs, documents): unchanged.
pub fn launch_plan(target: &str, read_lnk: impl Fn(&str) -> Option<LnkInfo>) -> LaunchPlan {
  let unchanged = || LaunchPlan { file: target.to_string(), args: None, dir: None };
  let lower = target.to_lowercase();
  if lower.ends_with(".exe") {
    return match parent_dir(target) {
      Some(dir) => LaunchPlan { file: target.to_string(), args: None, dir: Some(dir) },
      None => unchanged(),
    };
  }
  if lower.ends_with(".lnk")
    && let Some(lnk) = read_lnk(target)
    && lnk.dir.trim().is_empty()
    && lnk.path.to_lowercase().ends_with(".exe")
    && let Some(dir) = parent_dir(&lnk.path)
  {
    let args = Some(lnk.args).filter(|a| !a.trim().is_empty());
    return LaunchPlan { file: lnk.path, args, dir: Some(dir) };
  }
  unchanged()
}

/// The folder of an absolute path (`C:\a\b.exe` -> `C:\a`), None for a bare name.
fn parent_dir(path: &str) -> Option<String> {
  let p = std::path::Path::new(path);
  if !p.is_absolute() {
    return None;
  }
  p.parent().map(|d| d.to_string_lossy().into_owned()).filter(|d| !d.is_empty())
}

/// Reads a shortcut (None when it cannot be loaded).
pub fn read_lnk(lnk: &str) -> Option<LnkInfo> {
  use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
  use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
  use windows::core::Interface;
  com_init();
  unsafe {
    let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
    let pf: IPersistFile = link.cast().ok()?;
    let w = wide(lnk);
    pf.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
    let mut path = [0u16; 1024];
    let _ = link.GetPath(&mut path, std::ptr::null_mut(), 0);
    let mut args = [0u16; 2048];
    let _ = link.GetArguments(&mut args);
    let mut dir = [0u16; 1024];
    let _ = link.GetWorkingDirectory(&mut dir);
    Some(LnkInfo { path: from_wide(&path), args: from_wide(&args), dir: from_wide(&dir) })
  }
}

// ---------------------------------------------------------------------------------------------
// End task, run as administrator

/// Processes "Finalizar tarefa" never ends: the shell and the hosts other apps' windows share
/// (ending ApplicationFrameHost would close every UWP window), and Windows' own core processes.
const PROTECTED_EXES: [&str; 14] = [
  "explorer.exe",
  "applicationframehost.exe",
  "dwm.exe",
  "csrss.exe",
  "winlogon.exe",
  "wininit.exe",
  "services.exe",
  "lsass.exe",
  "smss.exe",
  "svchost.exe",
  "sihost.exe",
  "shellexperiencehost.exe",
  "startmenuexperiencehost.exe",
  "textinputhost.exe",
];

/// The processes to end for windows whose (pid, exe) are `procs`: each once, never `own` (Choc)
/// nor a protected one.
pub fn end_task_plan(procs: &[(u32, String)], own: u32) -> Vec<u32> {
  let mut out: Vec<u32> = Vec::new();
  for (pid, exe) in procs {
    let base = exe.rsplit('\\').next().unwrap_or(exe).to_ascii_lowercase();
    if *pid != 0 && *pid != own && !PROTECTED_EXES.contains(&base.as_str()) && !out.contains(pid) {
      out.push(*pid);
    }
  }
  out
}

/// The pid of the CoreWindow of the packaged app `aumid`. A minimized UWP app's CoreWindow leaves
/// its ApplicationFrameHost frame (it becomes a cloaked top-level window), so the frame has no
/// child of the app's process to find it by.
fn core_window_pid(aumid: &str) -> Option<u32> {
  struct Ctx<'a> {
    aumid: &'a str,
    found: u32,
  }
  unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    if String::from_utf16_lossy(&buf[..n.max(0) as usize]) == "Windows.UI.Core.CoreWindow" {
      let pid = window_pid(h);
      if process_aumid(pid).is_some_and(|a| a.eq_ignore_ascii_case(ctx.aumid)) {
        ctx.found = pid;
        return BOOL(0);
      }
    }
    BOOL(1)
  }
  let mut ctx = Ctx { aumid, found: 0 };
  unsafe {
    let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
  }
  (ctx.found != 0).then_some(ctx.found)
}

/// The process behind window `hwnd` of app `app_id` and its exe: for a UWP frame, the app's own
/// process (None when it can't be found: the frame host itself is never the answer).
fn app_process(hwnd: isize, app_id: &str) -> Option<(u32, String)> {
  let h = crate::hwnd(hwnd);
  let host = window_pid(h);
  let exe = process_path(host).unwrap_or_default();
  if !exe.to_ascii_lowercase().ends_with("\\applicationframehost.exe") {
    return Some((host, exe));
  }
  let pid = uwp_child_pid(h, host).or_else(|| core_window_pid(app_id))?;
  Some((pid, process_path(pid).unwrap_or_default()))
}

/// "Finalizar tarefa": ends the processes of the windows `hwnds` of app `app_id` at once, like
/// the taskbar's End task (no WM_CLOSE first). Processes Choc can't open (elevated, system) and
/// the protected ones are left alone. Returns how many were ended. Blocking.
pub fn end_task(hwnds: &[isize], app_id: &str) -> usize {
  use windows::Win32::System::Threading::{PROCESS_TERMINATE, TerminateProcess};
  let procs: Vec<(u32, String)> = hwnds.iter().filter_map(|h| app_process(*h, app_id)).collect();
  let mut ended = 0;
  for pid in end_task_plan(&procs, own_pid()) {
    let Ok(p) = (unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }) else {
      log::info!("[windows] end task: can't open process {pid}");
      continue;
    };
    if unsafe { TerminateProcess(p, 1) }.is_ok() {
      ended += 1;
    }
    unsafe {
      let _ = CloseHandle(p);
    }
  }
  ended
}

/// Whether "Finalizar tarefa" could end at least one process of these windows (not only shell
/// or protected processes). Cheap: no handle opened beyond a query.
pub fn can_end_task(hwnds: &[isize], app_id: &str) -> bool {
  let procs: Vec<(u32, String)> = hwnds.iter().filter_map(|h| app_process(*h, app_id)).collect();
  !end_task_plan(&procs, own_pid()).is_empty()
}

/// "Executar como administrador": starts `exe` elevated (the consent prompt shows). Blocking.
pub fn run_as_admin(exe: &str) -> Result<(), String> {
  let dir = parent_dir(exe);
  if crate::shellexec::open_verb(exe, None, dir.as_deref(), "runas").is_ok() {
    return Ok(());
  }
  let file = wide(exe);
  let dir_w = dir.as_deref().map(wide);
  crate::allow_foreground();
  let r = unsafe {
    ShellExecuteW(
      None,
      w!("runas"),
      PCWSTR(file.as_ptr()),
      PCWSTR::null(),
      dir_w.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
      SW_SHOWNORMAL,
    )
  };
  if r.0 as isize > 32 { Ok(()) } else { Err(format!("ShellExecute runas failed ({})", r.0 as isize)) }
}

#[cfg(test)]
mod tests {
  #[test]
  fn window_order_ignores_z_order_changes() {
    let mut seen = std::collections::HashMap::new();
    let mut next = 0;
    let sorted = |seen: &mut _, next: &mut _, z: &[isize]| {
      let mut ids = z.to_vec();
      super::arrival_sort(seen, next, &mut ids);
      ids
    };
    // First look: back to front is oldest to newest.
    assert_eq!(sorted(&mut seen, &mut next, &[3, 2, 1]), [1, 2, 3]);
    // Bringing 1 to the front, then 2, changes nothing.
    assert_eq!(sorted(&mut seen, &mut next, &[1, 3, 2]), [1, 2, 3]);
    assert_eq!(sorted(&mut seen, &mut next, &[2, 1, 3]), [1, 2, 3]);
    // A new window goes last; a closed one leaves no gap.
    assert_eq!(sorted(&mut seen, &mut next, &[4, 2, 3]), [2, 3, 4]);
  }

  #[test]
  fn icon_file_strips_the_index() {
    assert_eq!(super::icon_file(r"C:\a b\app.ico,0").as_deref(), Some(r"C:\a b\app.ico"));
    assert_eq!(super::icon_file(r"C:\x\app.ico").as_deref(), Some(r"C:\x\app.ico"));
    assert_eq!(super::icon_file("@shell32.dll,-21"), None);
    assert_eq!(super::icon_file(""), None);
  }

  #[test]
  fn web_app_ids() {
    assert!(super::is_web_app_id("Chrome._crx_abcdef.UserData.Profile1"));
    assert!(!super::is_web_app_id("Chrome"));
    let edge = r"c:\program files (x86)\microsoft\edge\application\msedge.exe";
    assert!(super::is_web_app("www.youtube.com-54E21B02_pd8mbgmqs65xy!App", edge));
    assert!(super::is_web_app("MSEdge._crx_abcdef", edge));
    assert!(!super::is_web_app("MSEdge", edge));
    assert!(!super::is_web_app("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", r"c:\x\calc.exe"));
  }

  #[test]
  fn end_task_skips_choc_the_shell_and_duplicates() {
    let procs = vec![
      (10, r"C:\apps\a.exe".to_string()),
      (10, r"C:\apps\a.exe".to_string()),
      (11, r"C:\Windows\explorer.exe".to_string()),
      (12, r"C:\Windows\System32\ApplicationFrameHost.exe".to_string()),
      (99, r"C:\choc\choc.exe".to_string()),
      (0, String::new()),
      (13, r"C:\apps\B.EXE".to_string()),
    ];
    assert_eq!(super::end_task_plan(&procs, 99), [10, 13]);
  }

  #[test]
  fn select_args_quotes_the_path() {
    assert_eq!(super::select_args(r"C:\Program Files\x.exe"), r#"/select,"C:\Program Files\x.exe""#);
  }

  use super::*;

  fn lnk(path: &str, args: &str, dir: &str) -> Option<LnkInfo> {
    Some(LnkInfo { path: path.into(), args: args.into(), dir: dir.into() })
  }

  #[test]
  fn an_exe_starts_in_its_own_folder() {
    let p = launch_plan(r"C:\Program Files\obs-studio\bin\64bit\obs64.exe", |_| None);
    assert_eq!(p.dir.as_deref(), Some(r"C:\Program Files\obs-studio\bin\64bit"));
    assert_eq!(p.file, r"C:\Program Files\obs-studio\bin\64bit\obs64.exe");
    // A bare name has no folder to start in.
    assert_eq!(launch_plan("notepad.exe", |_| None).dir, None);
  }

  #[test]
  fn a_shortcut_without_start_in_runs_its_exe_in_the_exe_folder() {
    let p = launch_plan(r"C:\pins\OBS Studio.lnk", |_| lnk(r"C:\obs\bin\64bit\obs64.exe", "--minimize-to-tray", ""));
    assert_eq!(
      p,
      LaunchPlan {
        file: r"C:\obs\bin\64bit\obs64.exe".into(),
        args: Some("--minimize-to-tray".into()),
        dir: Some(r"C:\obs\bin\64bit".into()),
      }
    );
  }

  #[test]
  fn other_targets_are_left_to_the_shell() {
    // A shortcut with its own folder keeps everything it sets (also elevation, window state).
    let p = launch_plan(r"C:\pins\OBS.lnk", |_| lnk(r"C:\obs\obs64.exe", "", r"C:\obs"));
    assert_eq!(p, LaunchPlan { file: r"C:\pins\OBS.lnk".into(), args: None, dir: None });
    // A shortcut to something that is not an exe, or one that cannot be read.
    assert_eq!(launch_plan(r"C:\pins\Doc.lnk", |_| lnk(r"C:\d\a.pdf", "", "")).file, r"C:\pins\Doc.lnk");
    assert_eq!(launch_plan(r"C:\pins\Gone.lnk", |_| None).file, r"C:\pins\Gone.lnk");
    for t in [r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", "ms-settings:", "https://example.com"] {
      assert_eq!(launch_plan(t, |_| None), LaunchPlan { file: t.into(), args: None, dir: None });
    }
  }
}
