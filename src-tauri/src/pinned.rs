//! Pinned apps, stored as JSON in the config dir; seeded on first run from the Windows taskbar pins.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellItem, IShellLinkW, SHCreateItemFromParsingName, ShellLink};
use windows::core::{Interface, PCWSTR};

use crate::windows_list::{app_info, icon_key_for, read_aumid};
use crate::{com_init, from_wide, wide};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PinnedApp {
  pub id: String,
  pub name: String,
  pub target: String,
  pub app_id: String,
  pub icon_key: String,
  /// Lowercase exe path of the app (may be empty). Lets the UI match windows that report
  /// no AUMID, or one different from the shortcut's.
  #[serde(default)]
  pub exe: String,
}

static PINNED: LazyLock<Mutex<Option<Vec<PinnedApp>>>> = LazyLock::new(|| Mutex::new(None));

fn file() -> PathBuf {
  crate::config_dir().join("pinned.json")
}

fn new_id() -> String {
  static COUNTER: AtomicU32 = AtomicU32::new(0);
  let nanos = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_nanos())
    .unwrap_or_default();
  format!("p{:x}{:04x}", nanos, COUNTER.fetch_add(1, Ordering::Relaxed) & 0xffff)
}

/// Runs `f` on the loaded list (loading or seeding it first).
fn with_list<R>(f: impl FnOnce(&mut Vec<PinnedApp>) -> R) -> R {
  let mut guard = PINNED.lock().unwrap();
  let list = guard.get_or_insert_with(|| {
    if let Some(list) = std::fs::read_to_string(file()).ok().and_then(|s| serde_json::from_str(&s).ok()) {
      return list;
    }
    let seeded = seed_from_windows();
    let _ = std::fs::write(file(), serde_json::to_string_pretty(&seeded).unwrap_or_default());
    seeded
  });
  f(list)
}

fn save_and_emit(list: &[PinnedApp]) {
  if let Ok(json) = serde_json::to_string_pretty(list) {
    let _ = std::fs::write(file(), json);
  }
  crate::emit("pinned-changed", list.to_vec());
}

fn seed_from_windows() -> Vec<PinnedApp> {
  com_init();
  let Some(appdata) = std::env::var_os("APPDATA") else { return Vec::new() };
  let dir = Path::new(&appdata).join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
  let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
  let mut lnks: Vec<PathBuf> = entries
    .flatten()
    .map(|e| e.path())
    .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")))
    .collect();
  lnks.sort();
  let mut out: Vec<PinnedApp> = Vec::new();
  for lnk in lnks {
    let Some((path, aumid)) = resolve_lnk(&lnk) else { continue };
    // Prefer the shortcut's AUMID: apps that set one (Discord/Squirrel, Chrome, UWP) report
    // the same id on their windows, while their exe often lives in a versioned folder.
    // Without an AUMID, group by exe path (the UI also matches windows by exe name).
    let app_id = match (&path, &aumid) {
      (_, Some(a)) if !a.is_empty() => a.clone(),
      (Some(p), _) => p.to_lowercase(),
      _ => continue,
    };
    if out.iter().any(|p| p.app_id == app_id) {
      continue;
    }
    let lnk_str = lnk.to_string_lossy().into_owned();
    out.push(PinnedApp {
      id: new_id(),
      name: lnk.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
      target: lnk_str.clone(),
      app_id,
      icon_key: format!("path:{lnk_str}"),
      exe: path.as_deref().map(str::to_lowercase).unwrap_or_default(),
    });
  }
  out
}

/// Returns (target file path, AUMID) of a shortcut.
fn resolve_lnk(lnk: &Path) -> Option<(Option<String>, Option<String>)> {
  unsafe {
    let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
    let pf: IPersistFile = link.cast().ok()?;
    let w = wide(&lnk.to_string_lossy());
    pf.Load(PCWSTR(w.as_ptr()), STGM_READ).ok()?;
    let mut buf = [0u16; 1024];
    let path = link
      .GetPath(&mut buf, std::ptr::null_mut(), 0)
      .ok()
      .map(|_| from_wide(&buf))
      .filter(|s| !s.is_empty());
    let aumid = link.cast::<IPropertyStore>().ok().and_then(|s| read_aumid(&s));
    Some((path, aumid))
  }
}

fn apps_folder_resolves(aumid: &str) -> bool {
  let w = wide(&format!("shell:AppsFolder\\{aumid}"));
  unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None).is_ok() }
}

#[tauri::command]
pub async fn get_pinned() -> Vec<PinnedApp> {
  tauri::async_runtime::spawn_blocking(|| with_list(|l| l.clone())).await.unwrap_or_default()
}

#[tauri::command]
pub async fn pin_window_app(hwnd: isize) -> Result<Vec<PinnedApp>, String> {
  tauri::async_runtime::spawn_blocking(move || {
    com_init();
    let info = app_info(crate::hwnd(hwnd));
    if info.exe.is_empty() && info.aumid.is_none() {
      return Err("cannot identify the app of this window".to_string());
    }
    let target = match &info.aumid {
      Some(a) if info.packaged || apps_folder_resolves(a) => format!("shell:AppsFolder\\{a}"),
      _ => info.exe.clone(),
    };
    let icon_key = icon_key_for(&info, None);
    Ok(with_list(|list| {
      if !list.iter().any(|p| p.app_id == info.app_id) {
        list.push(PinnedApp { id: new_id(), name: info.app_name.clone(), target, app_id: info.app_id.clone(), icon_key, exe: info.exe.to_lowercase() });
        save_and_emit(list);
      }
      list.clone()
    }))
  })
  .await
  .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn unpin(id: String) -> Vec<PinnedApp> {
  tauri::async_runtime::spawn_blocking(move || {
    with_list(|list| {
      let before = list.len();
      list.retain(|p| p.id != id);
      if list.len() != before {
        save_and_emit(list);
      }
      list.clone()
    })
  })
  .await
  .unwrap_or_default()
}

#[tauri::command]
pub async fn reorder_pinned(ids: Vec<String>) -> Vec<PinnedApp> {
  tauri::async_runtime::spawn_blocking(move || {
    with_list(|list| {
      let mut rest = std::mem::take(list);
      let mut ordered = Vec::with_capacity(rest.len());
      for id in &ids {
        if let Some(i) = rest.iter().position(|p| &p.id == id) {
          ordered.push(rest.remove(i));
        }
      }
      ordered.extend(rest);
      *list = ordered;
      save_and_emit(list);
      list.clone()
    })
  })
  .await
  .unwrap_or_default()
}
