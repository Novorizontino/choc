//! A generic context menu popup (`ui/menus/context.slint`): a list of entries (label, optional
//! icon, id) with an optional heading, opened next to whatever asked for it through the popup
//! manager (`PopupKind::ContextMenu`, `Placement::Flyout`: above a bottom bar's button, below a
//! top bar's, beside a left / right bar's). The caller passes a callback that gets the chosen
//! entry's id; the menu hides before it runs. Keyboard: Up / Down / Home / End move (wrapping,
//! over the disabled rows), Enter / Space activate, Esc closes, Left / Right go to the menu
//! beside (`Menu::on_side`, the menu bar's); a click outside closes it (focus loss).
//!
//! The bar's app buttons use it for their right-click menu, the mac menu bar for its menus: those
//! also switch in place (`switch`) and follow a press-drag-release from their title (`track_press`).
//! UI thread only.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Image, ModelRc, Timer, TimerMode, VecModel, Weak};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, GetWindowRect, SM_SWAPBUTTON};

use crate::menus::{Key, Nav, Out};
use crate::popups::{self, Anchor, Area, OpenCtx, PopupKind};
use crate::{ContextMenuWindow, CtxItem};

/// Layout of ui/widgets/context-menu.slint and ui/menus/context.slint, logical px.
pub const ROW_H: f32 = 32.0;
pub const SEP_H: f32 = 9.0;
pub const PAD: f32 = 5.0;
pub const HEADING_H: f32 = 36.0;
pub const WIDTH: f32 = 220.0;

/// How often a press-drag from a menu title looks at the pointer (only while the button is down).
const DRAG_EVERY: Duration = Duration::from_millis(16);

/// One entry. `glyph`: a Glyph id or "pin" / "plus" / "close", empty for none; `sep`: a line
/// above; `disabled`: shown dimmed, skipped by the keyboard, not clickable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
  pub id: &'static str,
  pub label: String,
  pub glyph: &'static str,
  pub sep: bool,
  pub danger: bool,
  pub disabled: bool,
}

impl Item {
  pub fn new(id: &'static str, label: impl Into<String>, glyph: &'static str) -> Item {
    Item { id, label: label.into(), glyph, sep: false, danger: false, disabled: false }
  }
}

/// A menu to show: heading (empty: none) with an optional icon, the entries, and what to do
/// with the chosen entry (its id and its row index). `on_side`: Left (-1) / Right (+1) pressed
/// in the menu (the menu bar opens the menu beside); None ignores those keys.
pub struct Menu {
  pub heading: String,
  pub icon: Option<Image>,
  pub items: Vec<Item>,
  pub on_choose: Box<dyn Fn(&'static str, usize)>,
  pub on_side: Option<Rc<dyn Fn(i32)>>,
}

/// Height of the menu in logical px.
pub fn menu_height(items: &[Item], heading: bool) -> f32 {
  let rows: f32 = items.iter().map(|i| ROW_H + if i.sep { SEP_H } else { 0.0 }).sum();
  PAD * 2.0 + if heading { HEADING_H } else { 0.0 } + rows
}

/// The row under `(x, y)` logical px from the menu window's top-left (None: padding, heading,
/// a separator, or outside).
pub fn row_at(items: &[Item], heading: bool, x: f32, y: f32) -> Option<usize> {
  if !(PAD..WIDTH - PAD).contains(&x) {
    return None;
  }
  let mut top = PAD + if heading { HEADING_H } else { 0.0 };
  for (i, it) in items.iter().enumerate() {
    if it.sep {
      top += SEP_H;
    }
    if y >= top && y < top + ROW_H {
      return Some(i);
    }
    top += ROW_H;
  }
  None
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

/// The next enabled row from `from` going `dir` (+1 / -1), wrapping around; from None it starts
/// at the first (`dir` > 0) or last row. None when no row is enabled.
pub fn next_enabled(enabled: &[bool], from: Option<usize>, dir: isize) -> Option<usize> {
  let n = enabled.len() as isize;
  if n == 0 {
    return None;
  }
  let mut i = match from {
    Some(f) => f as isize + dir,
    None if dir > 0 => 0,
    None => n - 1,
  };
  for _ in 0..n {
    let w = i.rem_euclid(n) as usize;
    if enabled[w] {
      return Some(w);
    }
    i += dir;
  }
  None
}

/// The keyboard of the context menu (`sel`: the highlighted row, None while hidden): the first
/// Down / Up only reveals the selection; Left / Right are the caller's (`Menu::on_side`).
pub fn menu_key(enabled: &[bool], sel: Option<usize>, key: Key) -> Out {
  let to = match key {
    Key::Escape => return Out::Close,
    Key::Enter => {
      return match sel {
        Some(i) if enabled.get(i) == Some(&true) => Out::Activate(i),
        _ => Out::None,
      };
    }
    Key::Down => next_enabled(enabled, sel, 1),
    Key::Up => next_enabled(enabled, sel, -1),
    Key::Home => next_enabled(enabled, None, 1),
    Key::End => next_enabled(enabled, None, -1),
    Key::Left | Key::Right | Key::Delete => return Out::None,
  };
  to.map_or(Out::None, Out::Moved)
}

/// Whether the primary mouse button is down (the physical button: GetAsyncKeyState ignores the
/// left-handed swap, so read it).
fn primary_down() -> bool {
  let vk = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 { VK_RBUTTON } else { VK_LBUTTON };
  unsafe { GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000 != 0 }
}

struct View {
  win: Weak<ContextMenuWindow>,
  model: Rc<VecModel<CtxItem>>,
  /// The highlighted row (keyboard or pointer), None until one is picked.
  sel: Cell<Option<usize>>,
  /// Which rows of the menu on screen can be chosen.
  enabled: RefCell<Vec<bool>>,
  /// The menu being shown (or about to be).
  menu: RefCell<Option<Menu>>,
  /// Who asked for the last menu shown (`show_for`), empty for `show`.
  owner: RefCell<String>,
  /// Highlight the first row when the menu shows (opened from the keyboard).
  first: Cell<bool>,
  /// A press-drag from the title that opened the menu (`track_press`): polls the pointer while
  /// the button is down. The title's window has the mouse capture meanwhile, so the menu itself
  /// sees neither hover nor release.
  drag: Timer,
  /// Where the press started (the title, physical px): a release there keeps the menu open.
  drag_title: Cell<Area>,
  /// What `track_press` follows: the menu of this owner.
  drag_owner: RefCell<String>,
}

thread_local! {
  static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
  static ON_CLOSED: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

fn with_view<R>(f: impl FnOnce(&Rc<View>) -> R) -> Option<R> {
  VIEW.with(|v| v.borrow().clone()).map(|v| f(&v))
}

impl View {
  fn push_sel(&self) {
    if let Some(win) = self.win.upgrade() {
      win.set_sel(self.sel.get().map_or(-1, |i| i as i32));
    }
  }

  fn key(&self, code: i32) {
    let Some(key) = Key::from_code(code) else { return };
    if let Key::Left | Key::Right = key {
      // Cloned out: the handler replaces the menu (`switch`).
      let side = self.menu.borrow().as_ref().and_then(|m| m.on_side.clone());
      if let Some(side) = side {
        side(if key == Key::Left { -1 } else { 1 });
      }
      return;
    }
    let out = menu_key(&self.enabled.borrow(), self.sel.get(), key);
    match out {
      Out::Moved(i) => {
        self.sel.set(Some(i));
        self.push_sel();
      }
      Out::Activate(i) => self.choose(i),
      Out::Close => popups::hide(PopupKind::ContextMenu, false),
      Out::None | Out::Delete(_) => {}
    }
  }

  /// The pointer is over row `i` (None: over no row). A disabled row is not highlighted.
  fn hover(&self, i: Option<usize>) {
    let i = i.filter(|&i| self.enabled.borrow().get(i) == Some(&true));
    if i != self.sel.get() {
      self.sel.set(i);
      self.push_sel();
    }
  }

  fn choose(&self, i: usize) {
    if self.enabled.borrow().get(i) != Some(&true) {
      return;
    }
    let Some(menu) = self.menu.borrow_mut().take() else { return };
    let Some(id) = menu.items.get(i).map(|it| it.id) else { return };
    popups::hide(PopupKind::ContextMenu, false);
    (menu.on_choose)(id, i);
  }

  /// Puts the pending menu on the window and sizes it.
  fn fill(&self) {
    let Some(win) = self.win.upgrade() else { return };
    let menu = self.menu.borrow();
    let Some(menu) = menu.as_ref() else { return };
    let rows: Vec<CtxItem> = menu
      .items
      .iter()
      .map(|i| CtxItem {
        label: i.label.as_str().into(),
        glyph: i.glyph.into(),
        sep: i.sep,
        danger: i.danger,
        disabled: i.disabled,
      })
      .collect();
    self.model.set_vec(rows);
    win.set_heading(menu.heading.as_str().into());
    win.set_heading_has_icon(menu.icon.is_some());
    win.set_heading_icon(menu.icon.clone().unwrap_or_default());
    win.set_content_w(WIDTH);
    win.set_content_h(menu_height(&menu.items, !menu.heading.is_empty()));
    let enabled: Vec<bool> = menu.items.iter().map(|i| !i.disabled).collect();
    let sel = if self.first.take() { next_enabled(&enabled, None, 1) } else { None };
    *self.enabled.borrow_mut() = enabled;
    self.sel.set(sel);
    self.push_sel();
  }

  /// One tick of a press-drag: highlights the row under the pointer; on release runs it, keeps
  /// the menu when released on the title, closes it anywhere else.
  fn drag_tick(&self) {
    let open = popups::hwnd_of(PopupKind::ContextMenu).filter(|_| *self.owner.borrow() == *self.drag_owner.borrow());
    let Some(me) = open else { return self.drag.stop() };
    let mut cursor = POINT::default();
    let mut rect = RECT::default();
    if unsafe { GetCursorPos(&mut cursor).is_err() || GetWindowRect(HWND(me as *mut _), &mut rect).is_err() } {
      return;
    }
    let p = (cursor.x, cursor.y);
    let menu_area = Area { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom };
    let row = if menu_area.contains(p) {
      let scale = self.win.upgrade().map_or(1.0, |w| w.window().scale_factor());
      let menu = self.menu.borrow();
      menu.as_ref().and_then(|m| {
        let (x, y) = ((p.0 - rect.left) as f32 / scale, (p.1 - rect.top) as f32 / scale);
        row_at(&m.items, !m.heading.is_empty(), x, y)
      })
    } else {
      None
    };
    if primary_down() {
      // The row under the pointer is lit, none while it is off the menu (like a mac menu).
      self.hover(row);
      return;
    }
    self.drag.stop();
    match row {
      Some(i) => self.choose(i),
      None if menu_area.contains(p) || self.drag_title.get().contains(p) => {}
      None => popups::hide(PopupKind::ContextMenu, false),
    }
  }
}

/// Wires the window. Call once at startup, before `popups::register`.
pub fn install(win: &ContextMenuWindow) {
  let model = Rc::new(VecModel::<CtxItem>::default());
  win.set_items(ModelRc::from(model.clone()));
  let view = Rc::new(View {
    win: win.as_weak(),
    model,
    sel: Cell::new(None),
    enabled: RefCell::new(Vec::new()),
    menu: RefCell::new(None),
    owner: RefCell::new(String::new()),
    first: Cell::new(false),
    drag: Timer::default(),
    drag_title: Cell::new(Area { left: 0, top: 0, right: 0, bottom: 0 }),
    drag_owner: RefCell::new(String::new()),
  });
  VIEW.with(|v| *v.borrow_mut() = Some(view));
  win.on_key(|c| {
    with_view(|v| v.key(c));
  });
  win.on_hovered(|i| {
    with_view(|v| v.hover(usize::try_from(i).ok()));
  });
  win.on_chosen(|i| {
    with_view(|v| v.choose(i.max(0) as usize));
  });
}

/// `f` runs (on a later turn of the event loop) whenever the menu closes, by any path: a choice,
/// Esc, focus loss, another popup, the owner's second click. The menu bar clears its lit title.
pub fn on_closed(f: impl Fn() + 'static) {
  ON_CLOSED.with(|c| *c.borrow_mut() = Some(Rc::new(f)));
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

/// Replaces the open menu by `menu` for `owner` in place: new rows, moved to `anchor`, no exit
/// and enter (the menu bar switching to the title under the pointer, or to the one beside from
/// the keyboard). `first`: the first row starts highlighted. False (nothing done) when no menu
/// is open.
pub fn switch(menu: Menu, anchor: Anchor, owner: &str, first: bool) -> bool {
  if menu.items.is_empty() || popups::position_of(PopupKind::ContextMenu).is_none() {
    return false;
  }
  with_view(|v| {
    *v.menu.borrow_mut() = Some(menu);
    *v.owner.borrow_mut() = owner.to_string();
    v.first.set(first);
    v.fill();
  });
  popups::retarget(PopupKind::ContextMenu, anchor)
}

/// The owner of the menu on screen (None when closed, or opened by `show`).
pub fn open_owner() -> Option<String> {
  popups::position_of(PopupKind::ContextMenu)?;
  with_view(|v| v.owner.borrow().clone()).filter(|o| !o.is_empty())
}

/// The menu of `owner` was just opened by a mouse press on its title at `title` (physical px):
/// follow the drag while the button is down; releasing over a row runs it.
pub fn track_press(owner: &str, title: Area) {
  with_view(|v| {
    v.drag_title.set(title);
    *v.drag_owner.borrow_mut() = owner.to_string();
    let w = Rc::downgrade(v);
    v.drag.start(TimerMode::Repeated, DRAG_EVERY, move || {
      if let Some(v) = w.upgrade() {
        v.drag_tick();
      }
    });
  });
}

/// Hides the context menu if it is open.
pub fn hide() {
  popups::hide(PopupKind::ContextMenu, false);
}

/// `Hooks::prepare`: puts the pending menu on the window and sizes it.
pub fn prepare(_ctx: &OpenCtx) {
  with_view(|v| v.fill());
}

/// `Hooks::after_show`: keyboard focus into the menu.
pub fn after_show() {
  with_view(|v| {
    if let Some(win) = v.win.upgrade() {
      win.invoke_focus_panel();
    }
  });
}

/// `Hooks::hidden`: the menu is dropped (a later choice can't run a stale callback) and the
/// `on_closed` listener runs on the next turn (the close may be followed by another open now).
pub fn hidden() {
  with_view(|v| {
    v.menu.borrow_mut().take();
    v.drag.stop();
  });
  if let Some(f) = ON_CLOSED.with(|c| c.borrow().clone()) {
    Timer::single_shot(Duration::ZERO, move || f());
  }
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

  #[test]
  fn keyboard_wraps_and_skips_disabled_rows() {
    let en = [true, false, true, true, false];
    assert_eq!(menu_key(&en, None, Key::Enter), Out::None);
    assert_eq!(menu_key(&en, None, Key::Down), Out::Moved(0));
    assert_eq!(menu_key(&en, Some(0), Key::Down), Out::Moved(2));
    assert_eq!(menu_key(&en, Some(3), Key::Down), Out::Moved(0));
    assert_eq!(menu_key(&en, None, Key::Up), Out::Moved(3));
    assert_eq!(menu_key(&en, Some(0), Key::Up), Out::Moved(3));
    assert_eq!(menu_key(&en, Some(2), Key::Home), Out::Moved(0));
    assert_eq!(menu_key(&en, Some(0), Key::End), Out::Moved(3));
    assert_eq!(menu_key(&en, Some(2), Key::Enter), Out::Activate(2));
    assert_eq!(menu_key(&en, Some(1), Key::Enter), Out::None);
    assert_eq!(menu_key(&en, Some(2), Key::Escape), Out::Close);
    assert_eq!(menu_key(&en, Some(2), Key::Left), Out::None);
    assert_eq!(menu_key(&[false, false], None, Key::Down), Out::None);
    assert_eq!(next_enabled(&[], None, 1), None);
  }

  #[test]
  fn row_under_the_pointer_skips_padding_heading_and_separators() {
    let it = items(&[false, true]);
    assert_eq!(row_at(&it, false, 50.0, 2.0), None);
    assert_eq!(row_at(&it, false, 50.0, PAD + 1.0), Some(0));
    assert_eq!(row_at(&it, false, 50.0, PAD + ROW_H + 4.0), None);
    assert_eq!(row_at(&it, false, 50.0, PAD + ROW_H + SEP_H + 1.0), Some(1));
    assert_eq!(row_at(&it, false, 50.0, PAD + 2.0 * ROW_H + SEP_H + 1.0), None);
    assert_eq!(row_at(&it, true, 50.0, PAD + 1.0), None);
    assert_eq!(row_at(&it, true, 50.0, PAD + HEADING_H + 1.0), Some(0));
    assert_eq!(row_at(&it, false, 1.0, PAD + 1.0), None);
  }
}
