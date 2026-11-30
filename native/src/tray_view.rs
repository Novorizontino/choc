//! The tray flyout (src/TrayView.tsx): the notification-area icons the core's tray host collects,
//! in a grid next to the bar button. Left, right and middle clicks and double clicks are forwarded
//! to the icon's owner window (`choc_core::tray::tray_click`); `Event::TrayChanged` updates the
//! icons. Escape closes it.
//!
//! Where the app's menu opens: the click posts the icon's center (physical screen px) as the
//! cursor point, the core answers `Shell_NotifyIconGetRect` with the icon's cell
//! (`tray::set_icon_rects`, refreshed whenever the flyout is placed or its icons change), and
//! `tray_menu_fix` moves the menu next to the icon when the app put it elsewhere anyway.
//!
//! Focus loss: right after an icon click the icon's own menu or window takes the foreground;
//! the flyout then stays open until the foreground moves somewhere that is not from that click
//! (`keep_on_blur`, polled by the popup manager).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use choc_core::tray::{self, TrayIcon};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
  GW_OWNER, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowThreadProcessId,
};

use crate::icon_cache::{decode_data_url, resize_square};
use crate::tray_menu_fix;
use crate::popups::{self, Anchor, Area, OpenCtx, PopupKind};
use crate::{TrayItem, TrayWindow};

const COLS: usize = 5;
const CELL: f32 = 36.0;
const GAP: f32 = 6.0;
const PAD: f32 = 10.0;
/// Logical size of an icon in its cell.
const ICON: f32 = 20.0;
/// How long after an icon click a loss of focus is assumed to come from that click.
const CLICK_GRACE: Duration = Duration::from_secs(5);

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
}

thread_local! {
  static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}

fn with_view<R>(f: impl FnOnce(&Rc<View>) -> R) -> Option<R> {
  VIEW.with(|v| v.borrow().clone()).map(|v| f(&v))
}

fn decode(icons: Vec<TrayIcon>) -> Vec<Item> {
  icons
    .into_iter()
    .map(|t| Item { pixels: decode_data_url(&t.icon), id: t.id, tooltip: t.tooltip })
    .collect()
}

impl View {
  /// Rebuilds the model at the current scale and resizes the window to fit.
  fn refresh(&self) {
    let px = ((ICON * self.scale.get()).round() as u32).clamp(16, 64);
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
        }
      })
      .collect();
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
      eprintln!("[tray] click failed: {e}");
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
    v.refresh();
  });
  tray::clear_last_click();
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

/// Stay open while the focus is in a menu or window the last clicked icon opened.
pub fn keep_on_blur() -> bool {
  match tray::last_click() {
    Some((t, pid)) if t.elapsed() < CLICK_GRACE => foreground_is_from_click(unsafe { GetForegroundWindow() }, pid),
    _ => false,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn cells_follow_the_slint_grid() {
    // tray.slint: x 10 + col * 42, y 10 + row * 42, 36 px cells
    assert_eq!(cell_rect(0, (100, 200), 1.0), Area { left: 110, top: 210, right: 146, bottom: 246 });
    assert_eq!(cell_rect(6, (100, 200), 1.0), Area { left: 152, top: 252, right: 188, bottom: 288 });
    assert_eq!(cell_rect(4, (0, 0), 1.5), Area { left: 267, top: 15, right: 321, bottom: 69 });
  }

  #[test]
  fn size_follows_the_icon_count() {
    assert_eq!(flyout_size(0), (224.0, 64.0));
    assert_eq!(flyout_size(1), (224.0, 56.0));
    assert_eq!(flyout_size(5), (224.0, 56.0));
    assert_eq!(flyout_size(6), (224.0, 98.0));
    assert_eq!(flyout_size(11), (224.0, 140.0));
  }
}
