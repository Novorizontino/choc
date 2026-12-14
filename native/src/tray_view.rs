//! The tray flyout (src/TrayView.tsx): the notification-area icons the core's tray host collects,
//! in a grid next to the bar button. Left, right and middle clicks and double clicks are forwarded
//! to the icon's owner window (`choc_core::tray::tray_click`); `Event::TrayChanged` updates the
//! icons. Escape closes it. Dragging an icon reorders them; the order is saved by the core
//! (`tray::set_tray_order`, tray_order.rs) and kept across restarts.
//!
//! Where the app's menu opens: the click posts the icon's center (physical screen px) as the
//! cursor point, the core answers `Shell_NotifyIconGetRect` with the icon's cell
//! (`tray::set_icon_rects`, refreshed whenever the flyout is placed or its icons change), and
//! `tray_menu_fix` moves the menu next to the icon when the app put it elsewhere anyway.
//!
//! Focus loss: after an icon click the icon's own menu or window takes the foreground, and the
//! item chosen in that menu may bring up a window (the app's, or a browser). The flyout stays
//! open through all of it (it is topmost, so it stays visible) and closes only on a mouse-down
//! outside it and outside the icon's menus and popups, on a switch to another app with Alt+Tab
//! or a Win-key shortcut, or the usual ways (Escape, the bar's tray button). Without an icon
//! click it closes on focus loss like the other popups. `keep_on_blur`, polled every 40 ms by
//! the popup manager while the flyout is not in front, reads the mouse buttons, the cursor and
//! the foreground (no hook: `GetAsyncKeyState`) and decides with `stays_open`; it never takes
//! the foreground back.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use choc_core::tray::{self, TrayIcon};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
  GetAsyncKeyState, VIRTUAL_KEY, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
  GA_ROOT, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindow,
  GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, WindowFromPoint,
};

use crate::icon_cache::{decode_data_url, resize_square};
use crate::tray_menu_fix;
use crate::popups::{self, Anchor, Area, OpenCtx, PopupKind};
use crate::{TrayItem, TrayWindow};

const COLS: usize = 5;
const CELL: f32 = 34.0;
const GAP: f32 = 4.0;
const PAD: f32 = 8.0;
/// Logical size of an icon in its cell.
const ICON: f32 = 16.0;
/// A look older than this says nothing about where the cursor was at the previous tick (the
/// watch was stopped meanwhile: the flyout had the focus back).
const LOOK_FRESH: Duration = Duration::from_millis(200);

/// Logical size (w, h) of the flyout for `n` icons: a 5-column grid, or the empty message.
pub fn flyout_size(n: usize) -> (f32, f32) {
  let w = COLS as f32 * CELL + (COLS - 1) as f32 * GAP + 2.0 * PAD;
  if n == 0 {
    return (w, 64.0);
  }
  let rows = n.div_ceil(COLS) as f32;
  (w, rows * CELL + (rows - 1.0) * GAP + 2.0 * PAD)
}

/// Cell `index` of the grid (as laid out in tray.slint) in physical screen px, for a flyout
/// whose top-left is `origin` at display `scale`.
pub fn cell_rect(index: usize, origin: (i32, i32), scale: f32) -> Area {
  let (col, row) = ((index % COLS) as f32, (index / COLS) as f32);
  let x = PAD + col * (CELL + GAP);
  let y = PAD + row * (CELL + GAP);
  let px = |v: f32| (v * scale).round() as i32;
  Area { left: origin.0 + px(x), top: origin.1 + px(y), right: origin.0 + px(x + CELL), bottom: origin.1 + px(y + CELL) }
}

/// A decoded tray icon, kept at source size until a scale is known.
struct Item {
  id: String,
  /// Stable key the saved order goes by (`TrayIcon::key`).
  key: String,
  tooltip: String,
  /// (w, h, straight-alpha RGBA); `None` when the icon did not decode.
  pixels: Option<(u32, u32, Vec<u8>)>,
}

struct View {
  win: slint::Weak<TrayWindow>,
  model: Rc<VecModel<TrayItem>>,
  items: RefCell<Vec<Item>>,
  /// Display scale the model was built for.
  scale: Cell<f32>,
  /// Device of the monitor it is open on (the bar whose button shows the open state).
  device: RefCell<String>,
  /// Keys of the icons the model was last built from (`None` before the first build): an icon not
  /// in it is new and fades in. Icons going away leave at once (indices drive clicks and drags).
  known: RefCell<Option<Vec<String>>>,
}

/// What `keep_on_blur` saw at its previous look: the foreground window, whether the cursor was
/// inside (the flyout or an app menu), and when.
#[derive(Clone, Copy)]
struct Seen {
  fg: isize,
  inside: bool,
  at: Option<Instant>,
}

const UNSEEN: Seen = Seen { fg: 0, inside: false, at: None };

thread_local! {
  static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
  static SEEN: Cell<Seen> = const { Cell::new(UNSEEN) };
}

fn with_view<R>(f: impl FnOnce(&Rc<View>) -> R) -> Option<R> {
  VIEW.with(|v| v.borrow().clone()).map(|v| f(&v))
}

fn decode(icons: Vec<TrayIcon>) -> Vec<Item> {
  icons
    .into_iter()
    .map(|t| Item { pixels: decode_data_url(&t.icon), id: t.id, key: t.key, tooltip: t.tooltip })
    .collect()
}

impl View {
  /// Rebuilds the model at the current scale and resizes the window to fit.
  fn refresh(&self) {
    let px = ((ICON * self.scale.get()).round() as u32).clamp(16, 64);
    let known = self.known.borrow().clone();
    let rows: Vec<TrayItem> = self
      .items
      .borrow()
      .iter()
      .map(|it| {
        let image = it.pixels.as_ref().map(|(w, h, rgba)| {
          let sq = resize_square(*w, *h, rgba, px);
          Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&sq, px, px))
        });
        TrayItem {
          has_icon: image.is_some(),
          icon: image.unwrap_or_default(),
          tooltip: SharedString::from(it.tooltip.as_str()),
          enter: known.as_ref().is_some_and(|k| !k.contains(&it.key)),
        }
      })
      .collect();
    *self.known.borrow_mut() = Some(self.items.borrow().iter().map(|it| it.key.clone()).collect());
    let n = rows.len();
    self.model.set_vec(rows);
    if let Some(win) = self.win.upgrade() {
      let (w, h) = flyout_size(n);
      win.set_content_w(w);
      win.set_content_h(h);
    }
  }

  /// The icons' cells on screen, for the core's `Shell_NotifyIconGetRect` answers. Only while
  /// the flyout is open (its position is known); the last ones stay until then.
  fn publish_rects(&self) {
    let Some(origin) = popups::position_of(PopupKind::Tray) else { return };
    let scale = self.scale.get();
    let rects = self
      .items
      .borrow()
      .iter()
      .enumerate()
      .map(|(i, it)| {
        let r = cell_rect(i, origin, scale);
        (it.id.clone(), (r.left, r.top, r.right, r.bottom))
      })
      .collect();
    tray::set_icon_rects(rects);
  }

  /// The user dropped icon `from` on slot `to`: shows the new order at once and saves it (the
  /// core sends the reordered list back, which changes nothing then).
  fn reorder(&self, from: i32, to: i32) {
    let keys = {
      let mut items = self.items.borrow_mut();
      let (from, to) = (from.max(0) as usize, to.max(0) as usize);
      if from >= items.len() || to >= items.len() || from == to {
        return;
      }
      let it = items.remove(from);
      items.insert(to, it);
      items.iter().map(|it| it.key.clone()).collect::<Vec<_>>()
    };
    self.refresh();
    self.publish_rects();
    tray::set_tray_order(keys);
  }

  fn click(&self, index: i32, button: &str, double: bool) {
    let index = index.max(0) as usize;
    let id = match self.items.borrow().get(index) {
      Some(it) => it.id.clone(),
      None => return,
    };
    let scale = self.scale.get();
    let icon = popups::position_of(PopupKind::Tray).map(|o| cell_rect(index, o, scale));
    self.publish_rects();
    // The icon's center, not the cursor: what the app places its menu by.
    let (x, y) = match icon {
      Some(r) => ((r.left + r.right) / 2, (r.top + r.bottom) / 2),
      None => cursor(),
    };
    let button = if double { "double" } else { button };
    if let Err(e) = tray::tray_click(id, button.to_string(), x, y) {
      log::warn!("[tray] click failed: {e}");
      return;
    }
    // Left or right click can open a menu or a small popup: keep it by the icon.
    if let (Some(icon), "left" | "right") = (icon, button)
      && let Some((_, pid)) = tray::last_click()
    {
      tray_menu_fix::watch(pid, icon, bar_edge(), scale);
    }
  }
}

fn cursor() -> (i32, i32) {
  let mut p = windows::Win32::Foundation::POINT::default();
  unsafe {
    let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p);
  }
  (p.x, p.y)
}

/// Edge of the bar the flyout hangs from (`EDGE_*`); bottom when it was not opened from a bar.
fn bar_edge() -> u32 {
  match popups::anchor_of(PopupKind::Tray) {
    Some(Anchor::Bar { hwnd, .. }) => {
      crate::appbar::geom(HWND(hwnd as *mut _)).map(|g| g.edge).unwrap_or(choc_core::settings::EDGE_BOTTOM)
    }
    _ => choc_core::settings::EDGE_BOTTOM,
  }
}

fn set_bar_open(device: Option<&str>) {
  crate::bar::with_ctl(|c| c.set_tray_open(device));
}

// --- Public API (UI thread) -----------------------------------------------------------------------------

/// Wires the window and takes the icons the host already has. Call once at startup.
pub fn install(win: &TrayWindow) {
  let model = Rc::new(VecModel::<TrayItem>::default());
  win.set_items(ModelRc::from(model.clone()));
  let view = Rc::new(View {
    win: win.as_weak(),
    model,
    items: RefCell::new(decode(tray::get_tray_icons())),
    scale: Cell::new(1.0),
    device: RefCell::new(String::new()),
    known: RefCell::new(None),
  });
  view.refresh();
  VIEW.with(|c| *c.borrow_mut() = Some(view));

  win.on_icon_click(|i, b| {
    let button = match b {
      1 => "right",
      2 => "middle",
      _ => "left",
    };
    with_view(|v| v.click(i, button, false));
  });
  win.on_icon_double(|i| {
    with_view(|v| v.click(i, "double", false));
  });
  win.on_escape(|| popups::hide(PopupKind::Tray, false));
  win.on_reorder(|from, to| {
    with_view(|v| v.reorder(from, to));
  });
}

/// `Event::TrayChanged`: new icon list.
pub fn on_changed(icons: Vec<TrayIcon>) {
  let items = decode(icons);
  with_view(|v| {
    *v.items.borrow_mut() = items;
    v.refresh();
  });
  // The grid may have grown or shrunk while open: its anchor edge decides where it grows.
  popups::reposition(PopupKind::Tray);
  with_view(|v| v.publish_rects());
}

pub fn prepare(ctx: &OpenCtx) {
  with_view(|v| {
    v.scale.set(ctx.scale);
    *v.device.borrow_mut() = ctx.device.to_string();
    if let Some(win) = v.win.upgrade() {
      win.invoke_reset_drag();
    }
    v.refresh();
  });
  tray::clear_last_click();
  SEEN.with(|s| s.set(UNSEEN));
}

pub fn after_show() {
  with_view(|v| {
    if let Some(win) = v.win.upgrade() {
      win.invoke_focus_panel();
    }
    v.publish_rects();
    let dev = v.device.borrow().clone();
    set_bar_open(Some(&dev));
  });
}

pub fn hidden() {
  set_bar_open(None);
  with_view(|v| {
    if let Some(win) = v.win.upgrade() {
      win.invoke_reset_drag();
    }
  });
}

fn window_pid(h: HWND) -> u32 {
  let mut pid = 0u32;
  unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
  pid
}

/// The foreground window belongs to the clicked icon: a popup menu (class #32768), a window of
/// the icon's process, or a window owned by one.
fn foreground_is_from_click(fg: HWND, pid: u32) -> bool {
  if fg.is_invalid() {
    // Nothing in front (transient while a menu opens or closes).
    return true;
  }
  let mut class = [0u16; 16];
  let n = unsafe { GetClassNameW(fg, &mut class) }.max(0) as usize;
  if String::from_utf16_lossy(&class[..n]) == "#32768" || window_pid(fg) == pid {
    return true;
  }
  unsafe { GetWindow(fg, GW_OWNER) }.is_ok_and(|o| !o.is_invalid() && window_pid(o) == pid)
}

/// One look at the input while the flyout is open but not in front, after an icon click.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
  /// A mouse button is down now.
  pub down: bool,
  /// A mouse button went down since the previous look (a click shorter than a tick).
  pub pressed: bool,
  /// The cursor is over the flyout or over one of the clicked icon's menus or popups.
  pub inside: bool,
  /// It was at the previous look (a recent one).
  pub was_inside: bool,
  /// The foreground window is not the one of the previous look.
  pub fg_changed: bool,
  /// The foreground is the flyout, nothing, a menu, or a window of the clicked icon's process.
  pub fg_related: bool,
  /// Alt or a Win key is held (Alt+Tab, Win+number, Win+D...).
  pub switch_key: bool,
}

/// Whether the flyout stays open after `look`. It goes on a mouse-down outside it and outside
/// the icon's menus (a click shorter than a tick is also judged by where the cursor was at the
/// previous look: the menu it chose from may be gone by now), or when Alt or Win moves the
/// foreground to an unrelated window. A window brought up by the chosen menu item alone (an app
/// window, a browser) does not close it.
pub fn stays_open(look: Look) -> bool {
  let clicked_outside = if look.down { !look.inside } else { look.pressed && !look.inside && !look.was_inside };
  let switched_away = look.switch_key && look.fg_changed && !look.fg_related;
  !(clicked_outside || switched_away)
}

/// (a mouse button is down now, one went down since the last call).
fn mouse_buttons() -> (bool, bool) {
  [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().fold((false, false), |(down, pressed), vk| {
    let s = unsafe { GetAsyncKeyState(vk.0 as i32) } as u16;
    (down || s & 0x8000 != 0, pressed || s & 0x0001 != 0)
  })
}

fn key_held(vk: VIRTUAL_KEY) -> bool {
  unsafe { GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000 != 0 }
}

/// The window under `p` is a menu (#32768) or a menu-like popup of the process `pid`
/// (`tray_menu_fix::menu_like`). A captioned app window is not: a click there is outside.
fn over_app_popup(p: POINT, pid: u32) -> bool {
  let h = unsafe { WindowFromPoint(p) };
  if h.is_invalid() {
    return false;
  }
  let root = unsafe { GetAncestor(h, GA_ROOT) };
  let root = if root.is_invalid() { h } else { root };
  let mut class = [0u16; 64];
  let n = unsafe { GetClassNameW(root, &mut class) }.max(0) as usize;
  let class = String::from_utf16_lossy(&class[..n]);
  if class == "#32768" {
    return true;
  }
  if window_pid(root) != pid {
    return false;
  }
  let (style, ex_style) = unsafe { (GetWindowLongW(root, GWL_STYLE) as u32, GetWindowLongW(root, GWL_EXSTYLE) as u32) };
  tray_menu_fix::menu_like(&class, style, ex_style)
}

/// Asked by the popup manager while the flyout is open but not in front: after an icon click it
/// stays until `stays_open` says otherwise; without one it closes at once (plain focus loss).
pub fn keep_on_blur() -> bool {
  let Some((_, pid)) = tray::last_click() else { return false };
  let Some(me) = popups::hwnd_of(PopupKind::Tray) else { return false };
  let (down, pressed) = mouse_buttons();
  let mut cursor = POINT::default();
  let mut rect = RECT::default();
  let known = unsafe { GetCursorPos(&mut cursor).is_ok() && GetWindowRect(HWND(me as *mut _), &mut rect).is_ok() };
  // Unknown cursor or rect: count it as inside, never close on a guess.
  let inside = !known || Area::from(rect).contains((cursor.x, cursor.y)) || over_app_popup(cursor, pid);
  let fg = unsafe { GetForegroundWindow() };
  let seen = SEEN.with(|s| s.get());
  let recent = seen.at.is_some_and(|t| t.elapsed() < LOOK_FRESH);
  let look = Look {
    down,
    pressed,
    inside,
    was_inside: recent && seen.inside,
    fg_changed: fg.0 as isize != seen.fg,
    fg_related: fg.0 as isize == me || foreground_is_from_click(fg, pid),
    switch_key: key_held(VK_MENU) || key_held(VK_LWIN) || key_held(VK_RWIN),
  };
  SEEN.with(|s| s.set(Seen { fg: fg.0 as isize, inside, at: Some(Instant::now()) }));
  stays_open(look)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn cells_follow_the_slint_grid() {
    // tray.slint: x 8 + col * 38, y 8 + row * 38, 34 px cells
    assert_eq!(cell_rect(0, (100, 200), 1.0), Area { left: 108, top: 208, right: 142, bottom: 242 });
    assert_eq!(cell_rect(6, (100, 200), 1.0), Area { left: 146, top: 246, right: 180, bottom: 280 });
    assert_eq!(cell_rect(4, (0, 0), 1.5), Area { left: 240, top: 12, right: 291, bottom: 63 });
  }

  const QUIET: Look = Look {
    down: false,
    pressed: false,
    inside: false,
    was_inside: false,
    fg_changed: false,
    fg_related: true,
    switch_key: false,
  };

  #[test]
  fn flyout_stays_while_nothing_happens_or_the_menu_is_used() {
    assert!(stays_open(QUIET));
    // Mouse down on a menu item (or on the flyout).
    assert!(stays_open(Look { down: true, inside: true, ..QUIET }));
    // A click shorter than a tick: the menu is gone, but the cursor was on it at the last look.
    assert!(stays_open(Look { pressed: true, was_inside: true, ..QUIET }));
  }

  #[test]
  fn a_window_opened_by_the_chosen_item_keeps_it() {
    // "Open settings" brings the app's window up; "Open website" a browser (another process).
    assert!(stays_open(Look { fg_changed: true, fg_related: true, ..QUIET }));
    assert!(stays_open(Look { fg_changed: true, fg_related: false, ..QUIET }));
    // Alt held in that browser (its menu bar) without a switch: still open.
    assert!(stays_open(Look { switch_key: true, fg_related: false, ..QUIET }));
  }

  #[test]
  fn flyout_closes_on_a_click_outside() {
    assert!(!stays_open(Look { down: true, ..QUIET }));
    // Still down: what counts is where the cursor is now.
    assert!(!stays_open(Look { down: true, pressed: true, was_inside: true, ..QUIET }));
    // A click shorter than a tick, nowhere near the flyout or a menu.
    assert!(!stays_open(Look { pressed: true, ..QUIET }));
  }

  #[test]
  fn flyout_closes_on_alt_tab_or_win_to_another_app() {
    assert!(!stays_open(Look { switch_key: true, fg_changed: true, fg_related: false, ..QUIET }));
    // Alt+Tab back to the icon's own app keeps it.
    assert!(stays_open(Look { switch_key: true, fg_changed: true, fg_related: true, ..QUIET }));
  }

  #[test]
  fn size_follows_the_icon_count() {
    assert_eq!(flyout_size(0), (202.0, 64.0));
    assert_eq!(flyout_size(1), (202.0, 50.0));
    assert_eq!(flyout_size(5), (202.0, 50.0));
    assert_eq!(flyout_size(6), (202.0, 88.0));
    assert_eq!(flyout_size(11), (202.0, 126.0));
  }
}
