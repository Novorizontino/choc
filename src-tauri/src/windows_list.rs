//! Taskbar-style window enumeration, the WinEvent hook that keeps the UI in sync, and the
//! window commands.

use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{LazyLock, Mutex};

use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{
  AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
  QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_MOUSE, SendInput};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
  BringWindowToTop, DispatchMessageW, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_CREATE,
  EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_UNCLOAKED,
  EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EnumChildWindows, EnumWindows,
  GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongPtrW, GetWindowTextLengthW,
  GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, KillTimer, MSG, PostMessageW, SW_MINIMIZE,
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
}

/// Details about the app a window belongs to (shared with pinned.rs).
pub struct AppInfo {
  pub exe: String,
  pub aumid: Option<String>,
  pub app_id: String,
  pub app_name: String,
  /// True for UWP / packaged apps, which must be launched through shell:AppsFolder.
  pub packaged: bool,
}

const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
  fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
  pid: 5,
};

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
  let s = crate::popups::settings_hwnd();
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

pub fn window_aumid(h: HWND) -> Option<String> {
  com_init();
  unsafe {
    let store: IPropertyStore = SHGetPropertyStoreForWindow(h).ok()?;
    read_aumid(&store)
  }
}

pub fn read_aumid(store: &IPropertyStore) -> Option<String> {
  unsafe {
    let mut pv = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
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

pub fn app_info(h: HWND) -> AppInfo {
  let host_pid = window_pid(h);
  let mut exe = process_path(host_pid).unwrap_or_default();
  let mut packaged = false;
  if exe.to_lowercase().ends_with("\\applicationframehost.exe") {
    packaged = true;
    if let Some(p) = uwp_child_pid(h, host_pid).and_then(process_path) {
      exe = p;
    }
  }
  let exe_lower = exe.to_lowercase();
  if exe_lower.contains("\\windowsapps\\") || exe_lower.contains("\\systemapps\\") {
    packaged = true;
  }
  // Explorer windows carry no explicit AUMID, but the shell (and the File Explorer pin) group
  // them under its implicit one; without this a pinned File Explorer gets a second icon.
  let aumid = window_aumid(h).or_else(|| {
    exe_lower.ends_with(r"\windows\explorer.exe").then(|| "Microsoft.Windows.Explorer".to_string())
  });
  let app_id = aumid.clone().unwrap_or_else(|| exe_lower.clone());
  let app_name = if exe.is_empty() { window_title(h) } else { app_name_for(&exe) };
  AppInfo { exe: exe_lower, aumid, app_id, app_name, packaged }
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
  if !info.exe.is_empty() && !info.packaged {
    parts.push(format!("path:{}", info.exe));
  }
  if let Some(h) = window
    && (parts.is_empty() || info.packaged) {
      parts.push(format!("hwnd:{h}"));
    }
  parts.join("|")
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
  let fg = last_foreground();
  handles
    .into_iter()
    .map(|h| {
      let info = app_info(h);
      let v = hwnd_val(h);
      AppWindow {
        hwnd: v,
        title: window_title(h),
        icon_key: icon_key_for(&info, Some(v)),
        exe: info.exe,
        app_id: info.app_id,
        app_name: info.app_name,
        is_active: v == fg,
        is_minimized: unsafe { IsIconic(h).as_bool() },
      }
    })
    .collect()
}

// ---------------------------------------------------------------------------------------------
// Event hook thread

const DEBOUNCE_MS: u32 = 60;

thread_local! {
  static TIMER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
  if event == EVENT_SYSTEM_FOREGROUND || event == EVENT_OBJECT_UNCLOAKED {
    crate::startguard::on_window_shown(h);
  }
  if event == EVENT_SYSTEM_FOREGROUND {
    note_foreground(h);
    crate::appbar::request_zorder();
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
    crate::emit("windows-changed", snap);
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
        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
      ] {
        SetWinEventHook(min, max, None, Some(win_event), 0, 0, flags);
      }
      refresh();
      let mut msg = MSG::default();
      while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        if msg.message == WM_TIMER && msg.hwnd.is_invalid() {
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

#[tauri::command]
pub async fn get_windows() -> Vec<AppWindow> {
  let snap = tauri::async_runtime::spawn_blocking(snapshot).await.unwrap_or_default();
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

#[tauri::command]
pub fn toggle_window(hwnd: isize) -> Result<(), String> {
  let h = crate::hwnd(hwnd);
  unsafe {
    if !IsWindow(Some(h)).as_bool() {
      return Err("window no longer exists".into());
    }
    let minimized = IsIconic(h).as_bool();
    if !minimized && (last_foreground() == hwnd || GetForegroundWindow() == h) {
      let _ = ShowWindowAsync(h, SW_MINIMIZE);
    } else {
      focus(h);
    }
  }
  Ok(())
}

#[tauri::command]
pub fn focus_window(hwnd: isize) {
  focus(crate::hwnd(hwnd));
}

#[tauri::command]
pub fn minimize_window(hwnd: isize) {
  unsafe {
    let _ = ShowWindowAsync(crate::hwnd(hwnd), SW_MINIMIZE);
  }
}

#[tauri::command]
pub fn close_window(hwnd: isize) {
  unsafe {
    let _ = PostMessageW(Some(crate::hwnd(hwnd)), WM_CLOSE, WPARAM(0), LPARAM(0));
  }
}

/// Starts an exe, a .lnk or `shell:AppsFolder\<AUMID>`.
#[tauri::command]
pub async fn launch(target: String) -> Result<(), String> {
  tauri::async_runtime::spawn_blocking(move || {
    com_init();
    // As Explorer's child (not Choc's), like the real taskbar.
    match crate::shellexec::open(&target, None) {
      Ok(()) => return Ok(()),
      Err(e) => log::info!("launch via Explorer failed ({e}); starting {target} directly"),
    }
    let (file, params) = if target.to_lowercase().starts_with("shell:") {
      ("explorer.exe".to_string(), Some(target.clone()))
    } else {
      (target.clone(), None)
    };
    let file_w = wide(&file);
    let params_w = params.as_deref().map(wide);
    let r = unsafe {
      ShellExecuteW(
        None,
        w!("open"),
        PCWSTR(file_w.as_ptr()),
        params_w.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        PCWSTR::null(),
        SW_SHOWNORMAL,
      )
    };
    if r.0 as isize > 32 { Ok(()) } else { Err(format!("ShellExecute failed ({}) for {target}", r.0 as isize)) }
  })
  .await
  .map_err(|e| e.to_string())?
}
