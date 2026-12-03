//! The mac style's menu bar content: the name of the app in front and Choc's own menus
//! (Arquivo, Janela) that act on that app's front window. Pure logic only; `bar.rs` wires it.

use crate::context_menu::Item;
use crate::groups::AppGroup;
use choc_core::windows_list::AppWindow;

/// Shown when no app window is in front.
pub const DESKTOP_NAME: &str = "Área de trabalho";

// Menu indexes (the `menu-clicked` argument of bar.slint): 0 Arquivo, 1 Janela.

pub const NEW_WINDOW: &str = "mb-new-window";
pub const REVEAL: &str = "mb-reveal";
pub const CLOSE: &str = "mb-close";
pub const MINIMIZE: &str = "mb-minimize";
pub const MAXIMIZE: &str = "mb-maximize";
pub const CLOSE_ALL: &str = "mb-close-all";

/// The group that owns the foreground window, if any.
pub fn active_group(groups: &[AppGroup]) -> Option<&AppGroup> {
  groups.iter().find(|g| g.windows.iter().any(|w| w.is_active))
}

/// The foreground window of a group.
pub fn active_window(g: &AppGroup) -> Option<&AppWindow> {
  g.windows.iter().find(|w| w.is_active)
}

/// The name for the bar: the app in front, or the desktop's.
pub fn active_name(groups: &[AppGroup]) -> String {
  match active_group(groups) {
    Some(g) if !g.name.trim().is_empty() => g.name.clone(),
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

  fn win(active: bool) -> AppWindow {
    AppWindow {
      hwnd: 1,
      title: "t".into(),
      exe: r"C:\a.exe".into(),
      app_id: "a".into(),
      app_name: "A".into(),
      icon_key: String::new(),
      is_active: active,
      is_minimized: false,
    }
  }

  fn group(name: &str, active: bool) -> AppGroup {
    AppGroup {
      key: format!("w:{name}"),
      name: name.into(),
      icon_key: String::new(),
      pinned: None,
      windows: vec![win(active)],
      running: true,
      active,
    }
  }

  #[test]
  fn name_is_the_active_group_or_the_desktop() {
    assert_eq!(active_name(&[group("Notas", false), group("Chrome", true)]), "Chrome");
    assert_eq!(active_name(&[group("Notas", false)]), DESKTOP_NAME);
    assert_eq!(active_name(&[]), DESKTOP_NAME);
    assert_eq!(active_name(&[group(" ", true)]), DESKTOP_NAME);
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
  fn window_menu_label_follows_the_state() {
    assert_eq!(items(1, false, true)[1].label, "Maximizar");
    assert_eq!(items(1, true, true)[1].label, "Restaurar");
    assert_eq!(items(1, true, true).last().unwrap().id, CLOSE_ALL);
    assert!(items(9, false, true).is_empty());
  }
}
