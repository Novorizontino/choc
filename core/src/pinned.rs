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
    let path = file();
    match std::fs::read_to_string(&path) {
      // First run only: seed from the Windows taskbar pins.
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
        let seeded = seed_from_windows();
        let _ = write_atomic(&path, &serde_json::to_string_pretty(&seeded).unwrap_or_default());
        seeded
      }
      Ok(s) => match serde_json::from_str(&s) {
        Ok(list) => list,
        Err(e) => unreadable(&path, &e.to_string()),
      },
      Err(e) => unreadable(&path, &e.to_string()),
    }
  });
  f(list)
}

/// pinned.json exists but can't be read or parsed: keep a copy and start empty, without
/// touching the file (it is only rewritten when the user changes the pins). Reseeding from the
/// Windows pins here would silently replace the user's own list.
fn unreadable(path: &Path, why: &str) -> Vec<PinnedApp> {
  log::warn!("pinned.json unreadable ({why}): starting with no pins, copy kept as pinned.json.bak");
  let _ = std::fs::copy(path, path.with_extension("json.bak"));
  Vec::new()
}

/// Writes `contents` to a temp file next to `path`, then renames it over `path`, so a crash or
/// power loss mid-write never leaves a truncated file.
fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
  let tmp = path.with_extension("json.tmp");
  std::fs::write(&tmp, contents)?;
  std::fs::rename(&tmp, path)
}

fn save_and_emit(list: &[PinnedApp]) {
  if let Ok(json) = serde_json::to_string_pretty(list) {
    let _ = write_atomic(&file(), &json);
  }
  crate::events::emit(crate::Event::PinnedChanged(list.to_vec()));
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

/// What to start for a pin. Its target when that is still there; when the target is a file that
/// is gone (an app updated into a new folder, a shortcut deleted with an old install), the app's
/// exe if it exists, else its AUMID through the Apps folder. `exists` checks a file path.
pub fn launch_target(p: &PinnedApp, exists: impl Fn(&str) -> bool) -> String {
  if !is_file_path(&p.target) || exists(&p.target) {
    return p.target.clone();
  }
  if !p.exe.is_empty() && exists(&p.exe) {
    return p.exe.clone();
  }
  if !p.app_id.is_empty() && !is_file_path(&p.app_id) {
    return format!("shell:AppsFolder\\{}", p.app_id);
  }
  p.target.clone()
}

/// An absolute file path (`C:\...` or `\\server\...`), as opposed to a URI or `shell:` target.
fn is_file_path(s: &str) -> bool {
  let b = s.as_bytes();
  (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')) || s.starts_with(r"\\")
}

fn apps_folder_resolves(aumid: &str) -> bool {
  let w = wide(&format!("shell:AppsFolder\\{aumid}"));
  unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None).is_ok() }
}

/// Blocking.
pub fn get_pinned() -> Vec<PinnedApp> {
  with_list(|l| l.clone())
}

/// Blocking.
pub fn pin_window_app(hwnd: isize) -> Result<Vec<PinnedApp>, String> {
  com_init();
  let mut info = app_info(crate::hwnd(hwnd));
  // A minimized UWP window reports ApplicationFrameHost.exe, the host shared by every UWP app:
  // stored on the pin it would match (and launch) the wrong thing, so the pin keeps no exe.
  if info.exe.rsplit('\\').next().is_some_and(|n| n.eq_ignore_ascii_case("applicationframehost.exe")) {
    info.exe.clear();
  }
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
}

/// Blocking.
pub fn unpin(id: String) -> Vec<PinnedApp> {
  with_list(|list| {
    let before = list.len();
    list.retain(|p| p.id != id);
    if list.len() != before {
      save_and_emit(list);
    }
    list.clone()
  })
}

/// Blocking.
pub fn reorder_pinned(ids: Vec<String>) -> Vec<PinnedApp> {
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
}

// --- bar order ---------------------------------------------------------------------------------
//
// The user's order of the bar's app buttons (pinned and open apps alike): one list of app keys
// (the AUMID, else the lowercase exe path: the same `app_id` pins and windows carry), stored in
// `order.json` next to pinned.json. Pin membership stays in pinned.json; this list only decides
// positions. A missing or unreadable file is an empty list (the natural order: pins first).

/// Most keys kept. Keys of apps that are neither pinned nor open stay in the list (so an app
/// returns to its spot when reopened) until the list grows past this.
pub const ORDER_CAP: usize = 200;

static ORDER: LazyLock<Mutex<Option<Vec<String>>>> = LazyLock::new(|| Mutex::new(None));

fn order_file() -> PathBuf {
  crate::config_dir().join("order.json")
}

/// The saved order (blocking on first call: reads order.json).
pub fn get_order() -> Vec<String> {
  let mut guard = ORDER.lock().unwrap();
  guard
    .get_or_insert_with(|| {
      std::fs::read_to_string(order_file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    })
    .clone()
}

/// Saves the whole order list (the caller merges it with [`merge_order`]). Blocking (writes
/// order.json).
pub fn save_order(list: Vec<String>) {
  if let Ok(json) = serde_json::to_string_pretty(&list) {
    let _ = write_atomic(&order_file(), &json);
  }
  *ORDER.lock().unwrap() = Some(list);
}

/// `list` with the key `old` replaced by `new` in place (an unpinned app whose windows report
/// another app id than its pin did). Unchanged if `old` is absent or `new` already listed.
pub fn renamed_key(list: &[String], old: &str, new: &str) -> Vec<String> {
  if old == new || list.iter().any(|k| k == new) {
    return list.to_vec();
  }
  list.iter().map(|k| if k == old { new.to_string() } else { k.clone() }).collect()
}

/// Merges the on-screen order `shown` into the saved list `saved`: keys not on screen keep their
/// exact slots, the slots of on-screen keys are refilled with `shown` in its order, and on-screen
/// keys that were not saved yet go at the end. Duplicates in `shown` count once. Past `cap`, the
/// last keys that are not on screen are dropped.
pub fn merge_order(saved: &[String], shown: &[String], cap: usize) -> Vec<String> {
  let mut seen = std::collections::HashSet::new();
  let shown: Vec<&String> = shown.iter().filter(|k| seen.insert(k.as_str())).collect();
  let mut next = shown.iter();
  let mut out: Vec<String> = Vec::with_capacity(saved.len() + shown.len());
  let mut emitted = std::collections::HashSet::new();
  for k in saved {
    if seen.contains(k.as_str()) {
      // A slot of an on-screen key: refill it with the next on-screen key.
      if let Some(n) = next.next() {
        out.push((*n).clone());
        emitted.insert((*n).clone());
      }
    } else if emitted.insert(k.clone()) {
      out.push(k.clone());
    }
  }
  out.extend(next.map(|k| (*k).clone()));
  let mut i = out.len();
  while out.len() > cap && i > 0 {
    i -= 1;
    if !seen.contains(out[i].as_str()) {
      out.remove(i);
    }
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  fn pin(target: &str, app_id: &str, exe: &str) -> PinnedApp {
    PinnedApp {
      id: "p1".into(),
      name: "App".into(),
      target: target.into(),
      app_id: app_id.into(),
      icon_key: String::new(),
      exe: exe.into(),
    }
  }

  #[test]
  fn launch_target_keeps_a_target_that_exists_or_is_not_a_file() {
    let p = pin(r"C:\pins\OBS.lnk", r"c:\obs\obs64.exe", r"c:\obs\obs64.exe");
    assert_eq!(launch_target(&p, |_| true), r"C:\pins\OBS.lnk");
    let p = pin(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", "");
    assert_eq!(launch_target(&p, |_| false), p.target);
  }

  #[test]
  fn launch_target_falls_back_to_the_exe_then_the_app_id() {
    let p = pin(r"C:\pins\Discord.lnk", "com.squirrel.Discord.Discord", r"c:\discord\discord.exe");
    assert_eq!(launch_target(&p, |f| f == r"c:\discord\discord.exe"), r"c:\discord\discord.exe");
    assert_eq!(launch_target(&p, |_| false), r"shell:AppsFolder\com.squirrel.Discord.Discord");
    // No usable fallback (the app id is the exe path itself): the target, and the shell reports.
    let p = pin(r"C:\old\app.exe", r"c:\old\app.exe", r"c:\old\app.exe");
    assert_eq!(launch_target(&p, |_| false), r"C:\old\app.exe");
  }

  fn v(s: &[&str]) -> Vec<String> {
    s.iter().map(|s| s.to_string()).collect()
  }

  #[test]
  fn merge_into_empty_list_is_the_shown_order() {
    assert_eq!(merge_order(&[], &v(&["a", "b"]), 10), v(&["a", "b"]));
  }

  #[test]
  fn absent_keys_keep_their_slots() {
    // x and y are closed apps; a, b, c are on screen and the user moved c first.
    let saved = v(&["a", "x", "b", "y", "c"]);
    assert_eq!(merge_order(&saved, &v(&["c", "a", "b"]), 10), v(&["c", "x", "a", "y", "b"]));
  }

  #[test]
  fn new_keys_go_last_and_duplicates_count_once() {
    let saved = v(&["a", "b"]);
    assert_eq!(merge_order(&saved, &v(&["b", "n", "a", "n"]), 10), v(&["b", "n", "a"]));
    assert_eq!(merge_order(&saved, &v(&["b", "a", "n"]), 10), v(&["b", "a", "n"]));
  }

  #[test]
  fn duplicates_in_the_saved_list_are_dropped() {
    assert_eq!(merge_order(&v(&["x", "a", "x"]), &v(&["a"]), 10), v(&["x", "a"]));
  }

  #[test]
  fn rename_keeps_the_position() {
    assert_eq!(renamed_key(&v(&["a", "old", "b"]), "old", "new"), v(&["a", "new", "b"]));
    assert_eq!(renamed_key(&v(&["a", "old", "new"]), "old", "new"), v(&["a", "old", "new"]));
    assert_eq!(renamed_key(&v(&["a"]), "old", "new"), v(&["a"]));
  }

  #[test]
  fn cap_drops_absent_keys_from_the_end_only() {
    let saved = v(&["a", "x", "y", "z"]);
    assert_eq!(merge_order(&saved, &v(&["a", "n"]), 3), v(&["a", "x", "n"]));
    // On-screen keys are never dropped, even past the cap.
    assert_eq!(merge_order(&[], &v(&["a", "b", "c"]), 2), v(&["a", "b", "c"]));
  }
}
