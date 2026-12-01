//! A generic context menu popup (`ui/menus/context.slint`): a list of entries (label, optional
//! icon, id) with an optional heading, opened next to whatever asked for it through the popup
//! manager (`PopupKind::ContextMenu`, `Placement::Flyout`: above a bottom bar's button, below a
//! top bar's, beside a left / right bar's). The caller passes a callback that gets the chosen
//! entry's id; the menu hides before it runs. Keyboard: Up / Down / Home / End move, Enter
//! activates, Esc closes (the shared `menus::Nav`); a click outside closes it (focus loss).
//!
//! The bar's app buttons use it for their right-click menu. UI thread only.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use slint::{ComponentHandle, Image, ModelRc, VecModel, Weak};

use crate::menus::{Key, Nav, Out};
use crate::popups::{self, Anchor, OpenCtx, PopupKind};
use crate::{ContextMenuWindow, CtxItem};

/// Layout of ui/widgets/context-menu.slint and ui/menus/context.slint, logical px.
pub const ROW_H: f32 = 32.0;
pub const SEP_H: f32 = 9.0;
pub const PAD: f32 = 5.0;
pub const HEADING_H: f32 = 36.0;
pub const WIDTH: f32 = 220.0;

/// One entry. `glyph`: a Glyph id or "pin" / "plus" / "close", empty for none; `sep`: a line above.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
  pub id: &'static str,
  pub label: String,
  pub glyph: &'static str,
  pub sep: bool,
  pub danger: bool,
}

impl Item {
  pub fn new(id: &'static str, label: impl Into<String>, glyph: &'static str) -> Item {
    Item { id, label: label.into(), glyph, sep: false, danger: false }
  }
}

/// A menu to show: heading (empty: none) with an optional icon, the entries, and what to do
/// with the chosen entry (its id and its row index).
pub struct Menu {
  pub heading: String,
  pub icon: Option<Image>,
  pub items: Vec<Item>,
  pub on_choose: Box<dyn Fn(&'static str, usize)>,
}

/// Height of the menu in logical px.
pub fn menu_height(items: &[Item], heading: bool) -> f32 {
  let rows: f32 = items.iter().map(|i| ROW_H + if i.sep { SEP_H } else { 0.0 }).sum();
  PAD * 2.0 + if heading { HEADING_H } else { 0.0 } + rows
}

/// The keyboard of a menu whose selection starts hidden (nothing highlighted until a key or the
/// pointer picks a row, like Windows menus). Returns what the key asks for.
pub fn press(nav: &mut Nav, active: &mut bool, key: Key) -> Out {
  if !*active {
    match key {
      Key::Down | Key::Home => {
        nav.set_sel(0);
        *active = true;
        return Out::Moved(nav.sel());
      }
      Key::Up | Key::End => {
        nav.set_sel(usize::MAX);
        *active = true;
        return Out::Moved(nav.sel());
      }
      Key::Escape => return Out::Close,
      _ => return Out::None,
    }
  }
  nav.press(key)
}

struct View {
  win: Weak<ContextMenuWindow>,
  model: Rc<VecModel<CtxItem>>,
  nav: RefCell<Nav>,
  /// A row is highlighted (keyboard or pointer).
  active: Cell<bool>,
  /// The menu being shown (or about to be).
  menu: RefCell<Option<Menu>>,
  /// Who asked for the last menu shown (`show_for`), empty for `show`.
  owner: RefCell<String>,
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
      win.set_sel(if self.active.get() { self.nav.borrow().sel() as i32 } else { -1 });
    }
  }

  fn key(&self, code: i32) {
    let Some(key) = Key::from_code(code) else { return };
    let out = {
      let mut nav = self.nav.borrow_mut();
      let mut active = self.active.get();
      let out = press(&mut nav, &mut active, key);
      self.active.set(active);
      out
    };
    match out {
      Out::Moved(_) => self.push_sel(),
      Out::Activate(i) => self.choose(i),
      Out::Close => popups::hide(PopupKind::ContextMenu, false),
      Out::None | Out::Delete(_) => {}
    }
  }

  fn hover(&self, i: usize) {
    self.nav.borrow_mut().set_sel(i);
    self.active.set(true);
    self.push_sel();
  }

  fn choose(&self, i: usize) {
    let Some(menu) = self.menu.borrow_mut().take() else { return };
    let Some(id) = menu.items.get(i).map(|it| it.id) else { return };
    popups::hide(PopupKind::ContextMenu, false);
    (menu.on_choose)(id, i);
  }
}

/// Wires the window. Call once at startup, before `popups::register`.
pub fn install(win: &ContextMenuWindow) {
  let model = Rc::new(VecModel::<CtxItem>::default());
  win.set_items(ModelRc::from(model.clone()));
  let view = Rc::new(View {
    win: win.as_weak(),
    model,
    nav: RefCell::new(Nav::new(1)),
    active: Cell::new(false),
    menu: RefCell::new(None),
    owner: RefCell::new(String::new()),
  });
  VIEW.with(|v| *v.borrow_mut() = Some(view));
  win.on_key(|c| {
    with_view(|v| v.key(c));
  });
  win.on_hovered(|i| {
    with_view(|v| v.hover(i.max(0) as usize));
  });
  win.on_chosen(|i| {
    with_view(|v| v.choose(i.max(0) as usize));
  });
}

/// Shows `menu` at `anchor` (replacing a context menu that is open, even one that just closed
/// because the click that asks for this one took the focus).
pub fn show(menu: Menu, anchor: Anchor) {
  if menu.items.is_empty() {
    return;
  }
  popups::hide(PopupKind::ContextMenu, false);
  with_view(|v| {
    *v.menu.borrow_mut() = Some(menu);
    v.owner.borrow_mut().clear();
  });
  popups::open_fresh(PopupKind::ContextMenu, anchor, "");
}

/// Shows `menu` for `owner` like `show`, except that when the last menu was `owner`'s and the
/// click asking for this one is what just closed it (focus loss), it stays closed: a second
/// click on the same button closes the menu instead of reopening it.
pub fn show_for(menu: Menu, anchor: Anchor, owner: &str) {
  if menu.items.is_empty() {
    return;
  }
  let same = with_view(|v| *v.owner.borrow() == owner).unwrap_or(false);
  if same && popups::position_of(PopupKind::ContextMenu).is_some() {
    // Still open (the click didn't take the focus from it): the second click closes it.
    popups::hide(PopupKind::ContextMenu, false);
    return;
  }
  popups::hide(PopupKind::ContextMenu, false);
  with_view(|v| {
    *v.menu.borrow_mut() = Some(menu);
    *v.owner.borrow_mut() = owner.to_string();
  });
  if same {
    popups::open(PopupKind::ContextMenu, anchor, "");
  } else {
    popups::open_fresh(PopupKind::ContextMenu, anchor, "");
  }
}

/// Hides the context menu if it is open.
pub fn hide() {
  popups::hide(PopupKind::ContextMenu, false);
}

/// `Hooks::prepare`: puts the pending menu on the window and sizes it.
pub fn prepare(_ctx: &OpenCtx) {
  with_view(|v| {
    let Some(win) = v.win.upgrade() else { return };
    let menu = v.menu.borrow();
    let Some(menu) = menu.as_ref() else { return };
    let rows: Vec<CtxItem> = menu
      .items
      .iter()
      .map(|i| CtxItem { label: i.label.as_str().into(), glyph: i.glyph.into(), sep: i.sep, danger: i.danger })
      .collect();
    v.model.set_vec(rows);
    win.set_heading(menu.heading.as_str().into());
    win.set_heading_has_icon(menu.icon.is_some());
    win.set_heading_icon(menu.icon.clone().unwrap_or_default());
    win.set_content_w(WIDTH);
    win.set_content_h(menu_height(&menu.items, !menu.heading.is_empty()));
    let mut nav = v.nav.borrow_mut();
    nav.set_count(menu.items.len());
    nav.set_sel(0);
    v.active.set(false);
    win.set_sel(-1);
  });
}

/// `Hooks::after_show`: keyboard focus into the menu.
pub fn after_show() {
  with_view(|v| {
    if let Some(win) = v.win.upgrade() {
      win.invoke_focus_panel();
    }
  });
}

/// `Hooks::hidden`: the menu is dropped (a later choice can't run a stale callback).
pub fn hidden() {
  with_view(|v| {
    v.menu.borrow_mut().take();
  });
}

#[cfg(test)]
mod tests {
  use super::*;

  fn items(seps: &[bool]) -> Vec<Item> {
    seps.iter().map(|&sep| Item { sep, ..Item::new("x", "x", "") }).collect()
  }

  #[test]
  fn height_counts_rows_separators_and_heading() {
    assert_eq!(menu_height(&items(&[false, false]), false), 2.0 * PAD + 2.0 * ROW_H);
    assert_eq!(menu_height(&items(&[false, false, true]), true), 2.0 * PAD + HEADING_H + 3.0 * ROW_H + SEP_H);
    assert_eq!(menu_height(&[], false), 2.0 * PAD);
  }

  fn nav(n: usize) -> Nav {
    let mut nav = Nav::new(1);
    nav.set_count(n);
    nav
  }

  #[test]
  fn first_key_only_reveals_the_selection() {
    let (mut n, mut active) = (nav(5), false);
    assert_eq!(press(&mut n, &mut active, Key::Enter), Out::None);
    assert!(!active);
    assert_eq!(press(&mut n, &mut active, Key::Down), Out::Moved(0));
    assert!(active);
    assert_eq!(press(&mut n, &mut active, Key::Down), Out::Moved(1));
    assert_eq!(press(&mut n, &mut active, Key::Enter), Out::Activate(1));
  }

  #[test]
  fn up_first_starts_from_the_bottom_and_escape_closes() {
    let (mut n, mut active) = (nav(5), false);
    assert_eq!(press(&mut n, &mut active, Key::Up), Out::Moved(4));
    assert_eq!(press(&mut n, &mut active, Key::Up), Out::Moved(3));
    let (mut n, mut active) = (nav(5), false);
    assert_eq!(press(&mut n, &mut active, Key::Escape), Out::Close);
    active = true;
    assert_eq!(press(&mut n, &mut active, Key::Escape), Out::Close);
  }

  #[test]
  fn an_empty_menu_ignores_keys() {
    let (mut n, mut active) = (nav(0), false);
    assert_eq!(press(&mut n, &mut active, Key::Down), Out::Moved(0));
    assert_eq!(press(&mut n, &mut active, Key::Enter), Out::None);
  }
}
