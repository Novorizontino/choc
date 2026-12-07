//! Win+P (src/menus/ProjectView.tsx): the four display modes as a 2 x 2 grid. The current mode
//! and the display count are read on a worker every time it opens (QueryDisplayConfig can take a
//! moment); choosing a mode runs `SetDisplayConfig` on a worker (it blocks while the displays
//! switch).

use std::cell::RefCell;
use std::rc::Rc;

use choc_core::display;
use choc_core::host::Menu;
use slint::{ComponentHandle, ModelRc, VecModel};

use super::{Key, Nav, Out, set_shown, spawn};
use crate::popups::{self, OpenCtx, PopupKind};
use crate::{PTile, ProjectWindow};

/// (mode id, label, needs two displays).
pub const MODES: [(&str, &str, bool); 4] = [
  ("internal", "Somente tela do PC", false),
  ("clone", "Duplicar", true),
  ("extend", "Estender", true),
  ("external", "Somente segunda tela", true),
];

/// Index of a mode in `MODES` (the first one for an unknown id).
pub fn mode_index(mode: &str) -> usize {
  MODES.iter().position(|m| m.0 == mode).unwrap_or(0)
}

/// Can tile `i` be chosen with `count` displays connected?
pub fn available(i: usize, count: u32) -> bool {
  MODES.get(i).is_some_and(|m| !m.2 || count >= 2)
}

struct State {
  nav: Nav,
  current: String,
  count: u32,
  /// The selection was moved by the user: the refresh no longer resets it to the current mode.
  touched: bool,
}

struct View {
  win: slint::Weak<ProjectWindow>,
  tiles: Rc<VecModel<PTile>>,
  st: RefCell<State>,
}

thread_local! {
  static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}

fn with_view<R>(f: impl FnOnce(&Rc<View>) -> R) -> Option<R> {
  VIEW.with(|v| v.borrow().clone()).map(|v| f(&v))
}

impl View {
  fn push_sel(&self) {
    if let Some(win) = self.win.upgrade() {
      win.set_sel(self.st.borrow().nav.sel() as i32);
    }
  }

  fn push(&self) {
    let st = self.st.borrow();
    let tiles: Vec<PTile> = MODES
      .iter()
      .enumerate()
      .map(|(i, (mode, label, _))| PTile {
        label: (*label).into(),
        kind: i as i32,
        current: *mode == st.current,
        disabled: !available(i, st.count),
      })
      .collect();
    self.tiles.set_vec(tiles);
    if let Some(win) = self.win.upgrade() {
      win.set_single(st.count < 2);
      win.set_sel(st.nav.sel() as i32);
    }
  }

  fn choose(&self, i: usize) {
    let (mode, ok) = {
      let st = self.st.borrow();
      (MODES.get(i).map(|m| m.0), available(i, st.count))
    };
    let Some(mode) = mode.filter(|_| ok) else { return };
    spawn("display-mode", move || {
      if let Err(e) = display::set_display_mode(mode.to_string()) {
        log::warn!("[project] {e}");
      }
    });
    popups::hide(PopupKind::Project, false);
  }

  fn key(&self, code: i32) {
    let Some(key) = Key::from_code(code) else { return };
    let out = {
      let mut st = self.st.borrow_mut();
      let out = st.nav.press(key);
      if matches!(out, Out::Moved(_)) {
        st.touched = true;
      }
      out
    };
    match out {
      Out::Close => popups::hide(PopupKind::Project, false),
      Out::Activate(i) => self.choose(i),
      Out::Moved(_) => self.push_sel(),
      Out::Delete(_) | Out::None => {}
    }
  }

  fn hover(&self, i: usize) {
    let moved = {
      let mut st = self.st.borrow_mut();
      let before = st.nav.sel();
      st.nav.set_sel(i);
      st.touched = true;
      before != st.nav.sel()
    };
    if moved {
      self.push_sel();
    }
  }

  /// The worker's answer.
  fn loaded(&self, mode: String, count: u32) {
    {
      let mut st = self.st.borrow_mut();
      st.current = mode;
      st.count = count;
      if !st.touched {
        let i = mode_index(&st.current);
        st.nav.set_sel(i);
      }
    }
    self.push();
  }
}

pub fn install(win: &ProjectWindow) {
  let tiles = Rc::new(VecModel::<PTile>::default());
  win.set_tiles(ModelRc::from(tiles.clone()));
  let mut nav = Nav::new(2);
  nav.set_count(MODES.len());
  let view = Rc::new(View {
    win: win.as_weak(),
    tiles,
    st: RefCell::new(State { nav, current: "internal".into(), count: 1, touched: false }),
  });
  VIEW.with(|c| *c.borrow_mut() = Some(view));

  win.on_key(|c| {
    with_view(|v| v.key(c));
  });
  win.on_hovered(|i| {
    with_view(|v| v.hover(i.max(0) as usize));
  });
  win.on_choose(|i| {
    with_view(|v| v.choose(i.max(0) as usize));
  });
}

pub fn prepare(_ctx: &OpenCtx) {
  set_shown(Menu::Project, true);
  with_view(|v| {
    {
      let mut st = v.st.borrow_mut();
      st.touched = false;
      let i = mode_index(&st.current);
      st.nav.set_sel(i);
    }
    v.push();
  });
}

pub fn after_show() {
  with_view(|v| {
    if let Some(win) = v.win.upgrade() {
      win.invoke_focus_panel();
    }
  });
  spawn("project-read", || {
    let mode = display::current_mode().to_string();
    let count = display::display_count();
    let _ = slint::invoke_from_event_loop(move || {
      with_view(|v| v.loaded(mode, count));
    });
  });
}

pub fn hidden() {
  set_shown(Menu::Project, false);
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn mode_ids_map_to_tiles() {
    assert_eq!(mode_index("internal"), 0);
    assert_eq!(mode_index("clone"), 1);
    assert_eq!(mode_index("extend"), 2);
    assert_eq!(mode_index("external"), 3);
    assert_eq!(mode_index("nonsense"), 0);
  }

  #[test]
  fn one_screen_only_allows_the_pc_screen() {
    assert!(available(0, 1));
    assert!(!available(1, 1));
    assert!(!available(2, 1));
    assert!(!available(3, 1));
    assert!(available(1, 2));
    assert!(!available(4, 2));
  }
}
