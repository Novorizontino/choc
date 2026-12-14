//! Grouping of pinned apps with running windows, the user's order, click behaviour and
//! drag-reorder arithmetic.
//! Pure logic, ported from src/useAppGroups.ts and src/bar/AppStrip.tsx (unit tested).

use std::collections::HashMap;

use choc_core::pinned::PinnedApp;
use choc_core::windows_list::{AppWindow, is_web_app};

#[derive(Clone, Debug, PartialEq)]
pub struct AppGroup {
  /// Stable key: `p:<pinId>` for pinned apps, `w:<appId>` otherwise.
  pub key: String,
  pub name: String,
  pub icon_key: String,
  pub pinned: Option<PinnedApp>,
  pub windows: Vec<AppWindow>,
  pub running: bool,
  /// Any window of the group is the foreground window.
  pub active: bool,
}

fn base_name(s: &str) -> String {
  s.rsplit('\\').next().unwrap_or(s).to_lowercase()
}

/// The shared host of UWP windows: never an app's own exe.
fn is_frame_host(exe: &str) -> bool {
  base_name(exe) == "applicationframehost.exe"
}

/// `^[a-z]:\\.*\.exe$` (case-insensitive).
fn is_exe_path(s: &str) -> bool {
  is_drive_path(s) && s.len() >= 7 && s.to_lowercase().ends_with(".exe")
}

/// `^[a-z]:\\`
fn is_drive_path(s: &str) -> bool {
  let b = s.as_bytes();
  b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

fn make(key: String, name: &str, icon_key: &str, pinned: Option<&PinnedApp>, windows: Vec<AppWindow>) -> AppGroup {
  AppGroup {
    key,
    name: name.to_string(),
    icon_key: icon_key.to_string(),
    pinned: pinned.cloned(),
    running: !windows.is_empty(),
    active: windows.iter().any(|w| w.is_active),
    windows,
  }
}

/// The exe a pin stands for: its own, else its app id or its target when those are an exe path
/// (pins saved before pins kept their exe, or made from a bare exe). Empty when unknown.
fn pin_exe(p: &PinnedApp) -> &str {
  if !p.exe.is_empty() {
    &p.exe
  } else if is_exe_path(&p.app_id) {
    &p.app_id
  } else if is_exe_path(&p.target) {
    &p.target
  } else {
    ""
  }
}

/// The app's exe for the context menu's "Abrir local do arquivo" and "Executar como
/// administrador": a window's, else the pin's. Never ApplicationFrameHost.exe (the shared UWP
/// host a minimized UWP window reports).
pub fn menu_exe(g: &AppGroup) -> Option<String> {
  g.windows
    .iter()
    .map(|w| w.exe.as_str())
    .chain(g.pinned.as_ref().map(pin_exe))
    .find(|e| is_exe_path(e) && !is_frame_host(e))
    .map(str::to_string)
}

/// The app id whose jump list the menu shows: the pin's, else its windows'.
pub fn menu_app_id(g: &AppGroup) -> String {
  match &g.pinned {
    Some(p) if !p.app_id.is_empty() => p.app_id.clone(),
    _ => g.windows.first().map(|w| w.app_id.clone()).unwrap_or_default(),
  }
}

/// A desktop (unpackaged) app: one that can be started elevated from its exe. Packaged apps run
/// from WindowsApps / SystemApps and have a `name_publisher!App` id; File Explorer is the shell.
pub fn is_desktop_app(app_id: &str, exe: &str) -> bool {
  let e = exe.to_lowercase();
  !app_id.contains('!')
    && !e.contains("\\windowsapps\\")
    && !e.contains("\\systemapps\\")
    && base_name(exe) != "explorer.exe"
}

/// Merges pinned apps and running windows: pinned first (in pin order), then the running apps
/// that are not pinned (in window order).
pub fn build_groups(pinned: &[PinnedApp], windows: &[AppWindow]) -> Vec<AppGroup> {
  // Windows by appId, keeping the order in which each appId first appears.
  let mut by_app: Vec<(String, Vec<AppWindow>)> = Vec::new();
  for w in windows {
    // AppUserModelIDs are case-insensitive: the shell matches them that way, and the same app
    // may report its id in another case on another window (or its pin, from a shortcut).
    match by_app.iter_mut().find(|(id, _)| id.eq_ignore_ascii_case(&w.app_id)) {
      Some((_, list)) => list.push(w.clone()),
      None => by_app.push((w.app_id.clone(), vec![w.clone()])),
    }
  }
  let mut used = vec![false; by_app.len()];
  let mut groups = Vec::new();
  // A pin owns the window groups whose appId equals its appId or, for exe-path pins, whose exe
  // has the same file name: versioned installs run from app-1.2.3\foo.exe.
  for p in pinned {
    let mut ws: Vec<AppWindow> = Vec::new();
    for (i, (app_id, list)) in by_app.iter().enumerate() {
      if used[i] {
        continue;
      }
      let exe = &list[0].exe;
      let pin_exe = pin_exe(p);
      // A browser pin must not take its web apps (PWAs) by exe, nor a PWA pin the browser.
      // ApplicationFrameHost.exe hosts every UWP app (it is the exe of a minimized one): by exe
      // it would pull all of them under one pin.
      let by_exe = !pin_exe.is_empty()
        && !exe.is_empty()
        && base_name(exe) == base_name(pin_exe)
        && !is_frame_host(exe)
        && !is_web_app(app_id, exe)
        && !is_web_app(&p.app_id, pin_exe);
      if app_id.eq_ignore_ascii_case(&p.app_id) || by_exe {
        ws.extend(list.iter().cloned());
        used[i] = true;
      }
    }
    // Pins saved before packaged apps got their package AUMID have no icon source: borrow the
    // running window's.
    let icon_key = match ws.first() {
      Some(w) if p.icon_key.is_empty() => w.icon_key.clone(),
      _ => p.icon_key.clone(),
    };
    groups.push(make(format!("p:{}", p.id), &p.name, &icon_key, Some(p), ws));
  }
  for (i, (app_id, ws)) in by_app.iter().enumerate() {
    if !used[i] {
      groups.push(make(format!("w:{app_id}"), &ws[0].app_name, &ws[0].icon_key, None, ws.clone()));
    }
  }
  groups
}

/// What to run for a new instance: the pin, else the AUMID (packaged apps), else the exe.
/// File Explorer's app id. Its pinned shortcut (and its AppsFolder entry) only bring back the
/// window already open; `explorer.exe` opens a new one every time.
const EXPLORER_APP_ID: &str = "Microsoft.Windows.Explorer";

/// What to start for a new window of the group (middle click, "Nova janela").
pub fn launch_target(g: &AppGroup) -> Option<String> {
  let mut ids = g.pinned.iter().map(|p| p.app_id.as_str()).chain(g.windows.iter().map(|w| w.app_id.as_str()));
  if ids.any(|id| id.eq_ignore_ascii_case(EXPLORER_APP_ID)) {
    return Some("explorer.exe".into());
  }
  if let Some(p) = &g.pinned {
    return Some(pin_target(p));
  }
  let w = g.windows.first()?;
  if is_drive_path(&w.app_id) || w.app_id == w.exe {
    Some(w.exe.clone())
  } else {
    Some(format!("shell:AppsFolder\\{}", w.app_id))
  }
}

pub fn tooltip(g: &AppGroup) -> String {
  if !g.running {
    return g.name.clone();
  }
  if g.windows.len() == 1 {
    let t = &g.windows[0].title;
    return if t.is_empty() { g.name.clone() } else { t.clone() };
  }
  format!("{} ({} janelas)", g.name, g.windows.len())
}

#[derive(Clone, Debug, PartialEq)]
pub enum ClickAction {
  Nothing,
  Launch(String),
  Toggle(isize),
  /// Several windows: show their previews (src/previews.rs) so the user chooses which one.
  Pick,
}

/// A pin's launch target, with the fallbacks for a target that is gone (pinned::launch_target).
fn pin_target(p: &PinnedApp) -> String {
  choc_core::pinned::launch_target(p, |f| std::path::Path::new(f).exists())
}

/// Click on an app button:
/// - not running: launch the pinned target;
/// - one window: toggle (focus / restore, or minimize if already active);
/// - several windows: open the window picker.
pub fn click_action(g: &AppGroup) -> ClickAction {
  if !g.running {
    return g.pinned.as_ref().map_or(ClickAction::Nothing, |p| ClickAction::Launch(pin_target(p)));
  }
  if g.windows.len() == 1 {
    return ClickAction::Toggle(g.windows[0].hwnd);
  }
  ClickAction::Pick
}

/// The key that places a group in the user's bar order (`choc_core::pinned` order list): the
/// app id (AUMID, else lowercase exe path), the same for a pin and the app's windows, so pinning
/// or unpinning keeps the button where it is. A pin without an app id falls back to its id.
pub fn order_key(g: &AppGroup) -> String {
  match &g.pinned {
    Some(p) if !p.app_id.is_empty() => p.app_id.clone(),
    Some(p) => format!("p:{}", p.id),
    None => g.windows.first().map_or_else(|| g.key.clone(), |w| w.app_id.clone()),
  }
}

/// Sorts the groups by the saved order: groups whose key is in `order` by its position, the rest
/// after them in their natural order (stable sort).
pub fn apply_order(groups: &mut [AppGroup], order: &[String]) {
  let pos: HashMap<&str, usize> = order.iter().enumerate().rev().map(|(i, k)| (k.as_str(), i)).collect();
  groups.sort_by_cached_key(|g| pos.get(order_key(g).as_str()).copied().unwrap_or(usize::MAX));
}

/// Distance (logical px, along the bar) a pressed pointer must travel before a press becomes a
/// drag; anything shorter stays a click.
pub const DRAG_THRESHOLD: f32 = 6.0;
/// Distance (logical px, across the bar) from the pressed button past which a drag is cancelled:
/// the pointer left the bar far away.
pub const DRAG_CANCEL_ACROSS: f32 = 120.0;

/// Whether a press that moved `along` px along the bar and `across` px across it becomes a drag.
pub fn starts_drag(along: f32, across: f32) -> bool {
  along.abs() > DRAG_THRESHOLD && across.abs() < DRAG_CANCEL_ACROSS
}

/// Whether a drag whose pointer is `across` px away from the button, across the bar, is cancelled.
pub fn cancels_drag(across: f32) -> bool {
  across.abs() >= DRAG_CANCEL_ACROSS
}

/// Offset of the dragged button: `dx` clamped so it stays inside the app area (slot 0 to
/// `count - 1`).
pub fn drag_offset(from: usize, dx: f32, slot: f32, count: usize) -> f32 {
  if count == 0 || from >= count {
    return 0.0;
  }
  dx.clamp(-(from as f32) * slot, (count - 1 - from) as f32 * slot)
}

/// Target slot of a dragged button: its slot moved by `dx` (pixels), rounded to the nearest slot
/// and clamped to `0..count`. Every button is one `slot` long (a fixed grid).
pub fn drag_target(from: usize, dx: f32, slot: f32, count: usize) -> usize {
  if count == 0 || slot <= 0.0 {
    return from;
  }
  let to = (from as f32 + dx / slot).round();
  to.clamp(0.0, (count - 1) as f32) as usize
}

/// The keys with the one at `from` moved to `to`.
pub fn reordered_ids(mut ids: Vec<String>, from: usize, to: usize) -> Vec<String> {
  if from < ids.len() && to < ids.len() && from != to {
    let moved = ids.remove(from);
    ids.insert(to, moved);
  }
  ids
}

#[cfg(test)]
mod tests {
  use super::*;

  fn pin(id: &str, app_id: &str, exe: &str) -> PinnedApp {
    PinnedApp {
      id: id.into(),
      name: format!("Pin {id}"),
      target: format!("C:\\links\\{id}.lnk"),
      app_id: app_id.into(),
      icon_key: format!("path:{id}"),
      exe: exe.into(),
    }
  }

  fn win(hwnd: isize, app_id: &str, exe: &str, active: bool) -> AppWindow {
    AppWindow {
      hwnd,
      title: format!("win {hwnd}"),
      exe: exe.into(),
      app_id: app_id.into(),
      app_name: format!("App {app_id}"),
      icon_key: format!("hwnd:{hwnd}"),
      is_active: active,
      is_minimized: false,
      monitor: 1,
      z: 0,
    }
  }

  #[test]
  fn pinned_first_then_unpinned_running() {
    let pins = [pin("a", "app.a", ""), pin("b", "app.b", "")];
    let ws = [win(1, "app.c", "c.exe", false), win(2, "app.b", "b.exe", true), win(3, "app.c", "c.exe", false)];
    let g = build_groups(&pins, &ws);
    let keys: Vec<_> = g.iter().map(|g| g.key.as_str()).collect();
    assert_eq!(keys, ["p:a", "p:b", "w:app.c"]);
    assert!(!g[0].running);
    assert!(g[1].running && g[1].active);
    assert_eq!(g[2].windows.len(), 2);
    assert!(g[2].pinned.is_none());
  }

  #[test]
  fn pin_without_icon_borrows_its_window_icon() {
    let mut p = pin("t", "c:\\program files\\windowsapps\\term\\term.exe", "c:\\program files\\windowsapps\\term\\term.exe");
    p.icon_key = String::new();
    let g = build_groups(std::slice::from_ref(&p), &[]);
    assert_eq!(g[0].icon_key, "");
    let g = build_groups(&[p], &[win(7, "c:\\program files\\windowsapps\\term\\term.exe", "c:\\program files\\windowsapps\\term\\term.exe", false)]);
    assert_eq!(g[0].icon_key, "hwnd:7");
  }

  #[test]
  fn exe_pin_matches_versioned_install_by_file_name() {
    let old = "c:\\users\\me\\discord\\app-1.0\\discord.exe";
    let pins = [pin("d", old, old)];
    let ws = [win(1, "c:\\users\\me\\discord\\app-1.1\\discord.exe", "C:\\Users\\me\\Discord\\app-1.1\\Discord.exe", false)];
    let g = build_groups(&pins, &ws);
    assert_eq!(g.len(), 1);
    assert!(g[0].running);
  }

  #[test]
  fn frame_host_exe_never_matches_by_exe() {
    let afh = "C:\\Windows\\System32\\ApplicationFrameHost.exe";
    let pins = [pin("c", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", &afh.to_lowercase())];
    let ws = [win(1, "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", afh, false), win(2, "Microsoft.Photos_8wekyb3d8bbwe!App", afh, false)];
    let g = build_groups(&pins, &ws);
    assert_eq!(g.len(), 2);
    assert_eq!(g[0].windows.iter().map(|w| w.hwnd).collect::<Vec<_>>(), vec![1]);
  }

  #[test]
  fn edge_pin_leaves_packaged_web_apps_apart() {
    let edge = "c:\\program files (x86)\\microsoft\\edge\\application\\msedge.exe";
    let yt = "www.youtube.com-54E21B02_pd8mbgmqs65xy!App";
    let wa = "web.whatsapp.com-8F3C1A20_pd8mbgmqs65xy!App";
    let pins = [pin("e", "MSEdge", edge)];
    let ws = [win(1, "MSEdge", edge, false), win(2, yt, edge, false), win(3, wa, edge, false)];
    let g = build_groups(&pins, &ws);
    assert_eq!(g.len(), 3);
    assert_eq!(g[0].windows.iter().map(|w| w.hwnd).collect::<Vec<_>>(), vec![1]);
  }

  #[test]
  fn browser_pin_and_its_web_apps_stay_apart() {
    let chrome = "c:\\program files\\google\\chrome\\application\\chrome.exe";
    let pwa = "Chrome._crx_abcdef";
    let pins = [pin("c", "Chrome", chrome)];
    let ws = [win(1, "Chrome", chrome, false), win(2, pwa, chrome, false)];
    let g = build_groups(&pins, &ws);
    assert_eq!(g.len(), 2);
    assert_eq!(g[0].windows.iter().map(|w| w.hwnd).collect::<Vec<_>>(), vec![1]);
    assert_eq!(g[1].key, format!("w:{pwa}"));
    // A pinned PWA does not take the browser's windows either.
    let g = build_groups(&[pin("p", pwa, chrome)], &ws);
    assert_eq!(g[0].windows.iter().map(|w| w.hwnd).collect::<Vec<_>>(), vec![2]);
  }

  #[test]
  fn pins_own_windows_whatever_the_case_of_their_app_id() {
    // Regression: the pin kept a shortcut's AUMID in another case than the window reported, so
    // the window got a second, unpinned button, and the pinned one (no windows) had no
    // "Fechar janela" in its menu.
    let pins = [pin("t", "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App", "")];
    let ws = [win(1, "microsoft.windowsterminal_8wekyb3d8bbwe!app", "C:\\wt.exe", false), win(2, "MICROSOFT.WINDOWSTERMINAL_8wekyb3d8bbwe!App", "C:\\wt.exe", false)];
    let g = build_groups(&pins, &ws);
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].windows.len(), 2);
  }

  #[test]
  fn a_pin_without_exe_matches_by_its_exe_target() {
    let mut p = pin("o", "OldApp.Id", "");
    p.target = "C:\\Apps\\Old\\app-1.0\\Old.exe".into();
    let g = build_groups(&[p], &[win(1, "c:\\apps\\old\\app-2.0\\old.exe", "c:\\apps\\old\\app-2.0\\old.exe", false)]);
    assert_eq!(g.len(), 1);
    assert!(g[0].running);
  }

  #[test]
  fn menu_exe_skips_the_uwp_frame_host() {
    let afh = "c:\\windows\\system32\\applicationframehost.exe";
    let g = build_groups(&[], &[win(1, "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", afh, false)]);
    assert_eq!(menu_exe(&g[0]), None);
    assert_eq!(menu_app_id(&g[0]), "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
    let g = build_groups(&[pin("a", "c:\\x\\a.exe", "c:\\x\\a.exe")], &[]);
    assert_eq!(menu_exe(&g[0]).as_deref(), Some("c:\\x\\a.exe"));
    assert!(is_desktop_app("c:\\x\\a.exe", "c:\\x\\a.exe"));
    assert!(!is_desktop_app("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App", "c:\\program files\\windowsapps\\t\\wt.exe"));
    assert!(!is_desktop_app("Microsoft.Windows.Explorer", "c:\\windows\\explorer.exe"));
  }

  #[test]
  fn a_window_group_is_owned_by_the_first_matching_pin_only() {
    let pins = [pin("a", "same", ""), pin("b", "same", "")];
    let g = build_groups(&pins, &[win(1, "same", "x.exe", false)]);
    assert!(g[0].running && !g[1].running);
  }

  #[test]
  fn launch_targets() {
    let g = build_groups(&[], &[win(1, "Microsoft.Terminal!App", "C:\\wt.exe", false)]);
    assert_eq!(launch_target(&g[0]).unwrap(), "shell:AppsFolder\\Microsoft.Terminal!App");
    let g = build_groups(&[], &[win(1, "c:\\x\\y.exe", "C:\\x\\y.exe", false)]);
    assert_eq!(launch_target(&g[0]).unwrap(), "C:\\x\\y.exe");
    // The fixture's shortcut doesn't exist on disk: the pin falls back to its app id.
    let g = build_groups(&[pin("a", "k", "")], &[]);
    assert_eq!(launch_target(&g[0]).unwrap(), "shell:AppsFolder\\k");
  }

  #[test]
  fn explorer_new_window_starts_explorer_exe() {
    let g = build_groups(&[pin("e", "Microsoft.Windows.Explorer", "")], &[]);
    assert_eq!(launch_target(&g[0]).unwrap(), "explorer.exe");
    let g = build_groups(&[], &[win(1, "Microsoft.Windows.Explorer", "C:\\Windows\\explorer.exe", false)]);
    assert_eq!(launch_target(&g[0]).unwrap(), "explorer.exe");
  }

  #[test]
  fn click_launches_toggles_and_picks() {
    // The fixture's shortcut doesn't exist on disk: the pin falls back to its app id.
    let g = build_groups(&[pin("a", "k", "")], &[]);
    assert_eq!(click_action(&g[0]), ClickAction::Launch("shell:AppsFolder\\k".into()));

    let g = build_groups(&[], &[win(7, "x", "x.exe", false)]);
    assert_eq!(click_action(&g[0]), ClickAction::Toggle(7));

    let g = build_groups(&[], &[win(1, "x", "x.exe", false), win(2, "x", "x.exe", true)]);
    assert_eq!(click_action(&g[0]), ClickAction::Pick);
  }

  #[test]
  fn unpinned_unrunning_click_does_nothing() {
    let g = make("w:x".into(), "x", "", None, vec![]);
    assert_eq!(click_action(&g), ClickAction::Nothing);
  }

  #[test]
  fn tooltips() {
    let g = build_groups(&[pin("a", "k", "")], &[]);
    assert_eq!(tooltip(&g[0]), "Pin a");
    let g = build_groups(&[], &[win(1, "x", "x.exe", false)]);
    assert_eq!(tooltip(&g[0]), "win 1");
    let g = build_groups(&[], &[win(1, "x", "x.exe", false), win(2, "x", "x.exe", false)]);
    assert_eq!(tooltip(&g[0]), "App x (2 janelas)");
  }

  #[test]
  fn drag_target_rounds_and_clamps() {
    assert_eq!(drag_target(2, 0.0, 40.0, 5), 2);
    assert_eq!(drag_target(2, 19.0, 40.0, 5), 2);
    assert_eq!(drag_target(2, 21.0, 40.0, 5), 3);
    assert_eq!(drag_target(2, -45.0, 40.0, 5), 1);
    assert_eq!(drag_target(2, -500.0, 40.0, 5), 0);
    assert_eq!(drag_target(2, 500.0, 40.0, 5), 4);
    assert_eq!(drag_target(1, 80.0, 40.0, 2), 1);
    assert_eq!(drag_target(0, 10.0, 0.0, 3), 0);
  }

  #[test]
  fn order_keys_are_the_app_id_for_pins_and_windows() {
    let g = build_groups(&[pin("a", "app.a", "")], &[win(1, "app.b", "b.exe", false)]);
    assert_eq!(order_key(&g[0]), "app.a");
    assert_eq!(order_key(&g[1]), "app.b");
    let g = build_groups(&[pin("a", "", "")], &[]);
    assert_eq!(order_key(&g[0]), "p:a");
  }

  #[test]
  fn apply_order_interleaves_and_puts_unknown_groups_last() {
    let pins = [pin("a", "app.a", ""), pin("b", "app.b", "")];
    let ws = [win(1, "app.c", "c.exe", false), win(2, "app.d", "d.exe", false), win(3, "app.e", "e.exe", false)];
    let mut g = build_groups(&pins, &ws);
    let order: Vec<String> = ["app.d", "gone", "app.a", "app.c"].iter().map(|s| s.to_string()).collect();
    apply_order(&mut g, &order);
    let keys: Vec<_> = g.iter().map(order_key).collect();
    // Listed first in list order, then b and e in their natural order.
    assert_eq!(keys, ["app.d", "app.a", "app.c", "app.b", "app.e"]);
    // An empty list keeps the natural order (pins first).
    let mut g = build_groups(&pins, &ws);
    apply_order(&mut g, &[]);
    let keys: Vec<_> = g.iter().map(order_key).collect();
    assert_eq!(keys, ["app.a", "app.b", "app.c", "app.d", "app.e"]);
  }

  #[test]
  fn pinning_keeps_the_order_key() {
    let ws = [win(1, "app.c", "c.exe", false)];
    let before = order_key(&build_groups(&[], &ws)[0]);
    let after = order_key(&build_groups(&[pin("x", "app.c", "c.exe")], &ws)[0]);
    assert_eq!(before, after);
  }

  #[test]
  fn threshold_and_cancel() {
    assert!(!starts_drag(0.0, 0.0));
    assert!(!starts_drag(6.0, 0.0));
    assert!(starts_drag(6.5, 2.0));
    assert!(starts_drag(-7.0, 0.0));
    assert!(!starts_drag(30.0, 200.0));
    assert!(!cancels_drag(40.0));
    assert!(cancels_drag(-120.0));
  }

  #[test]
  fn drag_offset_stays_in_the_app_area() {
    assert_eq!(drag_offset(1, -100.0, 40.0, 4), -40.0);
    assert_eq!(drag_offset(1, 300.0, 40.0, 4), 80.0);
    assert_eq!(drag_offset(1, 15.0, 40.0, 4), 15.0);
    assert_eq!(drag_offset(0, 15.0, 40.0, 1), 0.0);
    assert_eq!(drag_offset(5, 15.0, 40.0, 3), 0.0);
  }

  #[test]
  fn reorder_moves_one_id() {
    let ids: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
    assert_eq!(reordered_ids(ids.clone(), 0, 2), ["b", "c", "a", "d"]);
    assert_eq!(reordered_ids(ids.clone(), 3, 1), ["a", "d", "b", "c"]);
    assert_eq!(reordered_ids(ids.clone(), 1, 1), ids);
    assert_eq!(reordered_ids(ids.clone(), 9, 1), ids);
  }
}
