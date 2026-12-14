//! A generic context menu popup (`ui/menus/context.slint`): a list of entries (label, optional
//! icon, id) with an optional heading, opened next to whatever asked for it through the popup
//! manager (`PopupKind::ContextMenu`, `Placement::Flyout`: above a bottom bar's button, below a
//! top bar's, beside a left / right bar's). The caller passes a callback that gets the chosen
//! entry's id; the menu hides before it runs. Keyboard: Up / Down / Home / End move (wrapping,
//! over the disabled rows), Enter / Space activate, Esc closes, Left / Right go to the menu
//! beside (`Menu::on_side`, the menu bar's); a click outside closes it (focus loss).
//!
//! Rows can carry a shortcut text (`accel`), a check mark / radio dot, and a `submenu`: activating
//! such a row (click, Enter, Right, or resting the pointer on it) drills in: the content is replaced
//! by the submenu under a "back" header, sliding in from the right; Left, Esc or the header go
//! back to the parent row. Submenus nest (a stack of `Frame`s, see `Drill`).
//!
//! A menu can carry windows (`Menu::thumbs`): a strip of their live thumbnails (DWM, see
//! src/thumbs.rs) under the heading, above the rows, at the top level only (a submenu hides it);
//! clicking one brings that window to the front.
//!
//! The bar's app buttons use it for their right-click menu, the mac menu bar for its menus: those
//! also switch in place (`switch`) and follow a press-drag-release from their title (`track_press`).
//! UI thread only.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Image, ModelRc, Timer, TimerMode, VecModel, Weak};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, GetWindowRect, SM_SWAPBUTTON};

use crate::menus::{Key, Nav, Out};
use crate::popups::{self, Anchor, Area, OpenCtx, PopupKind};
use crate::thumbs::{self, Rect, Thumbs};
use crate::{ContextMenuWindow, CtxItem, CtxThumb};

/// Layout of ui/widgets/context-menu.slint and ui/menus/context.slint, logical px.
pub const ROW_H: f32 = 32.0;
pub const SEP_H: f32 = 9.0;
pub const PAD: f32 = 5.0;
pub const HEADING_H: f32 = 36.0;
pub const WIDTH: f32 = 220.0;
/// The widest a menu grows to fit its labels and shortcuts.
pub const MAX_WIDTH: f32 = 360.0;

/// Rough text widths at the row's 13 px (labels) and 12 px (shortcuts), logical px per char. Slint
/// can't measure text from Rust, and a slightly generous estimate only costs a few px of air.
const CHAR_W: f32 = 7.0;
const ACCEL_CHAR_W: f32 = 6.5;
/// How long the pointer rests on a submenu row before it opens.
const SUB_DELAY: Duration = Duration::from_millis(250);

/// The window thumbnail strip (ui/menus/context.slint): cells of `STRIP_CELL` with the thumbnail
/// well `STRIP_THUMB` 4 px from their top and the title under it, `STRIP_GAP` apart, `STRIP_PAD`
/// above and below, a 1 px line at the bottom. At most `STRIP_MAX` windows (the previews panel,
/// a click on the button, shows them all).
pub const STRIP_CELL: (f32, f32) = (148.0, 110.0);
pub const STRIP_THUMB: (f32, f32) = (140.0, 84.0);
const STRIP_GAP: f32 = 6.0;
const STRIP_PAD: f32 = 6.0;
const STRIP_MAX: usize = 6;
/// The panel's enter (Theme.enter-time) and a level's slide (Theme.page-time): the thumbnails
/// show once the menu stopped moving.
const ENTER_WAIT: Duration = Duration::from_millis(180);
const SLIDE_WAIT: Duration = Duration::from_millis(200);

/// How often a press-drag from a menu title looks at the pointer (only while the button is down).
const DRAG_EVERY: Duration = Duration::from_millis(16);

/// One entry. `glyph`: a Glyph id or "pin" / "plus" / "close", empty for none; `sep`: a line
/// above; `disabled`: shown dimmed, skipped by the keyboard, not clickable. `accel`: shortcut text
/// ("Ctrl+T"), right-aligned and dim. `checked` / `radio`: a check mark / a dot in a leading column
/// (shown for every row once any row of the level has one). `submenu`: non-empty makes the row a
/// drill-in (its own id is never chosen; the chosen submenu item reports its index in its level).
/// `key`: the caller's own handle for the row (the front app's menus key into a per-open action
/// table, since their entries aren't known at compile time); 0 when unused.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Item {
  pub id: &'static str,
  pub key: u32,
  pub label: String,
  pub glyph: &'static str,
  pub sep: bool,
  pub danger: bool,
  pub disabled: bool,
  pub accel: String,
  pub checked: bool,
  pub radio: bool,
  pub submenu: Vec<Item>,
}

impl Item {
  pub fn new(id: &'static str, label: impl Into<String>, glyph: &'static str) -> Item {
    Item { id, label: label.into(), glyph, ..Item::default() }
  }

  /// Whether activating the row opens a submenu.
  fn drills(&self) -> bool {
    !self.disabled && !self.submenu.is_empty()
  }
}

/// What a menu does with the chosen entry: the entry and its row index in its level.
pub type OnChoose = Box<dyn Fn(&Item, usize)>;

/// A menu to show: heading (empty: none) with an optional icon, the entries, and what to do
/// with the chosen entry (the entry, and its row index in the level it was chosen from). `on_side`: Left (-1) / Right (+1) pressed
/// in the menu (the menu bar opens the menu beside); None ignores those keys.
pub struct Menu {
  pub heading: String,
  pub icon: Option<Image>,
  pub items: Vec<Item>,
  pub on_choose: OnChoose,
  pub on_side: Option<Rc<dyn Fn(i32)>>,
  /// Windows whose live thumbnails show above the rows (an app's menu); empty for none.
  pub thumbs: Vec<isize>,
}

/// The strip's grid for `n` windows: (columns, rows, shown). One row up to 3, then two rows.
pub fn strip_grid(n: usize) -> (usize, usize, usize) {
  match n.min(STRIP_MAX) {
    0 => (0, 0, 0),
    k @ 1..=3 => (k, 1, k),
    k => (k.div_ceil(2), 2, k),
  }
}

/// Height of the strip for `n` windows (0: none), logical px.
pub fn strip_height(n: usize) -> f32 {
  let (_, rows, _) = strip_grid(n);
  if rows == 0 {
    return 0.0;
  }
  2.0 * STRIP_PAD + rows as f32 * STRIP_CELL.1 + (rows - 1) as f32 * STRIP_GAP + 1.0
}

/// Width of the strip's cells for `n` windows, logical px (the menu is at least this plus its
/// padding).
pub fn strip_width(n: usize) -> f32 {
  let (cols, _, _) = strip_grid(n);
  if cols == 0 {
    return 0.0;
  }
  cols as f32 * STRIP_CELL.0 + (cols - 1) as f32 * STRIP_GAP
}

/// Top-left of cell `i` of `n` in the strip (logical px from the strip's top-left), centred in a
/// strip `inner` px wide.
pub fn strip_cell(n: usize, i: usize, inner: f32) -> (f32, f32) {
  let (cols, _, _) = strip_grid(n);
  let cols = cols.max(1);
  let left = ((inner - strip_width(n)) / 2.0).max(0.0);
  let (col, row) = (i % cols, i / cols);
  (left + col as f32 * (STRIP_CELL.0 + STRIP_GAP), STRIP_PAD + row as f32 * (STRIP_CELL.1 + STRIP_GAP))
}

/// Height of the menu in logical px.
pub fn menu_height(items: &[Item], heading: bool) -> f32 {
  let rows: f32 = items.iter().map(|i| ROW_H + if i.sep { SEP_H } else { 0.0 }).sum();
  PAD * 2.0 + if heading { HEADING_H } else { 0.0 } + rows
}

/// Width of the menu in logical px: `WIDTH` at least, grown to fit the widest row (label, leading
/// columns, shortcut, chevron) or the header text, `MAX_WIDTH` at most.
pub fn menu_width(items: &[Item], header: &str) -> f32 {
  let has_check = items.iter().any(|i| i.checked || i.radio);
  let rows = items.iter().map(|i| {
    // Paddings 10 + 12, then each column with its 10 px gap.
    let mut w = 22.0 + i.label.chars().count() as f32 * CHAR_W;
    if has_check {
      w += 26.0;
    }
    if !i.glyph.is_empty() {
      w += 26.0;
    }
    if !i.accel.is_empty() {
      w += 24.0 + i.accel.chars().count() as f32 * ACCEL_CHAR_W;
    }
    if !i.submenu.is_empty() {
      w += 20.0;
    }
    w
  });
  // The header is bold and may hold an icon or a back chevron.
  let head = if header.is_empty() { 0.0 } else { 60.0 + header.chars().count() as f32 * 7.5 };
  (rows.fold(head, f32::max) + PAD * 2.0).clamp(WIDTH, MAX_WIDTH)
}

/// The levels of a menu with submenus: `cur` is on screen, `stack` the parents it was drilled from.
#[derive(Default)]
struct Drill {
  cur: Vec<Item>,
  stack: Vec<Frame>,
}

/// A parent level: its rows, the row that was drilled into, and that row's label (the header).
struct Frame {
  items: Vec<Item>,
  sel: usize,
  title: String,
}

impl Drill {
  fn reset(&mut self, items: Vec<Item>) {
    self.cur = items;
    self.stack.clear();
  }

  fn depth(&self) -> usize {
    self.stack.len()
  }

  /// The label of the row the level on screen was drilled from (None at the top).
  fn title(&self) -> Option<&str> {
    self.stack.last().map(|f| f.title.as_str())
  }

  fn has_sub(&self, i: usize) -> bool {
    self.cur.get(i).is_some_and(Item::drills)
  }

  /// Drills into row `i`'s submenu. False when the row has none (or is disabled).
  fn push(&mut self, i: usize) -> bool {
    if !self.has_sub(i) {
      return false;
    }
    let sub = self.cur[i].submenu.clone();
    let title = self.cur[i].label.clone();
    let items = std::mem::replace(&mut self.cur, sub);
    self.stack.push(Frame { items, sel: i, title });
    true
  }

  /// Goes back one level; returns the parent row to highlight (None at the top).
  fn pop(&mut self) -> Option<usize> {
    let f = self.stack.pop()?;
    self.cur = f.items;
    Some(f.sel)
  }
}

fn enabled_of(items: &[Item]) -> Vec<bool> {
  items.iter().map(|i| !i.disabled).collect()
}

/// The row under `(x, y)` logical px from the menu window's top-left (None: padding, heading,
/// a separator, or outside). `width`: the menu's width.
pub fn row_at(items: &[Item], heading: bool, width: f32, x: f32, y: f32) -> Option<usize> {
  if !(PAD..width - PAD).contains(&x) {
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
  /// Which rows of the level on screen can be chosen.
  enabled: RefCell<Vec<bool>>,
  /// The level on screen and the parents above it.
  drill: RefCell<Drill>,
  /// Width of the window now (logical px), for hit testing.
  width: Cell<f32>,
  /// Opens the submenu the pointer rests on.
  sub: Timer,
  /// The menu being shown (or about to be).
  menu: RefCell<Option<Menu>>,
  /// Who asked for the last menu shown (`show_for`, `switch`).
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
  /// The window thumbnails of the strip, the windows they show, the strip's height (0: none)
  /// and the timer that places them once the menu stopped moving.
  thumbs: Rc<Thumbs>,
  strip: RefCell<Vec<isize>>,
  strip_h: Cell<f32>,
  place: Timer,
}

thread_local! {
  static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
  static ON_CLOSED: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
  /// Counts the keys the menu got: the menu bar's pointer-leave rule stands down on key navigation.
  static KEYS: Cell<u32> = const { Cell::new(0) };
}

/// Keys the menu has got so far (wraps); a change means the user is navigating by keyboard.
pub fn keys() -> u32 {
  KEYS.with(Cell::get)
}

/// Whether any mouse button is down.
pub fn any_button_down() -> bool {
  [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|vk| unsafe { GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000 != 0 })
}

/// Where the menu window is now (physical screen px); None when closed.
pub fn window_area() -> Option<Area> {
  let hwnd = popups::hwnd_of(PopupKind::ContextMenu)?;
  let mut r = RECT::default();
  unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut r).ok()? };
  Some(Area { left: r.left, top: r.top, right: r.right, bottom: r.bottom })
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
    KEYS.with(|k| k.set(k.get().wrapping_add(1)));
    let depth = self.drill.borrow().depth();
    match key {
      Key::Left | Key::Escape if depth > 0 => return self.back(),
      Key::Right => {
        let i = self.sel.get().filter(|&i| self.drill.borrow().has_sub(i));
        if let Some(i) = i {
          return self.drill_in(i, true);
        }
      }
      _ => {}
    }
    if let Key::Left | Key::Right = key {
      // The menu bar's neighbour switch: top level only. Cloned out: the handler replaces the menu
      // (`switch`).
      let side = self.menu.borrow().as_ref().and_then(|m| m.on_side.clone());
      if let (Some(side), 0) = (side, depth) {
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
      Out::Activate(i) if self.drill.borrow().has_sub(i) => self.drill_in(i, true),
      Out::Activate(i) => self.choose(i),
      Out::Close => popups::hide(PopupKind::ContextMenu, false),
      Out::None | Out::Delete(_) => {}
    }
  }

  /// The pointer is over row `i` (None: over no row). A disabled row is not highlighted; resting
  /// on a submenu row opens it after `SUB_DELAY`.
  fn hover(&self, i: Option<usize>) {
    let i = i.filter(|&i| self.enabled.borrow().get(i) == Some(&true));
    if i != self.sel.get() {
      self.sel.set(i);
      self.push_sel();
      self.sub.stop();
      if let Some(i) = i.filter(|&i| self.drill.borrow().has_sub(i)) {
        self.sub.start(TimerMode::SingleShot, SUB_DELAY, move || {
          with_view(|v| {
            if v.sel.get() == Some(i) {
              v.drill_in(i, false);
            }
          });
        });
      }
    }
  }

  fn choose(&self, i: usize) {
    if self.enabled.borrow().get(i) != Some(&true) {
      return;
    }
    if self.drill.borrow().has_sub(i) {
      return self.drill_in(i, false);
    }
    let Some(item) = self.drill.borrow().cur.get(i).cloned() else { return };
    let Some(menu) = self.menu.borrow_mut().take() else { return };
    popups::hide(PopupKind::ContextMenu, false);
    (menu.on_choose)(&item, i);
  }

  /// Drills into row `i`'s submenu; `first`: highlight its first row (keyboard).
  fn drill_in(&self, i: usize, first: bool) {
    if !self.drill.borrow_mut().push(i) {
      return;
    }
    let sel = if first { next_enabled(&enabled_of(&self.drill.borrow().cur), None, 1) } else { None };
    self.apply(sel, Some(1));
  }

  /// Back to the parent level, its drilled row highlighted.
  fn back(&self) {
    let Some(sel) = self.drill.borrow_mut().pop() else { return };
    self.apply(Some(sel), Some(-1));
  }

  /// Puts the pending menu (top level) on the window and sizes it.
  fn fill(&self) {
    let items = match self.menu.borrow().as_ref() {
      Some(m) => m.items.clone(),
      None => return,
    };
    let sel = if self.first.take() { next_enabled(&enabled_of(&items), None, 1) } else { None };
    self.drill.borrow_mut().reset(items);
    self.apply(sel, None);
  }

  /// Shows the level on screen (`drill.cur`) with `sel` highlighted and resizes the window to it.
  /// `slide`: 1 / -1 plays the drill animation from the right / left.
  fn apply(&self, sel: Option<usize>, slide: Option<i32>) {
    let Some(win) = self.win.upgrade() else { return };
    self.sub.stop();
    {
      let drill = self.drill.borrow();
      let menu = self.menu.borrow();
      let (heading, icon) = menu.as_ref().map_or(("", None), |m| (m.heading.as_str(), m.icon.clone()));
      let nested = drill.depth() > 0;
      let heading = if nested { "" } else { heading };
      let rows: Vec<CtxItem> = drill
        .cur
        .iter()
        .map(|i| CtxItem {
          label: i.label.as_str().into(),
          glyph: i.glyph.into(),
          sep: i.sep,
          danger: i.danger,
          disabled: i.disabled,
          accel: i.accel.as_str().into(),
          checked: i.checked,
          radio: i.radio,
          has_sub: !i.submenu.is_empty(),
        })
        .collect();
      self.model.set_vec(rows);
      let back = drill.title().unwrap_or("");
      win.set_back_open(nested);
      win.set_back_label(back.into());
      win.set_heading(heading.into());
      win.set_heading_has_icon(!nested && icon.is_some());
      win.set_heading_icon(if nested { Image::default() } else { icon.unwrap_or_default() });
      win.set_has_check(drill.cur.iter().any(|i| i.checked || i.radio));
      // The thumbnail strip: top level only.
      let strip: Vec<isize> = if nested {
        Vec::new()
      } else {
        menu.as_ref().map_or(Vec::new(), |m| m.thumbs.iter().copied().take(STRIP_MAX).collect())
      };
      let strip_h = strip_height(strip.len());
      let mut w = menu_width(&drill.cur, if nested { back } else { heading });
      if !strip.is_empty() {
        w = w.max(strip_width(strip.len()) + 2.0 * PAD + 8.0);
      }
      let inner = w - 2.0 * PAD;
      let cells: Vec<CtxThumb> = strip
        .iter()
        .enumerate()
        .map(|(i, &h)| {
          let (x, y) = strip_cell(strip.len(), i, inner);
          let t = thumbs::title(h);
          CtxThumb {
            title: if t.trim().is_empty() { heading.into() } else { t.as_str().into() },
            minimized: thumbs::is_minimized(h),
            x,
            y,
          }
        })
        .collect();
      win.set_thumbs(ModelRc::new(VecModel::from(cells)));
      win.set_strip_h(strip_h);
      self.strip_h.set(strip_h);
      *self.strip.borrow_mut() = strip;
      self.width.set(w);
      win.set_content_w(w);
      win.set_content_h(menu_height(&drill.cur, nested || !heading.is_empty()) + strip_h);
      *self.enabled.borrow_mut() = enabled_of(&drill.cur);
    }
    self.sel.set(sel);
    self.push_sel();
    if let Some(dir) = slide {
      win.invoke_slide(dir);
      // The height changed: a menu above its button grows upward.
      popups::reposition(PopupKind::ContextMenu);
      // Into a submenu the strip goes at once; back on top it returns after the slide.
      self.thumbs.clear();
      self.place_thumbs_after(SLIDE_WAIT);
    }
  }

  /// Shows the strip's thumbnails after `wait` (the menu's enter or a level's slide), fading in.
  fn place_thumbs_after(&self, wait: Duration) {
    self.place.stop();
    if self.strip.borrow().is_empty() {
      self.thumbs.clear();
      return;
    }
    let wait = if crate::motion::enabled() { wait } else { Duration::ZERO };
    self.place.start(TimerMode::SingleShot, wait, || {
      with_view(|v| {
        v.place_thumbs();
        v.thumbs.fade_in(Duration::ZERO);
      });
    });
  }

  /// Registers the thumbnails of the strip's windows in their wells.
  fn place_thumbs(&self) {
    let Some(dest) = popups::hwnd_of(PopupKind::ContextMenu) else { return };
    let Some(win) = self.win.upgrade() else { return };
    let scale = win.window().scale_factor();
    let strip = self.strip.borrow();
    let heading = self.menu.borrow().as_ref().is_some_and(|m| !m.heading.is_empty());
    let top = PAD + if heading { HEADING_H } else { 0.0 };
    let inner = self.width.get() - 2.0 * PAD;
    let slots: Vec<(isize, Rect)> = strip
      .iter()
      .enumerate()
      .filter(|&(_, &h)| thumbs::exists(h) && !thumbs::is_minimized(h))
      .map(|(i, &h)| {
        let (x, y) = strip_cell(strip.len(), i, inner);
        let wx = PAD + x + (STRIP_CELL.0 - STRIP_THUMB.0) / 2.0;
        (h, Rect::from_logical(wx, top + y + 4.0, STRIP_THUMB.0, STRIP_THUMB.1, scale))
      })
      .collect();
    self.thumbs.set(dest, &slots);
  }

  /// A window of the strip was clicked: the menu closes and that window comes to the front.
  fn thumb_chosen(&self, i: usize) {
    let Some(h) = self.strip.borrow().get(i).copied() else { return };
    popups::hide(PopupKind::ContextMenu, false);
    std::thread::spawn(move || choc_core::windows_list::focus_window(h));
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
      let drill = self.drill.borrow();
      let heading = drill.depth() > 0 || self.menu.borrow().as_ref().is_some_and(|m| !m.heading.is_empty());
      let (x, y) = ((p.0 - rect.left) as f32 / scale, (p.1 - rect.top) as f32 / scale);
      // The strip sits between the heading and the rows.
      row_at(&drill.cur, heading, self.width.get(), x, y - self.strip_h.get())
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
    drill: RefCell::new(Drill::default()),
    width: Cell::new(WIDTH),
    sub: Timer::default(),
    menu: RefCell::new(None),
    owner: RefCell::new(String::new()),
    first: Cell::new(false),
    drag: Timer::default(),
    drag_title: Cell::new(Area { left: 0, top: 0, right: 0, bottom: 0 }),
    drag_owner: RefCell::new(String::new()),
    thumbs: Thumbs::new(),
    strip: RefCell::new(Vec::new()),
    strip_h: Cell::new(0.0),
    place: Timer::default(),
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
  win.on_back(|| {
    with_view(|v| v.back());
  });
  win.on_thumb_chosen(|i| {
    with_view(|v| v.thumb_chosen(i.max(0) as usize));
  });
}

/// `f` runs (on a later turn of the event loop) whenever the menu closes, by any path: a choice,
/// Esc, focus loss, another popup, the owner's second click. The menu bar clears its lit title.
pub fn on_closed(f: impl Fn() + 'static) {
  ON_CLOSED.with(|c| *c.borrow_mut() = Some(Rc::new(f)));
}

/// Shows `menu` for `owner` at `anchor`, replacing a context menu that is open (even one that
/// just closed because the click asking for this one took the focus). When the last menu was
/// `owner`'s and that click is what closed it, it stays closed: a second click on the same
/// button closes the menu instead of reopening it.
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

/// Replaces the rows of `owner`'s open menu in place (the app brought its menu states up to date
/// while it was showing), keeping the highlighted row. Only at the top level: a submenu on screen
/// holds rows of the old menu, so nothing changes then. True when the rows were replaced (the
/// caller's keys then refer to the new rows).
pub fn refresh(owner: &str, items: Vec<Item>) -> bool {
  if items.is_empty() || open_owner().as_deref() != Some(owner) {
    return false;
  }
  let done = with_view(|v| {
    if v.drill.borrow().depth() > 0 {
      return false;
    }
    match v.menu.borrow_mut().as_mut() {
      Some(m) => m.items = items.clone(),
      None => return false,
    }
    // The highlight stays when the same row is still there and can be chosen.
    let same = |i: usize| v.drill.borrow().cur.get(i).map(|it| it.label.clone());
    let sel = v.sel.get().filter(|&i| items.get(i).is_some_and(|it| !it.disabled && Some(&it.label) == same(i).as_ref()));
    v.drill.borrow_mut().reset(items);
    v.apply(sel, None);
    true
  })
  .unwrap_or(false);
  if done {
    // The height may have changed: a menu above its button grows upward.
    popups::reposition(PopupKind::ContextMenu);
  }
  done
}

/// The owner of the menu on screen (None when closed).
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
    v.place_thumbs_after(ENTER_WAIT);
  });
}

/// `Hooks::hidden`: the menu is dropped (a later choice can't run a stale callback) and the
/// `on_closed` listener runs on the next turn (the close may be followed by another open now).
pub fn hidden() {
  with_view(|v| {
    v.menu.borrow_mut().take();
    v.drag.stop();
    v.sub.stop();
    // DWM thumbnails can't fade with the panel: they go at the start of the exit.
    v.place.stop();
    v.thumbs.clear();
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

  #[test]
  fn the_strip_has_one_row_up_to_three_windows_then_two() {
    assert_eq!(strip_grid(0), (0, 0, 0));
    assert_eq!(strip_grid(1), (1, 1, 1));
    assert_eq!(strip_grid(3), (3, 1, 3));
    assert_eq!(strip_grid(4), (2, 2, 4));
    assert_eq!(strip_grid(5), (3, 2, 5));
    assert_eq!(strip_grid(9), (3, 2, 6));
    assert_eq!(strip_height(0), 0.0);
    assert_eq!(strip_height(2), 2.0 * STRIP_PAD + STRIP_CELL.1 + 1.0);
    assert_eq!(strip_height(4), 2.0 * STRIP_PAD + 2.0 * STRIP_CELL.1 + STRIP_GAP + 1.0);
  }

  #[test]
  fn strip_cells_are_centred_and_wrap() {
    let w = strip_width(2);
    assert_eq!(w, 2.0 * STRIP_CELL.0 + STRIP_GAP);
    assert_eq!(strip_cell(2, 0, w + 20.0), (10.0, STRIP_PAD));
    assert_eq!(strip_cell(2, 1, w + 20.0), (10.0 + STRIP_CELL.0 + STRIP_GAP, STRIP_PAD));
    assert_eq!(strip_cell(4, 2, strip_width(4)), (0.0, STRIP_PAD + STRIP_CELL.1 + STRIP_GAP));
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
    let w = WIDTH;
    assert_eq!(row_at(&it, false, w, 50.0, 2.0), None);
    assert_eq!(row_at(&it, false, w, 50.0, PAD + 1.0), Some(0));
    assert_eq!(row_at(&it, false, w, 50.0, PAD + ROW_H + 4.0), None);
    assert_eq!(row_at(&it, false, w, 50.0, PAD + ROW_H + SEP_H + 1.0), Some(1));
    assert_eq!(row_at(&it, false, w, 50.0, PAD + 2.0 * ROW_H + SEP_H + 1.0), None);
    assert_eq!(row_at(&it, true, w, 50.0, PAD + 1.0), None);
    assert_eq!(row_at(&it, true, w, 50.0, PAD + HEADING_H + 1.0), Some(0));
    assert_eq!(row_at(&it, false, w, 1.0, PAD + 1.0), None);
  }

  fn sub_items() -> Vec<Item> {
    let leaf = |id, d| Item { disabled: d, ..Item::new(id, id, "") };
    let deep = Item { submenu: vec![leaf("deep-a", false)], ..Item::new("deep", "Deep", "") };
    vec![
      leaf("a", false),
      Item { submenu: vec![leaf("s0", true), leaf("s1", false), deep], ..Item::new("sub", "Mais", "") },
      Item { submenu: vec![leaf("x", false)], disabled: true, ..Item::new("off", "Off", "") },
    ]
  }

  #[test]
  fn drill_pushes_pops_and_restores_the_parent_row() {
    let mut d = Drill::default();
    d.reset(sub_items());
    assert!(!d.has_sub(0));
    assert!(!d.push(0));
    assert!(!d.push(2), "a disabled submenu row does not open");
    assert!(!d.push(9));
    assert!(d.push(1));
    assert_eq!((d.depth(), d.title()), (1, Some("Mais")));
    assert_eq!(d.cur.len(), 3);
    assert!(d.push(2));
    assert_eq!((d.depth(), d.title()), (2, Some("Deep")));
    assert_eq!(d.cur[0].id, "deep-a");
    assert_eq!(d.pop(), Some(2));
    assert_eq!(d.cur[1].id, "s1");
    assert_eq!(d.pop(), Some(1));
    assert_eq!((d.depth(), d.title(), d.cur.len()), (0, None, 3));
    assert_eq!(d.pop(), None);
  }

  #[test]
  fn nav_skips_disabled_rows_inside_a_submenu() {
    let mut d = Drill::default();
    d.reset(sub_items());
    d.push(1);
    let en = enabled_of(&d.cur);
    assert_eq!(en, [false, true, true]);
    assert_eq!(next_enabled(&en, None, 1), Some(1));
    assert_eq!(next_enabled(&en, Some(2), 1), Some(1));
    assert_eq!(next_enabled(&en, Some(1), -1), Some(2));
  }

  #[test]
  fn width_fits_labels_and_shortcuts_within_limits() {
    assert_eq!(menu_width(&items(&[false]), ""), WIDTH);
    let long = Item { accel: "Ctrl+Shift+Alt+Del".into(), ..Item::new("x", "Uma opcao com nome comprido", "") };
    let w = menu_width(std::slice::from_ref(&long), "");
    assert!(w > WIDTH && w <= MAX_WIDTH, "{w}");
    let huge = Item { label: "x".repeat(200), ..long.clone() };
    assert_eq!(menu_width(&[huge], ""), MAX_WIDTH);
    let plain = Item::new("x", "Uma opcao com nome comprido", "");
    assert!(menu_width(&[long], "") > menu_width(std::slice::from_ref(&plain), ""));
    let checked = Item { checked: true, ..plain.clone() };
    assert!(menu_width(&[checked], "") >= menu_width(&[plain], ""));
  }
}
