//! Win+X (src/menus/PowerMenuView.tsx): the quick menu of Windows tools, with "Desligar ou sair"
//! unfolding lock, sign out, sleep, shut down and restart. Nothing runs until an entry is
//! activated; activating one closes the popup first and runs the action on a worker.

use std::cell::RefCell;
use std::rc::Rc;

use choc_core::host::Menu;
use choc_core::{keyhook, windows_list};
use slint::{ComponentHandle, ModelRc, VecModel};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_D;

use super::{Key, Nav, Out, set_shown, spawn};
use crate::launcher::{self, Action, PowerEntry, restart_entries, shutdown_entries, system_item_by_id};
use crate::popups::{self, Anchor, OpenCtx, PopupKind};
use crate::{PRow, PowerWindow};

// --- Pure logic -----------------------------------------------------------------------------------------

/// What an entry does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Go {
  /// A catalog item of the launcher (settings page or tool), by id.
  Sys(&'static str),
  /// A shell target (`ms-settings:`).
  Launch(&'static str),
  /// `explorer.exe`.
  Explorer,
  /// The launcher in search mode.
  Search,
  /// A `choc_core::launcher::power` action.
  Power(&'static str),
  /// Win+D.
  Desktop,
  /// Folds or unfolds the power actions.
  Toggle,
}

#[derive(Clone, Debug)]
pub struct Entry {
  pub label: String,
  pub glyph: String,
  pub sep: bool,
  pub admin: bool,
  pub expand: bool,
  pub indent: bool,
  pub go: Go,
}

fn sys(id: &'static str, label: Option<&str>, sep: bool) -> Entry {
  match system_item_by_id(id) {
    Some(it) => Entry {
      label: label.unwrap_or(it.name).to_string(),
      glyph: it.glyph.to_string(),
      sep,
      admin: it.admin,
      expand: false,
      indent: false,
      go: Go::Sys(id),
    },
    None => Entry {
      label: label.unwrap_or(id).to_string(),
      glyph: "tool".into(),
      sep,
      admin: false,
      expand: false,
      indent: false,
      go: Go::Sys(id),
    },
  }
}

fn plain(label: &str, glyph: &str, go: Go) -> Entry {
  Entry { label: label.into(), glyph: glyph.into(), sep: false, admin: false, expand: false, indent: false, go }
}

fn power(action: &'static str, label: &str, glyph: &str, first: bool) -> Entry {
  Entry { indent: true, sep: first, ..plain(label, glyph, Go::Power(action)) }
}

fn power_entry((id, label, glyph): PowerEntry) -> Entry {
  power(id.power_name().unwrap_or_default(), label, glyph, false)
}

/// The entries, in the web's order; `open`: the power actions are unfolded; `updates`: Windows
/// has updates waiting for a reboot, so shutdown and restart come with and without them.
pub fn entries(open: bool, updates: bool) -> Vec<Entry> {
  let mut list = vec![
    sys("apps", Some("Aplicativos instalados"), false),
    sys("power", Some("Opções de energia"), false),
    sys("eventvwr", None, false),
    sys("about", Some("Sistema"), false),
    sys("devmgmt", None, false),
    sys("network", Some("Conexões de rede"), false),
    sys("diskmgmt", None, false),
    sys("compmgmt", None, false),
    sys("wt", None, true),
    sys("wt-admin", None, false),
    sys("taskmgr", None, true),
    plain("Configurações", "gear", Go::Launch("ms-settings:")),
    plain("Explorador de Arquivos", "folder", Go::Explorer),
    plain("Pesquisar", "search", Go::Search),
    sys("run", None, false),
    Entry { sep: true, expand: true, ..plain("Desligar ou sair", "power", Go::Toggle) },
  ];
  if open {
    list.push(power("lock", "Bloquear", "lock", true));
    list.push(power("signout", "Sair", "user", false));
    list.push(power("sleep", "Suspender", "clock", false));
    list.extend(shutdown_entries(updates).into_iter().map(power_entry));
    list.extend(restart_entries(updates).into_iter().map(power_entry));
  }
  list.push(Entry { sep: true, ..plain("Área de trabalho", "display", Go::Desktop) });
  list
}

// --- Running an entry -----------------------------------------------------------------------------------

/// Runs the entry's action. Blocking (ShellExecute, COM): call it from a worker. `Search` and
/// `Toggle` are the caller's (they need the UI thread).
fn run(go: &Go) {
  let result = match go {
    Go::Sys(id) => match system_item_by_id(id) {
      Some(it) => launcher::run(&Action::Sys(it.action.clone())).map(|_| ()),
      None => Err(format!("unknown catalog item {id}")),
    },
    Go::Launch(t) => windows_list::launch((*t).into()),
    Go::Explorer => choc_core::powermenu::run_command("explorer.exe".into(), None, false),
    Go::Power(a) => choc_core::launcher::power((*a).into()),
    Go::Desktop => {
      keyhook::win_combo(Some(VK_D));
      Ok(())
    }
    Go::Search | Go::Toggle => Ok(()),
  };
  if let Err(e) = result {
    log::warn!("[powermenu] {go:?}: {e}");
  }
}

// --- View -----------------------------------------------------------------------------------------------

struct State {
  nav: Nav,
  open: bool,
  /// `choc_core::launcher::updates_pending`, read when the menu opens.
  updates: bool,
  entries: Vec<Entry>,
}

struct View {
  win: slint::Weak<PowerWindow>,
  rows: Rc<VecModel<PRow>>,
  st: RefCell<State>,
}

thread_local! {
  static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}

fn with_view<R>(f: impl FnOnce(&Rc<View>) -> R) -> Option<R> {
  VIEW.with(|v| v.borrow().clone()).map(|v| f(&v))
}

impl View {
  fn push(&self) {
    let st = self.st.borrow();
    let rows: Vec<PRow> = st
      .entries
      .iter()
      .map(|e| PRow {
        label: e.label.as_str().into(),
        glyph: e.glyph.as_str().into(),
        sep: e.sep,
        admin: e.admin,
        expand: e.expand,
        indent: e.indent,
        open: e.expand && st.open,
      })
      .collect();
    self.rows.set_vec(rows);
    if let Some(win) = self.win.upgrade() {
      win.set_sel(st.nav.sel() as i32);
    }
  }

  fn push_sel(&self) {
    if let Some(win) = self.win.upgrade() {
      win.set_sel(self.st.borrow().nav.sel() as i32);
    }
  }

  fn activate(&self, i: usize) {
    let Some(go) = self.st.borrow().entries.get(i).map(|e| e.go.clone()) else { return };
    match go {
      Go::Toggle => {
        {
          let mut st = self.st.borrow_mut();
          st.open = !st.open;
          st.entries = entries(st.open, st.updates);
          let n = st.entries.len();
          st.nav.set_count(n);
        }
        self.push();
      }
      Go::Search => popups::open(PopupKind::Launcher, Anchor::Primary, "search"),
      go => {
        popups::hide(PopupKind::PowerMenu, false);
        spawn("powermenu-run", move || run(&go));
      }
    }
  }

  fn key(&self, code: i32) {
    let Some(key) = Key::from_code(code) else { return };
    let out = self.st.borrow_mut().nav.press(key);
    match out {
      Out::Close => popups::hide(PopupKind::PowerMenu, false),
      Out::Activate(i) => self.activate(i),
      Out::Moved(_) => self.push_sel(),
      Out::Delete(_) | Out::None => {}
    }
  }

  fn hover(&self, i: usize) {
    let moved = {
      let mut st = self.st.borrow_mut();
      let before = st.nav.sel();
      st.nav.set_sel(i);
      before != st.nav.sel()
    };
    if moved {
      self.push_sel();
    }
  }
}

pub fn install(win: &PowerWindow) {
  let rows = Rc::new(VecModel::<PRow>::default());
  win.set_rows(ModelRc::from(rows.clone()));
  let list = entries(false, false);
  let mut nav = Nav::new(1);
  nav.set_count(list.len());
  let state = State { nav, open: false, updates: false, entries: list };
  let view = Rc::new(View { win: win.as_weak(), rows, st: RefCell::new(state) });
  VIEW.with(|c| *c.borrow_mut() = Some(view));

  win.on_key(|c| {
    with_view(|v| v.key(c));
  });
  win.on_hovered(|i| {
    with_view(|v| v.hover(i.max(0) as usize));
  });
  win.on_choose(|i| {
    with_view(|v| v.activate(i.max(0) as usize));
  });
}

pub fn prepare(_ctx: &OpenCtx) {
  set_shown(Menu::PowerMenu, true);
  with_view(|v| {
    {
      let mut st = v.st.borrow_mut();
      st.open = false;
      // Two registry reads: cheap enough here, and fresh each time the menu opens.
      st.updates = choc_core::launcher::updates_pending();
      st.entries = entries(false, st.updates);
      let n = st.entries.len();
      st.nav.set_count(n);
      st.nav.set_sel(0);
    }
    v.push();
  });
}

pub fn after_show() {
  with_view(|v| {
    if let Some(win) = v.win.upgrade() {
      win.invoke_reset_scroll();
      win.invoke_focus_panel();
    }
  });
}

pub fn hidden() {
  set_shown(Menu::PowerMenu, false);
}

#[cfg(test)]
mod tests {
  use super::*;

  fn labels(list: &[Entry]) -> Vec<&str> {
    list.iter().map(|e| e.label.as_str()).collect()
  }

  #[test]
  fn folded_menu_has_the_web_entries_in_order() {
    let list = entries(false, true);
    assert_eq!(list.len(), 17);
    assert_eq!(list[0].label, "Aplicativos instalados");
    assert_eq!(list[15].label, "Desligar ou sair");
    assert!(list[15].expand && list[15].sep);
    assert_eq!(list[16].label, "Área de trabalho");
    assert!(!labels(&list).contains(&"Bloquear"));
  }

  #[test]
  fn unfolding_inserts_the_five_power_actions_before_the_desktop() {
    let list = entries(true, false);
    assert_eq!(list.len(), 22);
    let power: Vec<&Entry> = list.iter().filter(|e| matches!(e.go, Go::Power(_))).collect();
    assert_eq!(power.len(), 5);
    assert!(power.iter().all(|e| e.indent));
    assert!(power[0].sep && !power[1].sep);
    assert_eq!(list[21].go, Go::Desktop);
    assert_eq!(list[16].go, Go::Power("lock"));
    assert_eq!(list[20].go, Go::Power("restart"));
  }

  #[test]
  fn pending_updates_split_shutdown_and_restart() {
    let list = entries(true, true);
    assert_eq!(list.len(), 24);
    let power: Vec<(&str, &Go)> = list.iter().filter(|e| matches!(e.go, Go::Power(_))).map(|e| (e.label.as_str(), &e.go)).collect();
    assert_eq!(
      power[3..],
      [
        ("Atualizar e desligar", &Go::Power("update-shutdown")),
        ("Desligar sem atualizar", &Go::Power("shutdown")),
        ("Atualizar e reiniciar", &Go::Power("update-restart")),
        ("Reiniciar sem atualizar", &Go::Power("restart")),
      ]
    );
    assert_eq!(list[23].go, Go::Desktop);
  }

  #[test]
  fn every_catalog_entry_exists_and_admin_ones_are_badged() {
    for e in entries(true, true) {
      if let Go::Sys(id) = e.go {
        assert!(system_item_by_id(id).is_some(), "missing catalog item {id}");
      }
    }
    let list = entries(false, false);
    let wt_admin = list.iter().find(|e| e.go == Go::Sys("wt-admin")).unwrap();
    assert!(wt_admin.admin);
    let wt = list.iter().find(|e| e.go == Go::Sys("wt")).unwrap();
    assert!(!wt.admin && wt.sep);
  }

  #[test]
  fn catalog_labels_are_overridden_where_the_web_does() {
    let list = entries(false, false);
    assert_eq!(list[1].label, "Opções de energia");
    assert_eq!(list[2].label, system_item_by_id("eventvwr").unwrap().name);
  }
}
