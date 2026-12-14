//! The menu bar content: the name of the app in front on the bar's monitor and Choc's own
//! menus (Arquivo, Janela) that act on that app's front window there. Pure logic only; `bar.rs` wires it.

use crate::context_menu::Item;
use crate::groups::AppGroup;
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

  #[test]
  fn window_menu_label_follows_the_state() {
    assert_eq!(items(1, false, true)[1].label, "Maximizar");
    assert_eq!(items(1, true, true)[1].label, "Restaurar");
    assert_eq!(items(1, true, true).last().unwrap().id, CLOSE_ALL);
    assert!(items(9, false, true).is_empty());
  }
}
