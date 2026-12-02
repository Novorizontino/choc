//! Data behind the launcher: installed apps (shell:AppsFolder), file search (Windows Search
//! index through ADO), reveal-in-Explorer and power actions.

use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::Win32::Foundation::{HANDLE, LUID};
use windows::Win32::Security::{
  AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME,
  TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Com::{
  CLSCTX_INPROC_SERVER, CLSIDFromProgID, CoCreateInstance, CoTaskMemFree, DISPATCH_FLAGS, DISPATCH_METHOD,
  DISPATCH_PROPERTYGET, DISPPARAMS, IDispatch,
};
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Shutdown::{EWX_LOGOFF, ExitWindowsEx, LockWorkStation, SHUTDOWN_REASON};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
  BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItem2, SHCreateItemFromParsingName, KF_FLAG_DEFAULT, SHGetKnownFolderItem, SIGDN,
  SIGDN_NORMALDISPLAY, SIGDN_DESKTOPABSOLUTEPARSING,
};
use windows::core::{BSTR, GUID, PCWSTR};

use crate::com_init;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LaunchItem {
  pub id: String,
  pub name: String,
  pub target: String,
  pub icon_key: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FileItem {
  pub name: String,
  pub path: String,
  pub is_dir: bool,
  pub icon_key: String,
}

// --- Apps ------------------------------------------------------------------------------------

struct AppCache {
  at: Instant,
  items: Vec<LaunchItem>,
}

static APPS: LazyLock<Mutex<Option<AppCache>>> = LazyLock::new(|| Mutex::new(None));
static REFRESHING: AtomicBool = AtomicBool::new(false);
const APPS_MAX_AGE: Duration = Duration::from_secs(60);

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
  unsafe {
    let p = item.GetDisplayName(kind).ok()?;
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as *const _));
    s
  }
}

fn is_junk(name: &str) -> bool {
  let n = name.to_lowercase();
  ["uninstall", "desinstalar", "désinstaller", "deinstall"].iter().any(|w| n.contains(w))
}

fn enumerate_apps() -> windows::core::Result<Vec<LaunchItem>> {
  com_init();
  let folder: IShellItem = unsafe { SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)? };
  let items: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems)? };
  let mut out: Vec<LaunchItem> = Vec::new();
  let mut seen = std::collections::HashSet::new();
  loop {
    let mut batch: [Option<IShellItem>; 32] = Default::default();
    let mut fetched = 0u32;
    if unsafe { items.Next(&mut batch, Some(&mut fetched)) }.is_err() || fetched == 0 {
      break;
    }
    for item in batch.iter().take(fetched as usize).flatten() {
      let (Some(name), Some(id)) = (display_name(item, SIGDN_NORMALDISPLAY), display_name(item, SIGDN_DESKTOPABSOLUTEPARSING))
      else {
        continue;
      };
      if name.trim().is_empty() || is_junk(&name) || !seen.insert(id.to_lowercase()) {
        continue;
      }
      out.push(LaunchItem {
        target: format!("shell:AppsFolder\\{id}"),
        icon_key: format!("aumid:{id}"),
        id,
        name,
      });
    }
  }
  out.sort_by_cached_key(|a| a.name.to_lowercase());
  Ok(out)
}

fn refresh_apps() -> Vec<LaunchItem> {
  match enumerate_apps() {
    Ok(items) => {
      *APPS.lock().unwrap() = Some(AppCache { at: Instant::now(), items: items.clone() });
      items
    }
    Err(e) => {
      log::warn!("listing shell:AppsFolder failed: {e}");
      APPS.lock().unwrap().as_ref().map(|c| c.items.clone()).unwrap_or_default()
    }
  }
}

/// Blocking on the first call (enumerates the Apps folder); later calls return the cache and
/// refresh it in the background when stale.
pub fn list_apps() -> Vec<LaunchItem> {
  let cached = APPS.lock().unwrap().as_ref().map(|c| (c.at.elapsed() > APPS_MAX_AGE, c.items.clone()));
  match cached {
    Some((stale, items)) => {
      if stale && !REFRESHING.swap(true, Ordering::SeqCst) {
        std::thread::spawn(|| {
          refresh_apps();
          REFRESHING.store(false, Ordering::SeqCst);
        });
      }
      items
    }
    None => refresh_apps(),
  }
}

// --- File search (Windows Search via ADO) ---------------------------------------------------

const LOCALE_USER_DEFAULT: u32 = 0x0400;

fn dispid(obj: &IDispatch, name: &str) -> windows::core::Result<i32> {
  let w = crate::wide(name);
  let names = [PCWSTR(w.as_ptr())];
  let mut id = 0i32;
  unsafe { obj.GetIDsOfNames(&GUID::zeroed(), names.as_ptr(), 1, LOCALE_USER_DEFAULT, &mut id)? };
  Ok(id)
}

/// Late-bound call: `args` in natural order.
fn invoke(obj: &IDispatch, name: &str, flags: DISPATCH_FLAGS, args: Vec<VARIANT>) -> windows::core::Result<VARIANT> {
  let id = dispid(obj, name)?;
  let mut rev: Vec<VARIANT> = args.into_iter().rev().collect();
  let params = DISPPARAMS {
    rgvarg: if rev.is_empty() { std::ptr::null_mut() } else { rev.as_mut_ptr() },
    rgdispidNamedArgs: std::ptr::null_mut(),
    cArgs: rev.len() as u32,
    cNamedArgs: 0,
  };
  let mut result = VARIANT::default();
  unsafe { obj.Invoke(id, &GUID::zeroed(), LOCALE_USER_DEFAULT, flags, &params, Some(&mut result), None, None)? };
  Ok(result)
}

fn call(obj: &IDispatch, name: &str, args: Vec<VARIANT>) -> windows::core::Result<VARIANT> {
  invoke(obj, name, DISPATCH_METHOD | DISPATCH_PROPERTYGET, args)
}

fn get(obj: &IDispatch, name: &str) -> windows::core::Result<VARIANT> {
  invoke(obj, name, DISPATCH_PROPERTYGET, Vec::new())
}

fn field_string(fields: &IDispatch, index: i32) -> Option<String> {
  let field = IDispatch::try_from(&call(fields, "Item", vec![VARIANT::from(index)]).ok()?).ok()?;
  let value = get(&field, "Value").ok()?;
  BSTR::try_from(&value).ok().map(|b| b.to_string())
}

/// Text usable inside a quoted SQL literal of a LIKE pattern.
fn sql_like_literal(q: &str) -> String {
  q.chars()
    .filter(|c| !matches!(c, '%' | '\0' | '\r' | '\n'))
    .collect::<String>()
    .replace('\'', "''")
}

fn query_index(query: &str, limit: u32) -> windows::core::Result<Vec<FileItem>> {
  com_init();
  let profile = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\Users".into()).replace('\\', "/");
  let sql = format!(
    "SELECT TOP {limit} System.ItemPathDisplay, System.ItemNameDisplay FROM SystemIndex \
     WHERE SCOPE='file:{scope}' AND System.ItemNameDisplay LIKE '%{q}%' \
     ORDER BY System.Search.Rank DESC",
    scope = profile.replace('\'', "''"),
    q = sql_like_literal(query),
  );
  let conn: IDispatch = unsafe {
    let clsid = CLSIDFromProgID(windows::core::w!("ADODB.Connection"))?;
    CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER)?
  };
  call(
    &conn,
    "Open",
    vec![VARIANT::from("Provider=Search.CollatorDSO;Extended Properties='Application=Windows';")],
  )?;
  let rs = IDispatch::try_from(&call(&conn, "Execute", vec![VARIANT::from(sql.as_str())])?)?;
  let mut out = Vec::new();
  while out.len() < limit as usize {
    let eof = bool::try_from(&get(&rs, "EOF")?).unwrap_or(true);
    if eof {
      break;
    }
    let fields = IDispatch::try_from(&get(&rs, "Fields")?)?;
    if let Some(path) = field_string(&fields, 0) {
      let name = field_string(&fields, 1).unwrap_or_else(|| {
        std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
      });
      let is_dir = std::fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false);
      out.push(FileItem { icon_key: format!("path:{path}"), name, path, is_dir });
    }
    call(&rs, "MoveNext", Vec::new())?;
  }
  let _ = call(&rs, "Close", Vec::new());
  let _ = call(&conn, "Close", Vec::new());
  Ok(out)
}

/// Blocking.
pub fn search_files(query: String, limit: u32) -> Vec<FileItem> {
  let q = query.trim().to_string();
  if q.is_empty() || limit == 0 {
    return Vec::new();
  }
  let limit = limit.min(200);
  match query_index(&q, limit) {
    Ok(items) => items,
    Err(e) => {
      log::warn!("Windows Search query failed: {e}");
      Vec::new()
    }
  }
}

/// The file a launcher target stands for, for "show in folder": the target itself when it is a
/// path, or for an app of the Apps folder (`shell:AppsFolder\<id>`) the program its shortcut
/// starts (System.Link.TargetParsingPath, what Explorer's "Open file location" goes by). None
/// for Store apps, URLs and settings pages, which have no file. Blocking (COM).
pub fn file_location(target: &str) -> Option<String> {
  let exists = |p: &str| (p.len() > 2 && std::path::Path::new(p).is_absolute() && std::path::Path::new(p).exists()).then(|| p.to_string());
  let Some(id) = target.strip_prefix("shell:AppsFolder\\") else { return exists(target) };
  if id.is_empty() {
    return None;
  }
  com_init();
  // System.Link.TargetParsingPath
  const KEY: windows::Win32::Foundation::PROPERTYKEY = windows::Win32::Foundation::PROPERTYKEY {
    fmtid: GUID::from_u128(0xB9B4B3FC_2B51_4A42_B5D8_324146AFCF25),
    pid: 2,
  };
  let wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
  let path = unsafe {
    let item: IShellItem2 = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
    let p = item.GetString(&KEY).ok()?;
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as *const _));
    s?
  };
  exists(&path)
}

pub fn reveal_path(path: String) -> Result<(), String> {
  let clean = path.replace('"', "");
  crate::allow_foreground();
  std::process::Command::new("explorer.exe")
    .raw_arg(format!("/select,\"{clean}\""))
    .spawn()
    .map(|_| ())
    .map_err(|e| e.to_string())
}

// --- Power ------------------------------------------------------------------------------------

fn enable_shutdown_privilege() {
  unsafe {
    let mut token = HANDLE::default();
    if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
      return;
    }
    let mut luid = LUID::default();
    if LookupPrivilegeValueW(PCWSTR::null(), SE_SHUTDOWN_NAME, &mut luid).is_ok() {
      let tp = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
      };
      let _ = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
    }
    let _ = windows::Win32::Foundation::CloseHandle(token);
  }
}

fn run_shutdown(flag: &str) -> Result<(), String> {
  std::process::Command::new("shutdown.exe")
    .args([flag, "/t", "0"])
    .creation_flags(CREATE_NO_WINDOW)
    .spawn()
    .map(|_| ())
    .map_err(|e| e.to_string())
}

pub fn power(action: String) -> Result<(), String> {
  match action.as_str() {
    "shutdown" => run_shutdown("/s"),
    "restart" => run_shutdown("/r"),
    "sleep" => {
      // SetSuspendState only returns after the machine wakes up again.
      std::thread::spawn(|| {
        enable_shutdown_privilege();
        if !unsafe { SetSuspendState(false, false, false) } {
          log::warn!("SetSuspendState failed");
        }
      });
      Ok(())
    }
    "lock" => unsafe { LockWorkStation() }.map_err(|e| e.to_string()),
    "signout" => unsafe { ExitWindowsEx(EWX_LOGOFF, SHUTDOWN_REASON(0)) }.map_err(|e| e.to_string()),
    other => Err(format!("unknown power action: {other}")),
  }
}

#[cfg(test)]
mod file_location_tests {
  /// Machine-dependent: `cargo test -- --ignored file_location` on a PC with Chrome.
  #[test]
  #[ignore]
  fn file_location_resolves_desktop_apps_only() {
    for t in [
      r"shell:AppsFolder\Chrome",
      r"shell:AppsFolder\Microsoft.Windows.Explorer",
      r"shell:AppsFolder\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
      r"shell:AppsFolder\http://support.steampowered.com/",
      r"C:\Windows\notepad.exe",
      "ms-settings:",
    ] {
      println!("{t} -> {:?}", super::file_location(t));
    }
    assert!(super::file_location(r"shell:AppsFolder\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App").is_none());
    assert!(super::file_location("ms-settings:").is_none());
  }
}
