//! Grouping of pinned apps with running windows, click behaviour and drag-reorder arithmetic.
//! Pure logic, ported from src/useAppGroups.ts and src/bar/AppStrip.tsx (unit tested).

use std::collections::HashMap;

use choc_core::pinned::PinnedApp;
use choc_core::windows_list::AppWindow;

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

/// Merges pinned apps and running windows: pinned first (in pin order), then the running apps
/// that are not pinned (in window order).
pub fn build_groups(pinned: &[PinnedApp], windows: &[AppWindow]) -> Vec<AppGroup> {
  // Windows by appId, keeping the order in which each appId first appears.
  let mut by_app: Vec<(String, Vec<AppWindow>)> = Vec::new();
  for w in windows {
    match by_app.iter_mut().find(|(id, _)| *id == w.app_id) {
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
      let pin_exe = if !p.exe.is_empty() {
        p.exe.as_str()
      } else if is_exe_path(&p.app_id) {
        p.app_id.as_str()
      } else {
        ""
      };
      if *app_id == p.app_id || (!pin_exe.is_empty() && !exe.is_empty() && base_name(exe) == base_name(pin_exe)) {
        ws.extend(list.iter().cloned());
        used[i] = true;
      }
    }
    groups.push(make(format!("p:{}", p.id), &p.name, &p.icon_key, Some(p), ws));
  }
  for (i, (app_id, ws)) in by_app.iter().enumerate() {
    if !used[i] {
      groups.push(make(format!("w:{app_id}"), &ws[0].app_name, &ws[0].icon_key, None, ws.clone()));
    }
  }
  groups
}

/// What to run for a new instance: the pin, else the AUMID (packaged apps), else the exe.
pub fn launch_target(g: &AppGroup) -> Option<String> {
  if let Some(p) = &g.pinned {
    return Some(p.target.clone());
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
  Minimize(isize),
  Focus(isize),
}

/// Click on an app button:
/// - not running: launch the pinned target;
/// - one window: toggle (focus / restore, or minimize if already active);
/// - several windows: minimize the active one, else focus the next one round robin (`cycle`
///   remembers the last index per group).
pub fn click_action(g: &AppGroup, cycle: &mut HashMap<String, usize>) -> ClickAction {
  if !g.running {
    return g.pinned.as_ref().map_or(ClickAction::Nothing, |p| ClickAction::Launch(p.target.clone()));
  }
  if g.windows.len() == 1 {
    return ClickAction::Toggle(g.windows[0].hwnd);
  }
  if let Some(active) = g.windows.iter().find(|w| w.is_active) {
    return ClickAction::Minimize(active.hwnd);
  }
  let next = cycle.get(&g.key).map_or(0, |i| (i + 1) % g.windows.len());
  cycle.insert(g.key.clone(), next);
  ClickAction::Focus(g.windows[next].hwnd)
}

/// Target slot of a dragged pinned button: its slot moved by `dx` (pixels), rounded to the
/// nearest slot and clamped to the pinned range.
pub fn drag_target(from: usize, dx: f32, slot: f32, count: usize) -> usize {
  if count == 0 || slot <= 0.0 {
    return from;
  }
  let to = (from as f32 + dx / slot).round();
  to.clamp(0.0, (count - 1) as f32) as usize
}

/// The pin ids with the one at `from` moved to `to`.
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
  fn exe_pin_matches_versioned_install_by_file_name() {
    let old = "c:\\users\\me\\discord\\app-1.0\\discord.exe";
    let pins = [pin("d", old, old)];
    let ws = [win(1, "c:\\users\\me\\discord\\app-1.1\\discord.exe", "C:\\Users\\me\\Discord\\app-1.1\\Discord.exe", false)];
    let g = build_groups(&pins, &ws);
    assert_eq!(g.len(), 1);
    assert!(g[0].running);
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
    let g = build_groups(&[pin("a", "k", "")], &[]);
    assert_eq!(launch_target(&g[0]).unwrap(), "C:\\links\\a.lnk");
  }

  #[test]
  fn click_launches_toggles_minimizes_and_cycles() {
    let mut cycle = HashMap::new();
    let g = build_groups(&[pin("a", "k", "")], &[]);
    assert_eq!(click_action(&g[0], &mut cycle), ClickAction::Launch("C:\\links\\a.lnk".into()));

    let g = build_groups(&[], &[win(7, "x", "x.exe", false)]);
    assert_eq!(click_action(&g[0], &mut cycle), ClickAction::Toggle(7));

    let g = build_groups(&[], &[win(1, "x", "x.exe", false), win(2, "x", "x.exe", true)]);
    assert_eq!(click_action(&g[0], &mut cycle), ClickAction::Minimize(2));

    let g = build_groups(&[], &[win(1, "x", "x.exe", false), win(2, "x", "x.exe", false), win(3, "x", "x.exe", false)]);
    let order: Vec<_> = (0..4).map(|_| click_action(&g[0], &mut cycle)).collect();
    assert_eq!(order, [ClickAction::Focus(1), ClickAction::Focus(2), ClickAction::Focus(3), ClickAction::Focus(1)]);
  }

  #[test]
  fn unpinned_unrunning_click_does_nothing() {
    let g = make("w:x".into(), "x", "", None, vec![]);
    assert_eq!(click_action(&g, &mut HashMap::new()), ClickAction::Nothing);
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
  fn reorder_moves_one_id() {
    let ids: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
    assert_eq!(reordered_ids(ids.clone(), 0, 2), ["b", "c", "a", "d"]);
    assert_eq!(reordered_ids(ids.clone(), 3, 1), ["a", "d", "b", "c"]);
    assert_eq!(reordered_ids(ids.clone(), 1, 1), ids);
    assert_eq!(reordered_ids(ids.clone(), 9, 1), ids);
  }
}
