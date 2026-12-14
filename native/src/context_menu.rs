//! A generic context menu popup (`ui/menus/context.slint`): a list of entries (label, optional
//! icon, id) with an optional heading, opened next to whatever asked for it through the popup
//! manager (`PopupKind::ContextMenu`, `Placement::Flyout`: above a bottom bar's button, below a
//! top bar's, beside a left / right bar's). The caller passes a callback that gets the chosen
//! entry's id; the menu hides before it runs. Keyboard: Up / Down / Home / End move (wrapping,
//! over the disabled rows), Enter / Space activate, Esc closes, Left / Right go to the menu
//! beside (`Menu::on_side`, the menu bar's); a click outside closes it (focus loss).
//!
//! Rows can carry a shortcut text (`accel`), a check mark / radio dot, and a `submenu`: such a row
//! shows a chevron and opens its submenu beside the menu, in a window of its own (a cascade, as
//! deep as `MAX_DEPTH`), after the pointer rests on it (`SUB_DELAY`), at once on a click, or from
//! the keyboard (Right / Enter; Left / Esc close the deepest level). The parent stays open with its
//! row lit; a move toward the open submenu across other rows doesn't switch it (the safe triangle,
//! `aims_at`). The submenu windows are satellites of the popup manager (`popups::register_child`):
//! never activated (the root window keeps the keyboard and the focus, so a click on them is not a
//! focus loss), they close with the root. A level taller than the work area scrolls.
//!
//! A menu can carry windows (`Menu::thumbs`): a strip of their live thumbnails (DWM, see
//! src/thumbs.rs) under the heading, above the rows, on the root level; clicking one brings that
//! window to the front.
//!
//! The bar's app buttons use it for their right-click menu, the mac menu bar for its menus: those
//! also switch in place (`switch`) and follow a press-drag-release from their title (`track_press`).
//! UI thread only.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Image, ModelRc, PhysicalPosition, Timer, TimerMode, VecModel};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
  GetCursorPos, GetSystemMetrics, GetWindowRect, HWND_TOPMOST, SM_SWAPBUTTON, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
  SetWindowPos,
};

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
/// How long the pointer rests on a row before its submenu opens (or the open one closes).
const SUB_DELAY: Duration = Duration::from_millis(200);
/// The safe triangle: how long a move toward the open submenu may hold back a row change, how
/// often the pointer is sampled meanwhile, and how many samples back the move is measured from.
const AIM_TIMEOUT: Duration = Duration::from_millis(300);
const AIM_EVERY: Duration = Duration::from_millis(20);
const AIM_TRAIL: usize = 4;
/// The deepest submenu shown (a deeper one doesn't open: its row only lights).
pub const MAX_DEPTH: usize = 6;
/// A submenu's gap to its parent, its margin to the work area's ends, how far it slides in from
/// its parent's side; the root's room left to the work area (the flyout's gap and margin).
const SUB_GAP: f32 = 2.0;
const SUB_MARGIN: f32 = 4.0;
const SUB_ENTER: f32 = 6.0;
const ROOT_MARGIN: f32 = 16.0;

/// The window thumbnail strip (ui/menus/context.slint): cells of `STRIP_CELL` with the thumbnail
/// well `STRIP_THUMB` 4 px from their top and the title under it, `STRIP_GAP` apart, `STRIP_PAD`
/// above and below, a 1 px line at the bottom. At most `STRIP_MAX` windows (the previews panel,
/// a click on the button, shows them all).
pub const STRIP_CELL: (f32, f32) = (148.0, 110.0);
pub const STRIP_THUMB: (f32, f32) = (140.0, 84.0);
const STRIP_GAP: f32 = 6.0;
const STRIP_PAD: f32 = 6.0;
const STRIP_MAX: usize = 6;
/// The panel's enter (Theme.enter-time): the thumbnails show once the menu stopped moving.
const ENTER_WAIT: Duration = Duration::from_millis(180);

/// How often a press-drag from a menu title looks at the pointer (only while the button is down).
const DRAG_EVERY: Duration = Duration::from_millis(16);

/// One entry. `glyph`: a Glyph id or "pin" / "plus" / "close", empty for none; `sep`: a line
/// above; `disabled`: shown dimmed, skipped by the keyboard, not clickable. `accel`: shortcut text
/// ("Ctrl+T"), right-aligned and dim. `checked` / `radio`: a check mark / a dot in a leading column
/// (shown for every row once any row of the level has one). `submenu`: non-empty makes the row open
/// a submenu (its own id is never chosen; the chosen submenu item reports its index in its level;
/// an empty one is shown disabled, `normalize`).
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
  fn opens(&self) -> bool {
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

/// Height of the menu in logical px (uncapped: a level taller than the work area scrolls).
pub fn menu_height(items: &[Item], heading: bool) -> f32 {
  PAD * 2.0 + if heading { HEADING_H } else { 0.0 } + rows_height(items)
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

/// A copy of `items` ready to show, at every depth: no line above the first row (a separator at
/// the start of a level means nothing; the `sep` flag can't end a level nor repeat). Indices are
/// kept: callers key their actions by position. (A row with no rows under it is a plain row, and
/// `Item::opens` keeps a disabled one shut: the readers of app menus disable a submenu that
/// came back empty.)
pub fn normalize(items: &[Item]) -> Vec<Item> {
  items
    .iter()
    .enumerate()
    .map(|(n, it)| {
      let mut it = it.clone();
      if n == 0 {
        it.sep = false;
      }
      it.submenu = normalize(&it.submenu);
      it
    })
    .collect()
}

/// Height of the rows of a level (separators included), logical px.
pub fn rows_height(items: &[Item]) -> f32 {
  items.iter().map(|i| ROW_H + if i.sep { SEP_H } else { 0.0 }).sum()
}

/// Top of row `i` in its level's content (below its separator), logical px.
pub fn row_top(items: &[Item], i: usize) -> f32 {
  let above: f32 = items.iter().take(i).map(|i| ROW_H + if i.sep { SEP_H } else { 0.0 }).sum();
  above + if items.get(i).is_some_and(|it| it.sep) { SEP_H } else { 0.0 }
}

/// Where a level's rows are in its window, logical px: the viewport starts at `top`, is
/// `height` tall, and its content is scrolled by `scroll` (zero or more).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
  pub top: f32,
  pub height: f32,
  pub scroll: f32,
}

/// How far a content `content` px tall scrolls in a viewport `view` px tall.
pub fn max_scroll(content: f32, view: f32) -> f32 {
  (content - view).max(0.0)
}

/// The scroll that shows the row at `top` (content px, `ROW_H` tall) whole, moving as little as
/// possible from `scroll`.
pub fn scroll_into_view(scroll: f32, top: f32, view: f32, content: f32) -> f32 {
  let s = if top < scroll {
    top
  } else if top + ROW_H > scroll + view {
    top + ROW_H - view
  } else {
    scroll
  };
  s.clamp(0.0, max_scroll(content, view))
}

/// The row under `(x, y)` logical px from the level window's top-left (None: padding, heading,
/// a separator, outside the viewport or the window). `width`: the window's width.
pub fn row_at(items: &[Item], vp: Viewport, width: f32, x: f32, y: f32) -> Option<usize> {
  if !(PAD..width - PAD).contains(&x) || y < vp.top || y >= vp.top + vp.height {
    return None;
  }
  let cy = y - vp.top + vp.scroll;
  let mut top = 0.0;
  for (i, it) in items.iter().enumerate() {
    if it.sep {
      top += SEP_H;
    }
    if cy >= top && cy < top + ROW_H {
      return Some(i);
    }
    top += ROW_H;
  }
  None
}

/// Where a submenu window goes (physical px): `x`, `y`, its height (capped to the work area: the
/// rows scroll then) and whether it opened to the right of its parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubPlace {
  pub x: i32,
  pub y: i32,
  pub h: i32,
  pub right: bool,
}

/// A submenu's spacing, physical px: its gap to the parent, its padding above the first row,
/// its margin to the work area's ends.
#[derive(Clone, Copy, Debug)]
pub struct Spacing {
  pub gap: i32,
  pub pad: i32,
  pub margin: i32,
}

/// Places a submenu of `size` beside its parent window `parent`, its first row level with the
/// parent's row at `row_top` (the window starts `sp.pad` above it), on the work area `work` (all
/// physical px, the row's monitor). It opens on the side `prefer_right` asks for (a cascade keeps
/// its direction), else on the other one, else on the roomier side clamped to the screen; never
/// over the parent while a side fits. Vertically it shifts up to fit and, taller than the work
/// area, is capped to it (`sp.margin` off each end).
pub fn sub_position(parent: Area, row_top: i32, size: (i32, i32), work: Area, sp: Spacing, prefer_right: bool) -> SubPlace {
  let Spacing { gap, pad, margin } = sp;
  let (w, h) = size;
  let h = h.min((work.bottom - work.top - 2 * margin).max(1));
  let right_x = parent.right + gap;
  let left_x = parent.left - gap - w;
  let fits_right = right_x + w <= work.right;
  let fits_left = left_x >= work.left;
  let right = match (fits_right, fits_left) {
    (true, true) => prefer_right,
    (true, false) => true,
    (false, true) => false,
    (false, false) => work.right - parent.right >= parent.left - work.left,
  };
  let x = if right { right_x } else { left_x };
  let x = x.min(work.right - w).max(work.left);
  let y = (row_top - pad).min(work.bottom - margin - h).max(work.top + margin);
  SubPlace { x, y, h, right }
}

/// Whether `p` is inside the triangle `a`, `b`, `c` (edges included).
pub fn in_triangle(p: (i32, i32), a: (i32, i32), b: (i32, i32), c: (i32, i32)) -> bool {
  let cross = |o: (i32, i32), u: (i32, i32), v: (i32, i32)| {
    (u.0 as i64 - o.0 as i64) * (v.1 as i64 - o.1 as i64) - (u.1 as i64 - o.1 as i64) * (v.0 as i64 - o.0 as i64)
  };
  let (d1, d2, d3) = (cross(a, b, p), cross(b, c, p), cross(c, a, p));
  let neg = d1 < 0 || d2 < 0 || d3 < 0;
  let pos = d1 > 0 || d2 > 0 || d3 > 0;
  !(neg && pos)
}

/// Whether the pointer, gone from `prev` to `now`, is heading for the open submenu `child` (to
/// the right of its parent when `right`): `now` lies in the triangle from `prev` to the child's
/// near corners (the "safe triangle" of menus: crossing other parent rows on the way doesn't
/// switch the submenu). A pointer at rest aims at nothing.
pub fn aims_at(prev: (i32, i32), now: (i32, i32), child: Area, right: bool) -> bool {
  if prev == now {
    return false;
  }
  let x = if right { child.left } else { child.right };
  in_triangle(now, prev, (x, child.top), (x, child.bottom))
}

/// How many steps of `path` (row, label) still lead to a submenu in `items` (the menu was
/// refreshed while its submenus were open: those whose row vanished, moved or emptied close).
pub fn keep_path(items: &[Item], path: &[(usize, String)]) -> usize {
  let mut cur = items;
  let mut n = 0;
  for (i, label) in path {
    match cur.get(*i) {
      Some(it) if it.opens() && it.label == *label => {
        cur = &it.submenu;
        n += 1;
      }
      _ => break,
    }
  }
  n
}

fn enabled_of(items: &[Item]) -> Vec<bool> {
  items.iter().map(|i| !i.disabled).collect()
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
/// Down / Up only reveals the selection; Left / Right are the caller's (submenus, `on_side`).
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

fn cursor() -> Option<(i32, i32)> {
  let mut p = POINT::default();
  unsafe { GetCursorPos(&mut p) }.ok().map(|_| (p.x, p.y))
}

/// One window of the cascade: [0] is the root (the popup manager's ContextMenu window), the
/// others are submenu windows, created on first use and reused (`popups::register_child`).
struct Pane {
  win: ContextMenuWindow,
  model: Rc<VecModel<CtxItem>>,
  /// Submenus: hides the window once its exit played (the root's is the popup manager's).
  hide: Timer,
  /// Submenus: on screen (open, or fading out while `hide` runs).
  shown: Cell<bool>,
}

/// One open level of the cascade: [0] the root menu, then each open submenu.
struct Level {
  items: Vec<Item>,
  enabled: Vec<bool>,
  /// The parent's row this level opened from (0 for the root).
  from: usize,
  /// The highlighted row (keyboard or pointer), None until one is picked.
  sel: Option<usize>,
  /// Width of the window (logical px), for hit testing.
  width: f32,
  /// The rows' viewport; `scroll` follows the window (wheel, scrollbar, keyboard).
  vp: Viewport,
  rows_h: f32,
  /// Submenus: where the window was placed (physical px) and on which side of its parent.
  rect: Area,
  right: bool,
}

impl Level {
  fn new(items: Vec<Item>, from: usize) -> Level {
    Level {
      enabled: enabled_of(&items),
      rows_h: rows_height(&items),
      items,
      from,
      sel: None,
      width: WIDTH,
      vp: Viewport { top: PAD, height: 0.0, scroll: 0.0 },
      rect: Area { left: 0, top: 0, right: 0, bottom: 0 },
      right: true,
    }
  }

  fn opens(&self, i: usize) -> bool {
    self.items.get(i).is_some_and(Item::opens)
  }
}

struct View {
  panes: RefCell<Vec<Rc<Pane>>>,
  levels: RefCell<Vec<Level>>,
  /// Opens (or closes) a submenu once the pointer rested on a row; `sub_for`: for which (level,
  /// row) it runs.
  sub: Timer,
  sub_for: Cell<Option<(usize, Option<usize>)>>,
  /// While a submenu is open: samples the pointer (`trail`) for the safe triangle, and settles
  /// a row change it held back (`pending`: level, row, since when).
  aim: Timer,
  trail: RefCell<VecDeque<(i32, i32)>>,
  pending: Cell<Option<(usize, Option<usize>, Instant)>>,
  /// The menu being shown (or about to be).
  menu: RefCell<Option<Menu>>,
  /// Who asked for the last menu shown (`show_for`, `switch`).
  owner: RefCell<String>,
  /// Highlight the first row when the menu shows (opened from the keyboard).
  first: Cell<bool>,
  /// Height of the root's monitor work area (logical px): the root caps its height to it.
  work_h: Cell<f32>,
  /// A press-drag from the title that opened the menu (`track_press`): polls the pointer while
  /// the button is down. The title's window has the mouse capture meanwhile, so the menus
  /// themselves see neither hover nor release.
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

/// Whether `p` (physical px) is on an open submenu window, grown by `slack` px (the menu bar's
/// pointer-leave region counts them with the root menu).
pub fn on_submenu(p: (i32, i32), slack: i32) -> bool {
  with_view(|v| {
    v.levels.borrow().iter().skip(1).any(|l| {
      let r = l.rect;
      p.0 >= r.left - slack && p.0 < r.right + slack && p.1 >= r.top - slack && p.1 < r.bottom + slack
    })
  })
  .unwrap_or(false)
}

fn with_view<R>(f: impl FnOnce(&Rc<View>) -> R) -> Option<R> {
  VIEW.with(|v| v.borrow().clone()).map(|v| f(&v))
}

fn ctx_rows(items: &[Item]) -> Vec<CtxItem> {
  items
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
    .collect()
}

/// Wires a window's callbacks to level `k`.
fn wire(win: &ContextMenuWindow, k: usize) {
  win.on_key(|c| {
    with_view(|v| v.key(c));
  });
  win.on_hovered(move |i| {
    with_view(|v| v.hover(k, usize::try_from(i).ok()));
  });
  win.on_chosen(move |i| {
    with_view(|v| v.choose(k, i.max(0) as usize));
  });
  win.on_scrolled(move || {
    with_view(|v| v.scrolled(k));
  });
}

impl View {
  fn pane(&self, k: usize) -> Option<Rc<Pane>> {
    self.panes.borrow().get(k).cloned()
  }

  /// Creates the submenu window of level `k` (1..=MAX_DEPTH) if it doesn't exist yet. Done ahead
  /// (when a level with submenu rows shows) so the OS window exists and is set up by the time
  /// it opens.
  fn ensure_pane(&self, k: usize) {
    if k == 0 || k > MAX_DEPTH {
      return;
    }
    while self.panes.borrow().len() <= k {
      let n = self.panes.borrow().len();
      popups::set_no_activate_next();
      let win = match ContextMenuWindow::new() {
        Ok(w) => w,
        Err(e) => {
          let _ = popups::take_no_activate_next();
          log::warn!("[menu] submenu window: {e}");
          return;
        }
      };
      let model = Rc::new(VecModel::<CtxItem>::default());
      win.set_items(ModelRc::from(model.clone()));
      wire(&win, n);
      popups::register_child(&win);
      self.panes.borrow_mut().push(Rc::new(Pane { win, model, hide: Timer::default(), shown: Cell::new(false) }));
    }
  }

  fn push_sel(&self, k: usize) {
    let sel = self.levels.borrow().get(k).map(|l| l.sel);
    if let (Some(sel), Some(p)) = (sel, self.pane(k)) {
      p.win.set_sel(sel.map_or(-1, |i| i as i32));
    }
  }

  fn set_sel(&self, k: usize, sel: Option<usize>) {
    let changed = match self.levels.borrow_mut().get_mut(k) {
      Some(l) if l.sel != sel => {
        l.sel = sel;
        true
      }
      _ => false,
    };
    if changed {
      self.push_sel(k);
    }
  }

  /// Writes level `k`'s rows, sizes and scroll to its window.
  fn write(&self, k: usize) {
    let Some(p) = self.pane(k) else { return };
    let (rows, check, w, h, list_h, scroll, sel) = {
      let levels = self.levels.borrow();
      let Some(l) = levels.get(k) else { return };
      (
        ctx_rows(&l.items),
        l.items.iter().any(|i| i.checked || i.radio),
        l.width,
        l.vp.top + l.vp.height + PAD,
        l.vp.height,
        l.vp.scroll,
        l.sel,
      )
    };
    p.model.set_vec(rows);
    p.win.set_has_check(check);
    p.win.set_content_w(w);
    p.win.set_content_h(h);
    p.win.set_list_h(list_h);
    p.win.set_scroll_y(-scroll);
    p.win.set_sel(sel.map_or(-1, |i| i as i32));
  }

  // --- Pointer ---------------------------------------------------------------------------------

  /// The pointer is over row `i` of level `k` (None: over no row). A disabled row is not
  /// highlighted. With a submenu of `k` open, a move toward it keeps it (the safe triangle);
  /// otherwise the row lights at once and, after `SUB_DELAY`, its submenu opens (or the open
  /// one closes).
  fn hover(&self, k: usize, i: Option<usize>) {
    if k >= self.levels.borrow().len() {
      return;
    }
    self.enter(k);
    let (i, child_row) = {
      let levels = self.levels.borrow();
      let i = i.filter(|&i| levels[k].enabled.get(i) == Some(&true));
      (i, levels.get(k + 1).map(|c| c.from))
    };
    if let Some(row) = child_row
      && i != Some(row)
      && self.aiming(k)
    {
      let since = match self.pending.get() {
        Some((pk, _, t)) if pk == k => t,
        _ => Instant::now(),
      };
      self.pending.set(Some((k, i, since)));
      return;
    }
    self.apply_hover(k, i);
  }

  /// The pointer is in level `k`: the rows that lead to it stay lit, and a pending change or
  /// a delayed close of a level above it is dropped (the pointer made it into the submenu).
  fn enter(&self, k: usize) {
    for a in 0..k {
      let from = self.levels.borrow().get(a + 1).map(|l| l.from);
      if from.is_some() {
        self.set_sel(a, from);
      }
    }
    if self.pending.get().is_some_and(|(pk, _, _)| pk < k) {
      self.pending.set(None);
    }
    if self.sub_for.get().is_some_and(|(sk, _)| sk < k) {
      self.stop_sub();
    }
  }

  fn stop_sub(&self) {
    self.sub.stop();
    self.sub_for.set(None);
  }

  /// Row `i` of level `k` lights (see `hover`).
  fn apply_hover(&self, k: usize, i: Option<usize>) {
    if self.pending.get().is_some_and(|(pk, _, _)| pk == k) {
      self.pending.set(None);
    }
    let (same, child_row, opens) = {
      let levels = self.levels.borrow();
      let Some(l) = levels.get(k) else { return };
      (l.sel == i, levels.get(k + 1).map(|c| c.from), i.is_some_and(|i| l.opens(i)))
    };
    // A press-drag repeats the same row every tick: the running delay keeps running.
    if same && (self.sub_for.get() == Some((k, i)) || (i.is_some() && i == child_row)) {
      return;
    }
    self.set_sel(k, i);
    self.stop_sub();
    if i.is_some() && i == child_row {
      return;
    }
    if child_row.is_some() || opens {
      self.sub_for.set(Some((k, i)));
      self.sub.start(TimerMode::SingleShot, SUB_DELAY, move || {
        with_view(|v| v.settle_row(k, i));
      });
    }
  }

  /// The pointer rested on row `i` of level `k`: the submenu open there closes and the row's own
  /// opens.
  fn settle_row(&self, k: usize, i: Option<usize>) {
    self.sub_for.set(None);
    let still = self.levels.borrow().get(k).is_some_and(|l| l.sel == i);
    if !still {
      return;
    }
    if let Some(i) = i.filter(|&i| self.levels.borrow()[k].opens(i)) {
      self.open_child(k, i, false);
    } else {
      self.close_from(k + 1);
    }
  }

  /// Whether the pointer heads for the submenu open beside level `k` now.
  fn aiming(&self, k: usize) -> bool {
    let child = self.levels.borrow().get(k + 1).map(|c| (c.rect, c.right));
    let (Some((rect, right)), Some(now)) = (child, cursor()) else { return false };
    let prev = self.trail.borrow().front().copied();
    prev.is_some_and(|prev| aims_at(prev, now, rect, right))
  }

  /// A tick of the aim watch (a submenu is open): samples the pointer, and settles the row change
  /// held back by the triangle once the pointer stops aiming, enters the submenu, or the
  /// tolerance ran out.
  fn aim_tick(&self) {
    if self.levels.borrow().len() < 2 {
      self.aim.stop();
      self.pending.set(None);
      return;
    }
    let Some(now) = cursor() else { return };
    {
      let mut trail = self.trail.borrow_mut();
      trail.push_back(now);
      while trail.len() > AIM_TRAIL {
        trail.pop_front();
      }
    }
    // On a submenu, even over its padding (no row reports a hover there): the rows leading to it
    // stay lit and a delayed close of it is dropped.
    if let Some((m, _)) = self.hit(now)
      && m > 0
    {
      self.enter(m);
    }
    let Some((k, i, since)) = self.pending.get() else { return };
    let child = self.levels.borrow().get(k + 1).map(|c| c.rect);
    match child {
      // In the submenu now: it stays, its row stays lit.
      Some(r) if r.contains(now) => self.pending.set(None),
      Some(_) if since.elapsed() < AIM_TIMEOUT && self.aiming(k) => {}
      _ => self.apply_hover(k, i),
    }
  }

  fn start_aim(&self) {
    if self.aim.running() {
      return;
    }
    self.trail.borrow_mut().clear();
    self.aim.start(TimerMode::Repeated, AIM_EVERY, || {
      with_view(|v| v.aim_tick());
    });
  }

  /// Row `i` of level `k` was clicked (or released on after a press-drag): a submenu row opens
  /// its submenu at once, any other row runs.
  fn choose(&self, k: usize, i: usize) {
    let (ok, opens, open_here) = {
      let levels = self.levels.borrow();
      let Some(l) = levels.get(k) else { return };
      (l.enabled.get(i) == Some(&true), l.opens(i), levels.get(k + 1).is_some_and(|c| c.from == i))
    };
    if !ok {
      return;
    }
    if opens {
      self.stop_sub();
      self.pending.set(None);
      self.set_sel(k, Some(i));
      if !open_here {
        self.open_child(k, i, false);
      }
      return;
    }
    let Some(item) = self.levels.borrow()[k].items.get(i).cloned() else { return };
    let Some(menu) = self.menu.borrow_mut().take() else { return };
    popups::hide(PopupKind::ContextMenu, false);
    (menu.on_choose)(&item, i);
  }

  /// The rows of level `k` scrolled (wheel, scrollbar): its open submenu closes, it would hang
  /// beside a row that moved.
  fn scrolled(&self, k: usize) {
    let Some(p) = self.pane(k) else { return };
    let now = -p.win.get_scroll_y();
    let moved = match self.levels.borrow_mut().get_mut(k) {
      Some(l) if (l.vp.scroll - now).abs() >= 0.5 => {
        l.vp.scroll = now;
        true
      }
      _ => false,
    };
    if moved && self.levels.borrow().len() > k + 1 {
      self.stop_sub();
      self.pending.set(None);
      self.close_from(k + 1);
    }
  }

  // --- Keyboard --------------------------------------------------------------------------------

  /// A key in the menu (the root window has the keyboard): it acts on the deepest level with a
  /// lit row (a submenu the pointer opened but never entered leaves the keys on its parent, like
  /// Windows), the root at least.
  fn key(&self, code: i32) {
    let Some(key) = Key::from_code(code) else { return };
    KEYS.with(|k| k.set(k.get().wrapping_add(1)));
    let d = {
      let levels = self.levels.borrow();
      (0..levels.len()).rev().find(|&k| k == 0 || levels[k].sel.is_some()).unwrap_or(0)
    };
    let (sel, opens) = {
      let levels = self.levels.borrow();
      let Some(l) = levels.get(d) else { return };
      (l.sel, l.sel.is_some_and(|i| l.opens(i)))
    };
    match key {
      Key::Left | Key::Escape if d > 0 => return self.close_level(d),
      Key::Right | Key::Enter if opens => return self.open_child(d, sel.unwrap_or(0), true),
      Key::Left | Key::Right => {
        // The menu bar's neighbour switch (Right also from a plain row of a submenu, like
        // Windows). Cloned out: the handler replaces the menu (`switch`).
        let side = self.menu.borrow().as_ref().and_then(|m| m.on_side.clone());
        if let Some(side) = side
          && (d == 0 || key == Key::Right)
        {
          side(if key == Key::Left { -1 } else { 1 });
        }
        return;
      }
      _ => {}
    }
    let out = menu_key(&self.levels.borrow()[d].enabled, sel, key);
    match out {
      Out::Moved(i) => {
        self.stop_sub();
        self.pending.set(None);
        // The selection left the row whose submenu is open: it closes.
        self.close_from(d + 1);
        self.set_sel(d, Some(i));
        self.reveal(d, i);
      }
      Out::Activate(i) => self.choose(d, i),
      Out::Close => popups::hide(PopupKind::ContextMenu, false),
      Out::None | Out::Delete(_) => {}
    }
  }

  /// Scrolls level `k` so row `i` shows whole (keyboard selection).
  fn reveal(&self, k: usize, i: usize) {
    let scroll = {
      let mut levels = self.levels.borrow_mut();
      let Some(l) = levels.get_mut(k) else { return };
      let s = scroll_into_view(l.vp.scroll, row_top(&l.items, i), l.vp.height, l.rows_h);
      if (s - l.vp.scroll).abs() < 0.5 {
        return;
      }
      l.vp.scroll = s;
      s
    };
    if let Some(p) = self.pane(k) {
      p.win.set_scroll_y(-scroll);
    }
  }

  /// Closes level `d` (Left, Esc): its parent's row stays lit, the keyboard is there again.
  fn close_level(&self, d: usize) {
    self.stop_sub();
    self.pending.set(None);
    self.close_from(d);
  }

  // --- Levels ----------------------------------------------------------------------------------

  /// The root window's place now (physical px), from where the popup manager put it and the
  /// size it was given (the OS window's own size can lag behind a change).
  fn root_rect(&self) -> Option<(Area, f32)> {
    let (x, y) = popups::position_of(PopupKind::ContextMenu)?;
    let p = self.pane(0)?;
    let s = p.win.window().scale_factor();
    let (w, h) = (p.win.get_content_w(), p.win.get_content_h());
    Some((Area { left: x, top: y, right: x + (w * s).round() as i32, bottom: y + (h * s).round() as i32 }, s))
  }

  /// Level `k`'s window (physical px) and its display scale.
  fn level_rect(&self, k: usize) -> Option<(Area, f32)> {
    if k == 0 {
      return self.root_rect();
    }
    let rect = self.levels.borrow().get(k)?.rect;
    let s = self.pane(k)?.win.window().scale_factor();
    Some((rect, s))
  }

  /// Opens row `i` of level `k`'s submenu as level `k + 1`, beside it; `first`: its first row
  /// starts lit (keyboard). Deeper levels close; the window of `k + 1`, if shown for another
  /// row, takes the new rows in place.
  fn open_child(&self, k: usize, i: usize, first: bool) {
    let c = k + 1;
    if c > MAX_DEPTH {
      return;
    }
    let items = match self.levels.borrow().get(k) {
      Some(l) if l.opens(i) => l.items[i].submenu.clone(),
      _ => return,
    };
    self.stop_sub();
    self.pending.set(None);
    self.close_from(c + 1);
    self.ensure_pane(c);
    if self.pane(c).is_none() {
      return;
    }
    if items.iter().any(Item::opens) {
      self.ensure_pane(c + 1);
    }
    self.set_sel(k, Some(i));
    let mut level = Level::new(items, i);
    level.sel = if first { next_enabled(&level.enabled, None, 1) } else { None };
    {
      let mut levels = self.levels.borrow_mut();
      levels.truncate(c);
      levels.push(level);
    }
    if !self.place_child(c) {
      self.levels.borrow_mut().truncate(c);
      return;
    }
    self.show_pane(c);
    self.start_aim();
  }

  /// Sizes and places submenu level `c` beside its parent's row (see `sub_position`) and writes
  /// it to its window. False when the parent isn't on screen.
  fn place_child(&self, c: usize) -> bool {
    let Some((parent, scale)) = self.level_rect(c - 1) else { return false };
    let (row_y, prefer_right) = {
      let levels = self.levels.borrow();
      let (p, l) = (&levels[c - 1], &levels[c]);
      // The row's visible place: a row scrolled half out anchors at the viewport's edge.
      let y = (p.vp.top + row_top(&p.items, l.from) - p.vp.scroll).clamp(p.vp.top, p.vp.top + (p.vp.height - ROW_H).max(0.0));
      (parent.top + (y * scale).round() as i32, p.right)
    };
    let (work, mscale) = popups::work_area_at(((parent.left + parent.right) / 2, row_y));
    let px = |v: f32| (v * mscale).round() as i32;
    let (width, full_h) = {
      let levels = self.levels.borrow();
      let l = &levels[c];
      (menu_width(&l.items, ""), menu_height(&l.items, false))
    };
    let place = sub_position(parent, row_y, (px(width), px(full_h)), work, Spacing { gap: px(SUB_GAP), pad: px(PAD), margin: px(SUB_MARGIN) }, prefer_right);
    {
      let mut levels = self.levels.borrow_mut();
      let l = &mut levels[c];
      l.width = width;
      l.right = place.right;
      let view = (place.h as f32 / mscale - 2.0 * PAD).max(ROW_H.min(l.rows_h));
      let height = view.min(l.rows_h);
      // A new level starts at the top; a refreshed one keeps its scroll where it still can.
      let mut scroll = l.vp.scroll.clamp(0.0, max_scroll(l.rows_h, height));
      if let Some(s) = l.sel {
        scroll = scroll_into_view(scroll, row_top(&l.items, s), height, l.rows_h);
      }
      l.vp = Viewport { top: PAD, height, scroll };
      l.rect = Area { left: place.x, top: place.y, right: place.x + px(width), bottom: place.y + place.h };
    }
    self.write(c);
    if let Some(p) = self.pane(c) {
      p.win.window().set_position(PhysicalPosition::new(place.x, place.y));
    }
    true
  }

  /// Shows submenu window `c` (placed and written), sliding in from its parent's side; one still
  /// fading out turns back.
  fn show_pane(&self, c: usize) {
    let Some(p) = self.pane(c) else { return };
    let right = self.levels.borrow().get(c).is_some_and(|l| l.right);
    p.hide.stop();
    let hwnd = crate::hwnd_of(p.win.window());
    if !p.shown.replace(true) {
      p.win.set_enter_dx(if right { -SUB_ENTER } else { SUB_ENTER });
      p.win.set_enter_dy(0.0);
      if let Some(h) = hwnd {
        crate::gel::sync_affinity(h);
      }
      if let Err(e) = p.win.window().show() {
        log::warn!("[menu] show submenu failed: {e}");
      }
      let _ = p.win.get_content_opacity();
    }
    if let Some(h) = hwnd {
      // Shown without activation (the root keeps the keyboard): only raised above the root in
      // the topmost band.
      unsafe {
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
      }
    }
    p.win.set_open(true);
    crate::gel::wake();
  }

  /// Closes the levels from `k` on (k >= 1), each window playing its exit.
  fn close_from(&self, k: usize) {
    let k = k.max(1);
    let n = self.levels.borrow().len();
    if n <= k {
      return;
    }
    self.levels.borrow_mut().truncate(k);
    let delay = popups::hide_delay(crate::motion::enabled());
    for j in k..n {
      let Some(p) = self.pane(j) else { continue };
      if !p.shown.get() {
        continue;
      }
      p.win.set_open(false);
      if delay.is_zero() {
        p.shown.set(false);
        let _ = p.win.window().hide();
      } else {
        let w = Rc::downgrade(&p);
        p.hide.start(TimerMode::SingleShot, delay, move || {
          if let Some(p) = w.upgrade() {
            p.shown.set(false);
            let _ = p.win.window().hide();
          }
        });
      }
    }
    if k <= 1 {
      self.aim.stop();
      self.pending.set(None);
    }
  }

  // --- Root ------------------------------------------------------------------------------------

  /// Puts the pending menu on the root window and sizes it; any open submenu closes.
  fn fill(&self) {
    let items = match self.menu.borrow().as_ref() {
      Some(m) => normalize(&m.items),
      None => return,
    };
    self.stop_sub();
    self.close_from(1);
    let mut level = Level::new(items, 0);
    if self.first.take() {
      level.sel = next_enabled(&level.enabled, None, 1);
    }
    if level.items.iter().any(Item::opens) {
      self.ensure_pane(1);
    }
    *self.levels.borrow_mut() = vec![level];
    self.apply_root();
  }

  /// Shows level 0 on the root window: heading, thumbnail strip, rows, and the size (capped to
  /// the work area, the rows scrolling then).
  fn apply_root(&self) {
    let Some(p) = self.pane(0) else { return };
    let win = &p.win;
    let (heading, icon, strip) = {
      let menu = self.menu.borrow();
      let (h, i) = menu.as_ref().map_or((String::new(), None), |m| (m.heading.clone(), m.icon.clone()));
      let strip: Vec<isize> = menu.as_ref().map_or(Vec::new(), |m| m.thumbs.iter().copied().take(STRIP_MAX).collect());
      (h, i, strip)
    };
    let strip_h = strip_height(strip.len());
    let (mut w, rows_h) = {
      let levels = self.levels.borrow();
      let l = &levels[0];
      (menu_width(&l.items, &heading), l.rows_h)
    };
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
          title: if t.trim().is_empty() { heading.as_str().into() } else { t.as_str().into() },
          minimized: thumbs::is_minimized(h),
          x,
          y,
        }
      })
      .collect();
    win.set_heading(heading.as_str().into());
    win.set_heading_has_icon(icon.is_some());
    win.set_heading_icon(icon.unwrap_or_default());
    win.set_thumbs(ModelRc::new(VecModel::from(cells)));
    win.set_strip_h(strip_h);
    self.strip_h.set(strip_h);
    *self.strip.borrow_mut() = strip;
    let top = PAD + if heading.is_empty() { 0.0 } else { HEADING_H } + strip_h;
    // The flyout keeps a gap to the bar and a margin to the far end of the work area.
    let room = (self.work_h.get() - ROOT_MARGIN - top - PAD).max(ROW_H.min(rows_h));
    {
      let mut levels = self.levels.borrow_mut();
      let l = &mut levels[0];
      l.width = w;
      let height = rows_h.min(room);
      let mut scroll = l.vp.scroll.clamp(0.0, max_scroll(rows_h, height));
      if let Some(s) = l.sel {
        scroll = scroll_into_view(scroll, row_top(&l.items, s), height, rows_h);
      }
      l.vp = Viewport { top, height, scroll };
    }
    self.write(0);
  }

  /// Shows the strip's thumbnails after `wait` (the menu's enter), fading in.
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
    let Some(p) = self.pane(0) else { return };
    let scale = p.win.window().scale_factor();
    let strip = self.strip.borrow();
    let heading = self.menu.borrow().as_ref().is_some_and(|m| !m.heading.is_empty());
    let top = PAD + if heading { HEADING_H } else { 0.0 };
    let inner = self.levels.borrow().first().map_or(WIDTH, |l| l.width) - 2.0 * PAD;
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

  /// The level and row under `p` (physical px), deepest window first: (level, row or None over
  /// a window's padding). None off every window.
  fn hit(&self, p: (i32, i32)) -> Option<(usize, Option<usize>)> {
    let n = self.levels.borrow().len();
    (0..n).rev().find_map(|k| {
      let (rect, scale) = self.level_rect(k)?;
      if !rect.contains(p) {
        return None;
      }
      let levels = self.levels.borrow();
      let l = levels.get(k)?;
      let (x, y) = ((p.0 - rect.left) as f32 / scale, (p.1 - rect.top) as f32 / scale);
      Some((k, row_at(&l.items, l.vp, l.width, x, y)))
    })
  }

  /// One tick of a press-drag: lights the row under the pointer in whichever level it is; on
  /// release runs it (a submenu row opens), keeps the menu when released on a menu or the title,
  /// closes it anywhere else.
  fn drag_tick(&self) {
    let open = popups::hwnd_of(PopupKind::ContextMenu).filter(|_| *self.owner.borrow() == *self.drag_owner.borrow());
    if open.is_none() {
      return self.drag.stop();
    }
    let Some(p) = cursor() else { return };
    let hit = self.hit(p);
    if primary_down() {
      // The row under the pointer is lit, none while it is off the menus (like a mac menu).
      match hit {
        Some((k, row)) => self.hover(k, row),
        None => {
          let d = self.levels.borrow().len().saturating_sub(1);
          self.hover(d, None);
        }
      }
      return;
    }
    self.drag.stop();
    match hit {
      Some((k, Some(i))) => self.choose(k, i),
      Some(_) => {}
      None if self.drag_title.get().contains(p) => {}
      None => popups::hide(PopupKind::ContextMenu, false),
    }
  }

  /// Re-reads the open chain after the root's rows changed (`refresh`): the submenus whose row
  /// is still there take its new rows (placed by the caller), the others close; highlights stay
  /// on rows that kept their label, scrolls where they still can.
  fn refresh_chain(&self, items: Vec<Item>) {
    let path: Vec<(usize, String)> = {
      let levels = self.levels.borrow();
      (1..levels.len()).map(|k| (levels[k].from, levels[k - 1].items.get(levels[k].from).map(|i| i.label.clone()).unwrap_or_default())).collect()
    };
    let keep = keep_path(&items, &path);
    self.stop_sub();
    self.pending.set(None);
    self.close_from(keep + 1);
    let mut cur = items;
    for k in 0..=keep {
      let next = if k < keep { cur[path[k].0].submenu.clone() } else { Vec::new() };
      {
        let mut levels = self.levels.borrow_mut();
        let l = &mut levels[k];
        let sel = l.sel.filter(|&i| cur.get(i).is_some_and(|it| !it.disabled && l.items.get(i).is_some_and(|o| o.label == it.label)));
        let (from, vp, rect, right) = (l.from, l.vp, l.rect, l.right);
        *l = Level::new(cur, from);
        l.sel = sel;
        l.vp = vp;
        l.rect = rect;
        l.right = right;
      }
      // The submenus are placed again by `refresh`, once the root moved to its new size.
      if k == 0 {
        self.apply_root();
      }
      cur = next;
    }
  }
}

/// Wires the window. Call once at startup, before `popups::register`.
pub fn install(win: &ContextMenuWindow) {
  let model = Rc::new(VecModel::<CtxItem>::default());
  win.set_items(ModelRc::from(model.clone()));
  let root = Rc::new(Pane { win: win.clone_strong(), model, hide: Timer::default(), shown: Cell::new(false) });
  let view = Rc::new(View {
    panes: RefCell::new(vec![root]),
    levels: RefCell::new(Vec::new()),
    sub: Timer::default(),
    sub_for: Cell::new(None),
    aim: Timer::default(),
    trail: RefCell::new(VecDeque::new()),
    pending: Cell::new(None),
    menu: RefCell::new(None),
    owner: RefCell::new(String::new()),
    first: Cell::new(false),
    work_h: Cell::new(1000.0),
    drag: Timer::default(),
    drag_title: Cell::new(Area { left: 0, top: 0, right: 0, bottom: 0 }),
    drag_owner: RefCell::new(String::new()),
    thumbs: Thumbs::new(),
    strip: RefCell::new(Vec::new()),
    strip_h: Cell::new(0.0),
    place: Timer::default(),
  });
  VIEW.with(|v| *v.borrow_mut() = Some(view));
  wire(win, 0);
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
/// while it was showing, the jump list arrived), keeping the highlighted rows and the open
/// submenus whose rows are still there (see `View::refresh_chain`). True when the rows were
/// replaced (the caller's keys then refer to the new rows).
pub fn refresh(owner: &str, items: Vec<Item>) -> bool {
  if items.is_empty() || open_owner().as_deref() != Some(owner) {
    return false;
  }
  let done = with_view(|v| {
    let items = normalize(&items);
    match v.menu.borrow_mut().as_mut() {
      Some(m) => m.items = items.clone(),
      None => return false,
    }
    if v.levels.borrow().is_empty() {
      return false;
    }
    v.refresh_chain(items);
    true
  })
  .unwrap_or(false);
  if done {
    // The height may have changed: a menu above its button grows upward.
    popups::reposition(PopupKind::ContextMenu);
    // The submenus follow the root's new place.
    with_view(|v| {
      let n = v.levels.borrow().len();
      for k in 1..n {
        v.place_child(k);
      }
    });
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

/// Hides the context menu (and its submenus) if it is open.
pub fn hide() {
  popups::hide(PopupKind::ContextMenu, false);
}

/// `Hooks::prepare`: puts the pending menu on the window and sizes it.
pub fn prepare(ctx: &OpenCtx) {
  with_view(|v| {
    v.work_h.set(ctx.work_h);
    v.fill();
  });
}

/// `Hooks::after_show`: keyboard focus into the menu.
pub fn after_show() {
  with_view(|v| {
    if let Some(p) = v.pane(0) {
      p.win.invoke_focus_panel();
    }
    v.place_thumbs_after(ENTER_WAIT);
  });
}

/// `Hooks::hidden`: the submenus close, the menu is dropped (a later choice can't run a stale
/// callback) and the `on_closed` listener runs on the next turn (the close may be followed by
/// another open now).
pub fn hidden() {
  with_view(|v| {
    v.stop_sub();
    v.close_from(1);
    v.menu.borrow_mut().take();
    v.drag.stop();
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
    let vp = |top: f32| Viewport { top, height: rows_height(&it), scroll: 0.0 };
    assert_eq!(row_at(&it, vp(PAD), w, 50.0, 2.0), None);
    assert_eq!(row_at(&it, vp(PAD), w, 50.0, PAD + 1.0), Some(0));
    assert_eq!(row_at(&it, vp(PAD), w, 50.0, PAD + ROW_H + 4.0), None);
    assert_eq!(row_at(&it, vp(PAD), w, 50.0, PAD + ROW_H + SEP_H + 1.0), Some(1));
    assert_eq!(row_at(&it, vp(PAD), w, 50.0, PAD + 2.0 * ROW_H + SEP_H + 1.0), None);
    assert_eq!(row_at(&it, vp(PAD + HEADING_H), w, 50.0, PAD + 1.0), None);
    assert_eq!(row_at(&it, vp(PAD + HEADING_H), w, 50.0, PAD + HEADING_H + 1.0), Some(0));
    assert_eq!(row_at(&it, vp(PAD), w, 1.0, PAD + 1.0), None);
  }

  #[test]
  fn row_under_the_pointer_follows_the_scroll_and_the_viewport() {
    let it = items(&[false; 10]);
    // Three rows visible, scrolled by two and a half.
    let vp = Viewport { top: PAD, height: 3.0 * ROW_H, scroll: 2.5 * ROW_H };
    assert_eq!(row_at(&it, vp, WIDTH, 50.0, PAD + 1.0), Some(2));
    assert_eq!(row_at(&it, vp, WIDTH, 50.0, PAD + ROW_H), Some(3));
    assert_eq!(row_at(&it, vp, WIDTH, 50.0, PAD + 3.0 * ROW_H - 1.0), Some(5));
    // Below the viewport (the bottom padding) a row is hidden, not hit.
    assert_eq!(row_at(&it, vp, WIDTH, 50.0, PAD + 3.0 * ROW_H + 1.0), None);
  }

  #[test]
  fn scroll_shows_the_selected_row_moving_as_little_as_possible() {
    let it = items(&[false, false, true, false, false, false]);
    let content = rows_height(&it);
    let view = 2.0 * ROW_H;
    assert_eq!(row_top(&it, 0), 0.0);
    assert_eq!(row_top(&it, 2), 2.0 * ROW_H + SEP_H);
    assert_eq!(max_scroll(content, view), content - view);
    assert_eq!(max_scroll(10.0, 20.0), 0.0);
    // Already whole: no move.
    assert_eq!(scroll_into_view(0.0, row_top(&it, 1), view, content), 0.0);
    // Below: its bottom edge goes to the viewport's bottom.
    assert_eq!(scroll_into_view(0.0, row_top(&it, 2), view, content), row_top(&it, 2) + ROW_H - view);
    // Above: its top goes to the top.
    assert_eq!(scroll_into_view(4.0 * ROW_H, row_top(&it, 1), view, content), ROW_H);
    // The last row never scrolls past the end.
    assert_eq!(scroll_into_view(0.0, row_top(&it, 5), view, content), max_scroll(content, view));
  }

  const WORK: Area = Area { left: 0, top: 0, right: 1920, bottom: 1040 };

  fn sp(gap: i32, pad: i32, margin: i32) -> Spacing {
    Spacing { gap, pad, margin }
  }

  #[test]
  fn a_submenu_opens_right_aligned_with_its_row() {
    let parent = Area { left: 100, top: 30, right: 320, bottom: 400 };
    let p = sub_position(parent, 100, (200, 150), WORK, sp(2, 5, 4), true);
    assert_eq!(p, SubPlace { x: 322, y: 95, h: 150, right: true });
  }

  #[test]
  fn a_submenu_flips_left_when_the_right_is_full_and_keeps_that_side() {
    let parent = Area { left: 1600, top: 30, right: 1820, bottom: 400 };
    let p = sub_position(parent, 100, (200, 150), WORK, sp(2, 5, 4), true);
    assert_eq!((p.x, p.right), (1398, false));
    // A cascade that went left keeps going left while it fits.
    let parent = Area { left: 800, top: 30, right: 1020, bottom: 400 };
    assert_eq!(sub_position(parent, 100, (200, 150), WORK, sp(2, 5, 4), false).x, 598);
    // ... and turns right when the left is full.
    let parent = Area { left: 100, top: 30, right: 320, bottom: 400 };
    assert!(sub_position(parent, 100, (200, 150), WORK, sp(2, 5, 4), false).right);
  }

  #[test]
  fn a_submenu_with_no_room_on_either_side_takes_the_roomier_one_on_screen() {
    let work = Area { left: 0, top: 0, right: 800, bottom: 600 };
    let parent = Area { left: 250, top: 0, right: 550, bottom: 300 };
    let p = sub_position(parent, 50, (400, 100), work, sp(2, 5, 4), true);
    // 250 px each side: the right wins the tie, clamped to the screen.
    assert_eq!((p.x, p.right), (400, true));
    let parent = Area { left: 300, top: 0, right: 600, bottom: 300 };
    let p = sub_position(parent, 50, (400, 100), work, sp(2, 5, 4), true);
    assert_eq!((p.x, p.right), (0, false));
  }

  #[test]
  fn a_submenu_shifts_up_to_fit_and_is_capped_to_the_work_area() {
    let parent = Area { left: 100, top: 600, right: 320, bottom: 1000 };
    let p = sub_position(parent, 950, (200, 300), WORK, sp(2, 5, 4), true);
    assert_eq!((p.y, p.h), (1040 - 4 - 300, 300));
    let p = sub_position(parent, 950, (200, 5000), WORK, sp(2, 5, 4), true);
    assert_eq!((p.y, p.h), (4, 1040 - 8));
  }

  #[test]
  fn a_submenu_lands_on_the_parents_monitor_with_its_offsets() {
    // A second monitor left of the primary one, a top bar 40 px tall.
    let work = Area { left: -2560, top: 40, right: 0, bottom: 1440 };
    let parent = Area { left: -400, top: 46, right: -100, bottom: 500 };
    let p = sub_position(parent, 60, (250, 200), work, sp(3, 8, 6), true);
    // The right side would cross into the primary monitor: it opens left.
    assert_eq!(p, SubPlace { x: -400 - 3 - 250, y: 52, h: 200, right: false });
    let p = sub_position(parent, 30, (250, 200), work, sp(3, 8, 6), false);
    assert_eq!(p.y, 46, "never above the work area's top margin");
  }

  #[test]
  fn the_safe_triangle_holds_moves_toward_the_submenu() {
    let child = Area { left: 300, top: 100, right: 500, bottom: 400 };
    // From a row of the parent, down-right toward the child: aiming.
    assert!(aims_at((250, 120), (260, 130), child, true));
    // Straight down along the parent: not aiming.
    assert!(!aims_at((250, 120), (250, 160), child, true));
    // Back to the left: not aiming.
    assert!(!aims_at((250, 120), (240, 121), child, true));
    // At rest: never.
    assert!(!aims_at((250, 120), (250, 120), child, true));
    // A submenu on the left.
    let left = Area { left: 0, top: 100, right: 200, bottom: 400 };
    assert!(aims_at((250, 120), (240, 135), left, false));
    assert!(!aims_at((250, 120), (260, 135), left, false));
    assert!(in_triangle((1, 1), (0, 0), (10, 0), (0, 10)));
    assert!(in_triangle((0, 0), (0, 0), (10, 0), (0, 10)));
    assert!(!in_triangle((9, 9), (0, 0), (10, 0), (0, 10)));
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
  fn normalize_drops_leading_lines_and_disables_empty_submenus_at_every_depth() {
    let mut it = sub_items();
    it[0].sep = true;
    it[1].sep = true;
    it[1].submenu[0].sep = true;
    it.push(Item { submenu: vec![], ..Item::new("e", "Empty", "") });
    it.push(Item { submenu: vec![Item::new("z", "z", "")], ..Item::new("ok", "Ok", "") });
    let n = normalize(&it);
    assert_eq!(n.len(), it.len(), "indices are kept");
    assert!(!n[0].sep && n[1].sep);
    assert!(!n[1].submenu[0].sep);
    assert!(!n[3].opens(), "no rows under it: a plain row");
    assert!(n[4].opens());
    assert!(!n[2].opens(), "a disabled submenu row does not open");
    assert_eq!(normalize(&n), n);
  }

  #[test]
  fn a_refresh_keeps_the_submenus_whose_rows_are_still_there() {
    let it = sub_items();
    let path = vec![(1, "Mais".to_string()), (2, "Deep".to_string())];
    assert_eq!(keep_path(&it, &path), 2);
    assert_eq!(keep_path(&it, &path[..1]), 1);
    assert_eq!(keep_path(&it, &[]), 0);
    // The deep row was renamed: only the first level stays.
    let mut renamed = it.clone();
    renamed[1].submenu[2].label = "Fundo".into();
    assert_eq!(keep_path(&renamed, &path), 1);
    // The "Mais" row moved: everything closes.
    let mut moved = it.clone();
    moved.swap(0, 1);
    assert_eq!(keep_path(&moved, &path), 0);
    // It turned disabled or its submenu emptied.
    let mut off = it.clone();
    off[1].disabled = true;
    assert_eq!(keep_path(&off, &path), 0);
    let mut empty = it;
    empty[1].submenu[2].submenu.clear();
    assert_eq!(keep_path(&empty, &path), 1);
  }

  #[test]
  fn nav_skips_disabled_rows_inside_a_submenu() {
    let en = enabled_of(&sub_items()[1].submenu);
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
