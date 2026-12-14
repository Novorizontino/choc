//! The menu bar content: the name of the app in front on the bar's monitor and Choc's own
//! menus (Arquivo, Janela) that act on that app's front window there. Pure logic only; `bar.rs` wires it.

use crate::context_menu::Item;
use crate::groups::AppGroup;
use crate::popups::Area;
use choc_core::windows_list::AppWindow;

/// Shown when no app window is in front.
pub const DESKTOP_NAME: &str = "Área de trabalho";

// Menu indexes (the index of bar.slint's `menu-titles`): 0 Arquivo, 1 Janela.

/// The menu titles shown after the app name, in order (`items` takes their index).
pub fn titles() -> Vec<&'static str> {
  vec!["Arquivo", "Janela"]
}

/// The menu beside `i` going `dir` (-1 left, +1 right) among `n`, wrapping around (Left / Right
/// in an open menu).
pub fn beside(i: usize, dir: i32, n: usize) -> usize {
  if n == 0 {
    return 0;
  }
  (i as i64 + i64::from(dir)).rem_euclid(n as i64) as usize
}

/// The owner (`context_menu::show_for`) of menu `i` of the menu bar on monitor `device`: one per
/// bar and title, so a click on another title or another monitor's bar is told apart.
pub fn owner(device: &str, i: usize) -> String {
  format!("menubar:{device}:{i}")
}

/// How long the pointer may stay out of the menus' region before the open menu closes.
pub const LEAVE_GRACE_MS: u64 = 350;
/// Poll period of the pointer while a menu-bar menu is open.
pub const WATCH_EVERY_MS: u64 = 50;
/// Extra px around the region, so brushing its edge never counts as leaving.
pub const REGION_SLACK: i32 = 6;

fn grow(a: Area, by: i32) -> Area {
  Area { left: a.left - by, top: a.top - by, right: a.right + by, bottom: a.bottom + by }
}

fn has(a: Area, (x, y): (i32, i32)) -> bool {
  x >= a.left && x < a.right && y >= a.top && y < a.bottom
}

/// Whether `pt` (physical px) is in the menus' region: the titles' span (`titles`, the bar's full
/// height), the open menu window (`menu`) and the gap between them, all with `slack` around.
/// The gap is bridged by the hull of both x-ranges, so going from a title to the menu in a
/// diagonal never leaves.
pub fn in_region(pt: (i32, i32), titles: Area, menu: Option<Area>, slack: i32) -> bool {
  if has(grow(titles, slack), pt) {
    return true;
  }
  let Some(m) = menu else { return false };
  if has(grow(m, slack), pt) {
    return true;
  }
  // Between the bar and the menu (the menu below a top bar, above a bottom one).
  let (top, bottom) = if m.top >= titles.bottom {
    (titles.bottom, m.top)
  } else if m.bottom <= titles.top {
    (m.bottom, titles.top)
  } else {
    return false;
  };
  has(Area { left: titles.left.min(m.left), top, right: titles.right.max(m.right), bottom }, pt)
}

/// Decides when an open menu-bar menu closes because the pointer left its region. Fed one
/// sample per poll; `now_ms` is any monotonic clock.
#[derive(Debug)]
pub struct Leave {
  /// The pointer has been in the region since the menu opened (or since the last key).
  armed: bool,
  /// After a key, only a pointer move re-arms: the pointer resting out of the region while the
  /// user navigates with the arrows must not close the menu.
  need_move: bool,
  /// When the pointer went out (None while inside).
  out_since: Option<u64>,
  keys: u32,
  pos: (i32, i32),
}

impl Leave {
  pub fn new(keys: u32, pos: (i32, i32)) -> Self {
    Leave { armed: false, need_move: false, out_since: None, keys, pos }
  }

  /// True when the menu should close now. `keys`: the menu's key counter (any change is key
  /// navigation); `held`: a mouse button is down (press-drag from a title in progress).
  pub fn tick(&mut self, now_ms: u64, pos: (i32, i32), inside: bool, held: bool, keys: u32) -> bool {
    let moved = pos != self.pos;
    self.pos = pos;
    if keys != self.keys {
      self.keys = keys;
      self.armed = false;
      self.need_move = true;
      self.out_since = None;
      return false;
    }
    if held {
      self.out_since = None;
      return false;
    }
    if inside {
      if !self.need_move || moved {
        self.armed = true;
        self.need_move = false;
      }
      self.out_since = None;
      return false;
    }
    if !self.armed {
      return false;
    }
    let since = *self.out_since.get_or_insert(now_ms);
    now_ms.saturating_sub(since) >= LEAVE_GRACE_MS
  }
}

pub const NEW_WINDOW: &str = "mb-new-window";
pub const REVEAL: &str = "mb-reveal";
pub const CLOSE: &str = "mb-close";
pub const MINIMIZE: &str = "mb-minimize";
pub const MAXIMIZE: &str = "mb-maximize";
pub const CLOSE_ALL: &str = "mb-close-all";

/// The window in front on monitor `monitor` (an HMONITOR) and its group: the topmost window
/// there that is not minimized. Each monitor's menu bar names its own app, like macOS with
/// separate spaces per display.
pub fn front(groups: &[AppGroup], monitor: isize) -> Option<(&AppGroup, &AppWindow)> {
  groups
    .iter()
    .flat_map(|g| g.windows.iter().map(move |w| (g, w)))
    .filter(|(_, w)| w.monitor == monitor && !w.is_minimized)
    .min_by_key(|(_, w)| w.z)
}

/// The name for the bar on `monitor`: the app in front there, or the desktop's.
pub fn front_name(groups: &[AppGroup], monitor: isize) -> String {
  match front(groups, monitor) {
    Some((g, _)) if !g.name.trim().is_empty() => g.name.clone(),
    _ => DESKTOP_NAME.to_string(),
  }
}

/// The entries of menu `menu` (0 Arquivo, 1 Janela) for a target window.
pub fn items(menu: usize, maximized: bool, has_exe: bool) -> Vec<Item> {
  match menu {
    0 => {
      let mut v = vec![Item::new(NEW_WINDOW, "Nova janela", "plus")];
      if has_exe {
        v.push(Item::new(REVEAL, "Mostrar na pasta", ""));
      }
      v.push(Item { sep: true, danger: true, ..Item::new(CLOSE, "Fechar janela", "close") });
      v
    }
    1 => vec![
      Item::new(MINIMIZE, "Minimizar", ""),
      Item::new(MAXIMIZE, if maximized { "Restaurar" } else { "Maximizar" }, ""),
      Item { sep: true, danger: true, ..Item::new(CLOSE_ALL, "Fechar todas as janelas", "close") },
    ],
    _ => Vec::new(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn win(hwnd: isize, monitor: isize, z: u32, minimized: bool) -> AppWindow {
    AppWindow {
      hwnd,
      title: "t".into(),
      exe: r"C:.exe".into(),
      app_id: "a".into(),
      app_name: "A".into(),
      icon_key: String::new(),
      is_active: z == 0,
      is_minimized: minimized,
      monitor,
      z,
    }
  }

  fn group(name: &str, windows: Vec<AppWindow>) -> AppGroup {
    AppGroup {
      key: format!("w:{name}"),
      name: name.into(),
      icon_key: String::new(),
      pinned: None,
      active: windows.iter().any(|w| w.is_active),
      windows,
      running: true,
    }
  }

  #[test]
  fn each_monitor_names_its_own_front_app() {
    // Chrome in front on monitor 1, Notas in front on monitor 2 (behind Chrome in global z-order).
    let gs = [group("Notas", vec![win(10, 2, 1, false)]), group("Chrome", vec![win(20, 1, 0, false)])];
    assert_eq!(front_name(&gs, 1), "Chrome");
    assert_eq!(front_name(&gs, 2), "Notas");
    assert_eq!(front(&gs, 2).map(|(_, w)| w.hwnd), Some(10));
    assert_eq!(front_name(&gs, 3), DESKTOP_NAME);
  }

  #[test]
  fn topmost_unminimized_window_wins() {
    let gs = [
      group("Code", vec![win(1, 1, 0, true), win(2, 1, 5, false)]),
      group("Notas", vec![win(3, 1, 2, false)]),
    ];
    assert_eq!(front(&gs, 1).map(|(_, w)| w.hwnd), Some(3));
    let only_min = [group("Code", vec![win(1, 1, 0, true)])];
    assert_eq!(front_name(&only_min, 1), DESKTOP_NAME);
    assert_eq!(front_name(&[group(" ", vec![win(1, 1, 0, false)])], 1), DESKTOP_NAME);
    assert_eq!(front_name(&[], 1), DESKTOP_NAME);
  }

  #[test]
  fn file_menu_hides_reveal_without_an_exe_and_closes_last() {
    let ids: Vec<_> = items(0, false, true).iter().map(|i| i.id).collect();
    assert_eq!(ids, [NEW_WINDOW, REVEAL, CLOSE]);
    let ids: Vec<_> = items(0, false, false).iter().map(|i| i.id).collect();
    assert_eq!(ids, [NEW_WINDOW, CLOSE]);
    assert!(items(0, false, true).last().unwrap().sep);
  }

  #[test]
  fn left_and_right_wrap_around_the_titles() {
    assert_eq!(beside(0, 1, 2), 1);
    assert_eq!(beside(1, 1, 2), 0);
    assert_eq!(beside(0, -1, 2), 1);
    assert_eq!(beside(2, -1, 5), 1);
    assert_eq!(beside(0, -1, 1), 0);
    assert_eq!(beside(3, 1, 0), 0);
    assert_eq!(titles().len(), 2);
    assert!(items(titles().len(), false, true).is_empty());
    assert_ne!(owner("A", 0), owner("B", 0));
    assert_ne!(owner("A", 0), owner("A", 1));
  }

  const TITLES: Area = Area { left: 100, top: 0, right: 220, bottom: 30 };
  const MENU: Area = Area { left: 110, top: 34, right: 300, bottom: 200 };

  #[test]
  fn region_is_titles_menu_and_the_gap_between() {
    let r = |p| in_region(p, TITLES, Some(MENU), 4);
    assert!(r((150, 10)));
    assert!(r((150, 32))); // the gap under the bar
    assert!(r((250, 32))); // gap, right of the titles but within the menu's x-range
    assert!(r((250, 100))); // the menu
    assert!(r((303, 100))); // slack
    assert!(!r((350, 100)));
    assert!(!r((50, 10))); // the bar, left of the titles
    assert!(!r((250, 10))); // the bar, right of the titles
    assert!(!r((150, 210)));
    assert!(!in_region((250, 100), TITLES, None, 4));
  }

  #[test]
  fn region_bridges_a_menu_above_the_bar() {
    let bar = Area { left: 100, top: 970, right: 220, bottom: 1000 };
    let menu = Area { left: 110, top: 800, right: 300, bottom: 966 };
    assert!(in_region((150, 968), bar, Some(menu), 0));
    assert!(!in_region((150, 700), bar, Some(menu), 0));
  }

  #[test]
  fn menu_closes_only_after_the_grace_out_of_the_region() {
    let mut l = Leave::new(0, (0, 0));
    assert!(!l.tick(0, (1, 1), true, false, 0)); // arms
    assert!(!l.tick(100, (900, 900), false, false, 0)); // out, grace starts
    assert!(!l.tick(400, (900, 901), false, false, 0)); // 300 ms
    assert!(!l.tick(420, (5, 5), true, false, 0)); // back: cancelled
    assert!(!l.tick(450, (900, 900), false, false, 0));
    assert!(!l.tick(790, (900, 900), false, false, 0));
    assert!(l.tick(800, (900, 900), false, false, 0)); // 350 ms
  }

  #[test]
  fn menu_stays_while_never_entered_held_or_after_keys() {
    // Never inside since opening: not armed.
    let mut l = Leave::new(0, (900, 900));
    assert!(!l.tick(0, (900, 900), false, false, 0));
    assert!(!l.tick(5000, (900, 900), false, false, 0));
    // A button held: no close, and the grace restarts after the release.
    let mut l = Leave::new(0, (0, 0));
    l.tick(0, (1, 1), true, false, 0);
    assert!(!l.tick(100, (900, 900), false, true, 0));
    assert!(!l.tick(2000, (900, 900), false, true, 0));
    assert!(!l.tick(2100, (900, 900), false, false, 0));
    assert!(l.tick(2450, (900, 900), false, false, 0));
    // A key disarms until the pointer moves back inside.
    let mut l = Leave::new(0, (0, 0));
    l.tick(0, (1, 1), true, false, 0);
    assert!(!l.tick(10, (900, 900), false, false, 1));
    assert!(!l.tick(5000, (900, 900), false, false, 1));
    assert!(!l.tick(5010, (1, 1), true, false, 1)); // moved inside: armed again
    assert!(!l.tick(5100, (900, 900), false, false, 1));
    assert!(l.tick(5450, (900, 900), false, false, 1));
  }

  #[test]
  fn window_menu_label_follows_the_state() {
    assert_eq!(items(1, false, true)[1].label, "Maximizar");
    assert_eq!(items(1, true, true)[1].label, "Restaurar");
    assert_eq!(items(1, true, true).last().unwrap().id, CLOSE_ALL);
    assert!(items(9, false, true).is_empty());
  }
}
