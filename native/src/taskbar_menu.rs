//! The right-click menu of an app button, laid out like Windows 11's taskbar jump list: the app's
//! own sections (jump list: Fixado, Recentes / Frequentes, its categories, Tarefas), then a new
//! instance, pin / unpin, Abrir local do arquivo, Executar como administrador, Finalizar tarefa,
//! and the close entries last. Shift+right-click gives the window's system menu instead
//! (`system_rows`). Pure: the bar gathers the facts (`Facts`) and runs the chosen `Act`.

use choc_core::jumplist::{JumpItem, JumpList};

use crate::context_menu::Item;

/// What a row does. A row's `key` is its 1-based index into the acts of its menu.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
  Jump(JumpItem),
  /// A new instance (the app's launch target).
  Launch,
  Pin,
  /// Explorer on this exe's folder, the exe selected.
  Reveal(String),
  RunAsAdmin(String),
  EndTask,
  CloseAll,
  /// A system menu command for one window.
  Sys { hwnd: isize, sc: u32 },
  /// For every window of the group (several windows, Shift+right-click).
  RestoreAll,
  MinimizeAll,
}

/// What the menu needs to know about the group.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
  pub running: bool,
  pub pinned: bool,
  pub windows: usize,
  /// The app's exe when it is a real file Choc can show and start (not a UWP frame host).
  pub exe: Option<String>,
  /// A desktop app (not packaged): "Executar como administrador" makes sense.
  pub desktop: bool,
  /// Some window's process can be ended (not only the shell's or protected ones).
  pub can_end: bool,
  /// Every window runs elevated over Choc: posts to them are dropped (UIPI).
  pub all_blocked: bool,
}

const JUMP: &str = "jump";
const HEAD: &str = "jump-head";
const MORE: &str = "jump-more";
const LAUNCH: &str = "launch";
const PIN: &str = "pin";
const REVEAL: &str = "reveal";
const RUNAS: &str = "runas";
const END: &str = "end-task";
const CLOSE: &str = "close";

/// Rows of a section shown inline; the rest go under "Mais".
fn inline_cap(sections: usize) -> usize {
  if sections <= 1 { 8 } else { 5 }
}

fn keyed(mut it: Item, acts: &mut Vec<Act>, act: Act) -> Item {
  acts.push(act);
  it.key = acts.len() as u32;
  it
}

/// The rows of an app's menu and what each does (by `Item::key`).
pub fn rows(f: &Facts, jl: Option<&JumpList>) -> (Vec<Item>, Vec<Act>) {
  let mut items: Vec<Item> = Vec::new();
  let mut acts: Vec<Act> = Vec::new();
  let sections: Vec<_> = jl.map(|j| j.sections.iter().filter(|s| !s.items.is_empty()).collect()).unwrap_or_default();
  let cap = inline_cap(sections.len());
  for s in &sections {
    // A dim, inert heading row, like the shell's section titles.
    items.push(Item { sep: !items.is_empty(), disabled: true, ..Item::new(HEAD, s.title.clone(), "") });
    let jump = |j: &JumpItem, acts: &mut Vec<Act>| keyed(Item::new(JUMP, j.title.clone(), ""), acts, Act::Jump(j.clone()));
    for j in s.items.iter().take(cap) {
      items.push(jump(j, &mut acts));
    }
    if s.items.len() > cap {
      let sub: Vec<Item> = s.items[cap..].iter().map(|j| jump(j, &mut acts)).collect();
      items.push(Item { submenu: sub, ..Item::new(MORE, "Mais", "") });
    }
  }
  let label = if f.running { "Nova janela" } else { "Abrir" };
  items.push(keyed(Item { sep: !items.is_empty(), ..Item::new(LAUNCH, label, "plus") }, &mut acts, Act::Launch));
  if f.pinned || f.windows > 0 {
    let label = if f.pinned { "Desafixar da barra de tarefas" } else { "Fixar na barra de tarefas" };
    items.push(keyed(Item::new(PIN, label, "pin"), &mut acts, Act::Pin));
  }
  if let Some(exe) = &f.exe {
    items.push(keyed(Item::new(REVEAL, "Abrir local do arquivo", ""), &mut acts, Act::Reveal(exe.clone())));
    if f.desktop {
      items.push(keyed(Item::new(RUNAS, "Executar como administrador", ""), &mut acts, Act::RunAsAdmin(exe.clone())));
    }
  }
  if f.windows > 0 {
    let end = Item { sep: true, disabled: !f.can_end, ..Item::new(END, "Finalizar tarefa", "") };
    items.push(keyed(end, &mut acts, Act::EndTask));
    let label = if f.windows > 1 { "Fechar todas as janelas" } else { "Fechar janela" };
    let close = Item { danger: true, disabled: f.all_blocked, ..Item::new(CLOSE, label, "close") };
    items.push(keyed(close, &mut acts, Act::CloseAll));
  }
  (items, acts)
}

/// Window states the system menu's entries depend on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WinState {
  pub minimized: bool,
  pub maximized: bool,
}

const SC_SIZE: u32 = 0xF000;
const SC_MOVE: u32 = 0xF010;
const SC_MINIMIZE: u32 = 0xF020;
const SC_MAXIMIZE: u32 = 0xF030;
const SC_CLOSE: u32 = 0xF060;
const SC_RESTORE: u32 = 0xF120;

/// Whether a standard system command applies in `w` (the app's own copy of the menu is only
/// brought up to date when it opens on screen, so its states can be stale). None: not one of
/// the standard ones, keep the app's state.
pub fn sys_enabled(sc: u32, w: WinState) -> Option<bool> {
  let normal = !w.minimized && !w.maximized;
  Some(match sc & 0xFFF0 {
    SC_RESTORE => !normal,
    SC_MOVE | SC_SIZE => normal,
    SC_MINIMIZE => !w.minimized,
    SC_MAXIMIZE => !w.maximized,
    SC_CLOSE => true,
    _ => return None,
  })
}

/// The Shift+right-click menu for a group of several windows (one window shows its own system
/// menu): restore, minimize or close them all.
pub fn group_sys_rows(windows: usize, all_blocked: bool) -> (Vec<Item>, Vec<Act>) {
  let mut acts = Vec::new();
  let items = vec![
    keyed(Item { disabled: all_blocked, ..Item::new("restore-all", "Restaurar todas as janelas", "") }, &mut acts, Act::RestoreAll),
    keyed(Item { disabled: all_blocked, ..Item::new("minimize-all", "Minimizar todas as janelas", "") }, &mut acts, Act::MinimizeAll),
    keyed(
      Item { sep: true, danger: true, disabled: all_blocked, ..Item::new(CLOSE, format!("Fechar todas as janelas ({windows})"), "close") },
      &mut acts,
      Act::CloseAll,
    ),
  ];
  (items, acts)
}

/// The act of a chosen row's key.
pub fn act_of(acts: &[Act], key: u32) -> Option<&Act> {
  acts.get((key as usize).checked_sub(1)?)
}

#[cfg(test)]
mod tests {
  use super::*;
  use choc_core::jumplist::{Section, SectionKind};

  fn labels(items: &[Item]) -> Vec<&str> {
    items.iter().map(|i| i.label.as_str()).collect()
  }

  fn item(t: &str) -> JumpItem {
    JumpItem { title: t.into(), file: format!("C:\\{t}"), args: String::new(), dir: String::new() }
  }

  #[test]
  fn running_desktop_app_has_every_entry_closes_last() {
    let f = Facts { running: true, pinned: true, windows: 1, exe: Some("c:\\a\\a.exe".into()), desktop: true, can_end: true, all_blocked: false };
    let (items, acts) = rows(&f, None);
    assert_eq!(
      labels(&items),
      ["Nova janela", "Desafixar da barra de tarefas", "Abrir local do arquivo", "Executar como administrador", "Finalizar tarefa", "Fechar janela"]
    );
    let last = items.last().unwrap();
    assert!(last.danger && !last.disabled);
    assert_eq!(act_of(&acts, last.key), Some(&Act::CloseAll));
    assert_eq!(act_of(&acts, items[3].key), Some(&Act::RunAsAdmin("c:\\a\\a.exe".into())));
    assert_eq!(act_of(&acts, 0), None);
  }

  #[test]
  fn close_entries_follow_the_window_count() {
    let mut f = Facts { running: true, windows: 3, can_end: true, ..Facts::default() };
    let (items, _) = rows(&f, None);
    assert_eq!(labels(&items), ["Nova janela", "Fixar na barra de tarefas", "Finalizar tarefa", "Fechar todas as janelas"]);
    // Elevated windows: nothing Choc posts reaches them.
    f.all_blocked = true;
    f.can_end = false;
    let (items, _) = rows(&f, None);
    assert!(items.iter().rev().take(2).all(|i| i.disabled));
  }

  #[test]
  fn a_pinned_app_that_is_not_running_only_opens_and_unpins() {
    let f = Facts { pinned: true, exe: Some("c:\\a.exe".into()), desktop: false, ..Facts::default() };
    let (items, _) = rows(&f, None);
    assert_eq!(labels(&items), ["Abrir", "Desafixar da barra de tarefas", "Abrir local do arquivo"]);
  }

  #[test]
  fn jump_list_sections_come_first_with_inert_headings() {
    let jl = JumpList {
      sections: vec![
        Section { kind: SectionKind::Pinned, title: "Fixado".into(), items: (0..7).map(|i| item(&format!("p{i}"))).collect() },
        Section { kind: SectionKind::Tasks, title: "Tarefas".into(), items: vec![item("Nova janela anônima")] },
        Section { kind: SectionKind::Recent, title: "Recentes".into(), items: vec![] },
      ],
    };
    let f = Facts { running: true, windows: 1, ..Facts::default() };
    let (items, acts) = rows(&f, Some(&jl));
    assert_eq!(&labels(&items)[..8], ["Fixado", "p0", "p1", "p2", "p3", "p4", "Mais", "Tarefas"]);
    assert!(items[0].disabled && !items[0].sep);
    assert!(items[7].disabled && items[7].sep);
    assert_eq!(items[6].submenu.len(), 2);
    assert_eq!(act_of(&acts, items[6].submenu[1].key), Some(&Act::Jump(item("p6"))));
    assert_eq!(items[8].label, "Nova janela anônima");
    // The app's own entries follow, under a line.
    assert!(items[9].sep && items[9].label == "Nova janela");
    // One section: up to 8 inline.
    let one = JumpList { sections: vec![jl.sections[0].clone()] };
    let (items, _) = rows(&f, Some(&one));
    assert!(!items.iter().any(|i| i.label == "Mais"));
  }

  #[test]
  fn system_states_follow_the_window() {
    let normal = WinState::default();
    let max = WinState { maximized: true, ..normal };
    let min = WinState { minimized: true, ..normal };
    assert_eq!(sys_enabled(SC_RESTORE, normal), Some(false));
    assert_eq!(sys_enabled(SC_RESTORE, max), Some(true));
    assert_eq!(sys_enabled(SC_MOVE, max), Some(false));
    assert_eq!(sys_enabled(SC_SIZE | 0x8, normal), Some(true));
    assert_eq!(sys_enabled(SC_MINIMIZE, min), Some(false));
    assert_eq!(sys_enabled(SC_MAXIMIZE, max), Some(false));
    assert_eq!(sys_enabled(0x1234, normal), None);
    let (items, acts) = group_sys_rows(3, false);
    assert_eq!(labels(&items), ["Restaurar todas as janelas", "Minimizar todas as janelas", "Fechar todas as janelas (3)"]);
    assert_eq!(act_of(&acts, items[1].key), Some(&Act::MinimizeAll));
  }
}
