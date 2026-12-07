//! The four small menus (src/menus/*): project (Win+P), cast (Win+K), clipboard (Win+V) and the
//! power menu (Win+X).
//!
//! They share the keyboard navigation (`Nav`, the port of `useMenu.ts`): the Slint `MenuKeys`
//! component turns key presses into the codes below, each menu feeds them to its `Nav` and acts
//! on the `Out` it gets back. The core also needs to know whether a menu is on screen (cast
//! discovery and clipboard pushes stop when it is hidden): `shown` answers from flags the
//! popup hooks keep.

use std::sync::atomic::{AtomicBool, Ordering};

use choc_core::Event;
use choc_core::host::Menu;

pub mod cast_menu;
pub mod clipboard_menu;
pub mod power_menu;
pub mod project_menu;

// --- Keyboard navigation (pure) -----------------------------------------------------------------------

/// Key codes sent by `MenuKeys` (ui/menus/parts.slint). Keep in step with that file.
pub const KEY_UP: i32 = 1;
pub const KEY_DOWN: i32 = 2;
pub const KEY_LEFT: i32 = 3;
pub const KEY_RIGHT: i32 = 4;
pub const KEY_HOME: i32 = 5;
pub const KEY_END: i32 = 6;
pub const KEY_ENTER: i32 = 7;
pub const KEY_ESCAPE: i32 = 8;
pub const KEY_DELETE: i32 = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
  Up,
  Down,
  Left,
  Right,
  Home,
  End,
  /// Enter or Space.
  Enter,
  Escape,
  Delete,
}

impl Key {
  pub fn from_code(code: i32) -> Option<Key> {
    Some(match code {
      KEY_UP => Key::Up,
      KEY_DOWN => Key::Down,
      KEY_LEFT => Key::Left,
      KEY_RIGHT => Key::Right,
      KEY_HOME => Key::Home,
      KEY_END => Key::End,
      KEY_ENTER => Key::Enter,
      KEY_ESCAPE => Key::Escape,
      KEY_DELETE => Key::Delete,
      _ => return None,
    })
  }
}

/// What a key press asks the menu to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Out {
  /// Nothing (a key that does not apply, or an empty list).
  None,
  /// The selection moved to this index.
  Moved(usize),
  Activate(usize),
  Delete(usize),
  Close,
}

/// Selection of a list or grid. Up/Down move by `cols` and wrap around (like the web hook),
/// Left/Right move by one only when the entries form a grid (`cols > 1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nav {
  count: usize,
  cols: usize,
  sel: usize,
}

impl Nav {
  pub fn new(cols: usize) -> Nav {
    Nav { count: 0, cols: cols.max(1), sel: 0 }
  }

  pub fn sel(&self) -> usize {
    self.sel
  }

  /// The number of entries changed: keeps the selection inside.
  pub fn set_count(&mut self, count: usize) {
    self.count = count;
    self.sel = self.sel.min(count.saturating_sub(1));
  }

  pub fn set_sel(&mut self, sel: usize) {
    self.sel = sel.min(self.count.saturating_sub(1));
  }

  fn step(&self, delta: isize) -> usize {
    let n = self.count as isize;
    (((self.sel as isize + delta) % n + n) % n) as usize
  }

  pub fn press(&mut self, key: Key) -> Out {
    if key == Key::Escape {
      return Out::Close;
    }
    if self.count == 0 {
      return Out::None;
    }
    let cols = self.cols as isize;
    let target = match key {
      Key::Down => self.step(cols),
      Key::Up => self.step(-cols),
      Key::Right if self.cols > 1 => self.step(1),
      Key::Left if self.cols > 1 => self.step(-1),
      Key::Home => 0,
      Key::End => self.count - 1,
      Key::Enter => return Out::Activate(self.sel),
      Key::Delete => return Out::Delete(self.sel),
      _ => return Out::None,
    };
    self.sel = target;
    Out::Moved(target)
  }
}

// --- Visibility flags (read by the core's threads) ------------------------------------------------------

static SHOWN: [AtomicBool; 4] = [const { AtomicBool::new(false) }; 4];

fn slot(m: Menu) -> &'static AtomicBool {
  &SHOWN[match m {
    Menu::Project => 0,
    Menu::Cast => 1,
    Menu::Clipboard => 2,
    Menu::PowerMenu => 3,
  }]
}

/// `Host::menu_shown`: is the popup of this menu on screen? Callable from any thread.
pub fn shown(m: Menu) -> bool {
  slot(m).load(Ordering::SeqCst)
}

pub(crate) fn set_shown(m: Menu, on: bool) {
  slot(m).store(on, Ordering::SeqCst);
}

/// Core events the menus follow (called by the bar controller for every event).
pub fn on_event(ev: &Event) {
  cast_menu::on_event(ev);
  clipboard_menu::on_event(ev);
}

// --- Shared helpers -------------------------------------------------------------------------------------

/// Runs `f` on its own thread (blocking calls), logging a failure to start.
pub(crate) fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
  if let Err(e) = std::thread::Builder::new().name(format!("choc-menu-{name}")).spawn(f) {
    log::warn!("[menus] could not start {name}: {e}");
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn nav(count: usize, cols: usize) -> Nav {
    let mut n = Nav::new(cols);
    n.set_count(count);
    n
  }

  #[test]
  fn list_wraps_both_ways() {
    let mut n = nav(3, 1);
    assert_eq!(n.press(Key::Down), Out::Moved(1));
    assert_eq!(n.press(Key::Down), Out::Moved(2));
    assert_eq!(n.press(Key::Down), Out::Moved(0));
    assert_eq!(n.press(Key::Up), Out::Moved(2));
  }

  #[test]
  fn left_right_do_nothing_in_a_list() {
    let mut n = nav(3, 1);
    assert_eq!(n.press(Key::Right), Out::None);
    assert_eq!(n.press(Key::Left), Out::None);
    assert_eq!(n.sel(), 0);
  }

  #[test]
  fn grid_moves_by_rows_and_columns() {
    let mut n = nav(4, 2);
    assert_eq!(n.press(Key::Right), Out::Moved(1));
    assert_eq!(n.press(Key::Down), Out::Moved(3));
    assert_eq!(n.press(Key::Down), Out::Moved(1)); // wraps like the web hook
    assert_eq!(n.press(Key::Left), Out::Moved(0));
    assert_eq!(n.press(Key::Left), Out::Moved(3));
  }

  #[test]
  fn home_and_end_jump() {
    let mut n = nav(5, 1);
    assert_eq!(n.press(Key::End), Out::Moved(4));
    assert_eq!(n.press(Key::Home), Out::Moved(0));
  }

  #[test]
  fn enter_and_delete_report_the_selection() {
    let mut n = nav(3, 1);
    n.press(Key::Down);
    assert_eq!(n.press(Key::Enter), Out::Activate(1));
    assert_eq!(n.press(Key::Delete), Out::Delete(1));
  }

  #[test]
  fn escape_always_closes_and_empty_lists_ignore_the_rest() {
    let mut n = nav(0, 1);
    assert_eq!(n.press(Key::Escape), Out::Close);
    assert_eq!(n.press(Key::Down), Out::None);
    assert_eq!(n.press(Key::Enter), Out::None);
    assert_eq!(n.press(Key::Delete), Out::None);
  }

  #[test]
  fn shrinking_the_list_clamps_the_selection() {
    let mut n = nav(5, 1);
    n.press(Key::End);
    n.set_count(2);
    assert_eq!(n.sel(), 1);
    n.set_count(0);
    assert_eq!(n.sel(), 0);
    n.set_sel(9);
    assert_eq!(n.sel(), 0);
  }

  #[test]
  fn key_codes_round_trip() {
    for c in 1..=9 {
      assert!(Key::from_code(c).is_some());
    }
    assert_eq!(Key::from_code(0), None);
    assert_eq!(Key::from_code(10), None);
  }
}
