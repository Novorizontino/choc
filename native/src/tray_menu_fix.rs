//! Keeps a tray icon's menu next to the icon. After a click on an icon in the tray flyout, the
//! app shows its menu (or a small popup) where it thinks the icon is: the point we posted, its
//! `Shell_NotifyIconGetRect` answer (the core answers it with the flyout's cells), or its own
//! idea of explorer's tray, which can be a screen corner. For `WATCH_FOR` after the click, a
//! WinEvent hook (out of context, filtered on the icon owner's process) sees its windows show;
//! the first popup-like one is moved next to the icon (`menu_position`) when it is not near it
//! already, and the watch ends there (submenus open later, beside their parent: left alone).
//!
//! The hook callback runs on the UI thread from its message loop. It only reads window state
//! (no message is sent) and moves the window with `SWP_ASYNCWINDOWPOS`, which never waits for
//! the app's thread.

use std::cell::RefCell;
use std::time::Duration;

use choc_core::settings::{EDGE_BOTTOM, EDGE_LEFT, EDGE_RIGHT, EDGE_TOP};
use slint::Timer;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
  EVENT_OBJECT_SHOW, EVENT_SYSTEM_MENUPOPUPSTART, GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassNameW,
  GetWindowLongW, GetWindowRect, IsWindowVisible, OBJID_WINDOW, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE,
  SWP_NOZORDER, SetWindowPos, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_CAPTION, WS_CHILD, WS_EX_NOACTIVATE,
  WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::popups::{Area, flyout_position, work_area_at};

/// How long after a click the icon's menu is waited for.
const WATCH_FOR: Duration = Duration::from_millis(1500);
/// A window whose nearest edge is farther than this (logical px) from the icon's center is moved.
const NEAR: f32 = 48.0;
/// Gap between the icon and the moved menu (logical px).
const GAP: f32 = 4.0;
/// Bigger than this share of the work area: an app window, not a menu.
const MAX_SHARE: f64 = 0.6;
/// Classes of the icon owner's windows that are never its menu.
const IGNORED_CLASSES: [&str; 6] =
  ["tooltips_class32", "SysShadow", "IME", "MSCTFIME UI", "Default IME", "NotifyIconOverflowWindow"];

// --- Pure math (physical px) --------------------------------------------------------------------------

/// Distance from `p` to the nearest point of `r` (0 inside), the larger of the two axes.
pub fn distance(r: Area, p: (i32, i32)) -> i32 {
  let dx = (r.left - p.0).max(p.0 - r.right).max(0);
  let dy = (r.top - p.1).max(p.1 - r.bottom).max(0);
  dx.max(dy)
}

/// Top-left of a menu of `size` next to the tray icon `icon`, on the side away from the bar's
/// `edge` (above for a bottom bar, below for a top bar, right of a left bar, left of a right
/// bar), centered on the icon along the other axis, clamped inside `work`.
pub fn menu_position(icon: Area, edge: u32, size: (i32, i32), work: Area, gap: i32) -> (i32, i32) {
  let center = ((icon.left + icon.right) / 2, (icon.top + icon.bottom) / 2);
  flyout_position(icon, edge, center, size, work, gap, 0)
}

/// Window class and style worth moving: a menu (#32768), or a small popup / tool window that is
/// not a captioned app window, a child, a click-through overlay or a known non-menu class.
pub fn menu_like(class: &str, style: u32, ex_style: u32) -> bool {
  if class == "#32768" {
    return true;
  }
  if IGNORED_CLASSES.contains(&class) || style & WS_CHILD.0 != 0 || style & WS_CAPTION.0 == WS_CAPTION.0 {
    return false;
  }
  if ex_style & WS_EX_TRANSPARENT.0 != 0 && ex_style & WS_EX_NOACTIVATE.0 != 0 {
    return false;
  }
  style & WS_POPUP.0 != 0 || ex_style & WS_EX_TOOLWINDOW.0 != 0
}

/// Small enough to be a menu: at least 8 px each way, at most `MAX_SHARE` of the work area.
pub fn menu_sized(r: Area, work: Area) -> bool {
  let (w, h) = ((r.right - r.left) as i64, (r.bottom - r.top) as i64);
  let (ww, wh) = ((work.right - work.left).max(1) as i64, (work.bottom - work.top).max(1) as i64);
  w >= 8 && h >= 8 && (w * h) as f64 <= MAX_SHARE * (ww * wh) as f64
}

// --- Watch ----------------------------------------------------------------------------------------------

struct Watch {
  /// The clicked icon (physical screen px).
  icon: Area,
  edge: u32,
  scale: f32,
  hooks: Vec<HWINEVENTHOOK>,
  timer: Timer,
}

thread_local! {
  static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

/// Watches the next `WATCH_FOR` for a menu of process `pid` and moves it next to `icon` if it
/// opens elsewhere. `edge`: the edge of the bar the tray flyout hangs from (`EDGE_*`). UI thread.
pub fn watch(pid: u32, icon: Area, edge: u32, scale: f32) {
  stop();
  if pid == 0 {
    return;
  }
  let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
  let hooks: Vec<HWINEVENTHOOK> = unsafe {
    [
      SetWinEventHook(EVENT_SYSTEM_MENUPOPUPSTART, EVENT_SYSTEM_MENUPOPUPSTART, None, Some(on_event), pid, 0, flags),
      SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_event), pid, 0, flags),
    ]
  }
  .into_iter()
  .filter(|h| !h.is_invalid())
  .collect();
  if hooks.is_empty() {
    log::warn!("[tray] menu watch: SetWinEventHook failed");
    return;
  }
  let timer = Timer::default();
  timer.start(slint::TimerMode::SingleShot, WATCH_FOR, stop);
  let edge = if [EDGE_BOTTOM, EDGE_TOP, EDGE_LEFT, EDGE_RIGHT].contains(&edge) { edge } else { EDGE_BOTTOM };
  WATCH.with(|w| *w.borrow_mut() = Some(Watch { icon, edge, scale, hooks, timer }));
}

/// Ends the watch (timeout, or a menu was handled).
pub fn stop() {
  let Some(w) = WATCH.with(|w| w.try_borrow_mut().ok().and_then(|mut w| w.take())) else { return };
  w.timer.stop();
  for h in w.hooks {
    unsafe {
      let _ = UnhookWinEvent(h);
    }
  }
}

unsafe extern "system" fn on_event(
  _hook: HWINEVENTHOOK,
  event: u32,
  hwnd: HWND,
  id_object: i32,
  id_child: i32,
  _thread: u32,
  _time: u32,
) {
  if hwnd.is_invalid() || (event == EVENT_OBJECT_SHOW && (id_object != OBJID_WINDOW.0 || id_child != 0)) {
    return;
  }
  // Read what is needed and let go of the borrow before acting.
  let Some((icon, edge, scale)) =
    WATCH.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().map(|w| (w.icon, w.edge, w.scale))))
  else {
    return;
  };
  if handle(hwnd, icon, edge, scale) {
    // Defer: `stop` unhooks, which should not happen from inside the hook's own callback.
    Timer::single_shot(Duration::ZERO, stop);
  }
}

/// Moves `hwnd` next to the icon if it is the menu and is not near it. True when it was a
/// candidate (moved or already in place): the watch is over.
fn handle(hwnd: HWND, icon: Area, edge: u32, scale: f32) -> bool {
  unsafe {
    if GetAncestor(hwnd, GA_ROOT) != hwnd || !IsWindowVisible(hwnd).as_bool() {
      return false;
    }
    let mut buf = [0u16; 64];
    let n = GetClassNameW(hwnd, &mut buf).max(0) as usize;
    let class = String::from_utf16_lossy(&buf[..n]);
    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if !menu_like(&class, style, ex) {
      return false;
    }
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_err() {
      return false;
    }
    let r = Area::from(rc);
    let center = ((icon.left + icon.right) / 2, (icon.top + icon.bottom) / 2);
    let (work, _) = work_area_at(center);
    if !menu_sized(r, work) {
      return false;
    }
    if distance(r, center) as f32 <= NEAR * scale {
      return true;
    }
    let size = (r.right - r.left, r.bottom - r.top);
    let (x, y) = menu_position(icon, edge, size, work, (GAP * scale).round() as i32);
    let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
    true
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const ICON: Area = Area { left: 1000, top: 900, right: 1036, bottom: 936 };

  #[test]
  fn distance_is_zero_inside_and_per_axis_outside() {
    let r = Area { left: 100, top: 100, right: 200, bottom: 200 };
    assert_eq!(distance(r, (150, 150)), 0);
    assert_eq!(distance(r, (250, 150)), 50);
    assert_eq!(distance(r, (150, 40)), 60);
    assert_eq!(distance(r, (230, 260)), 60);
  }

  #[test]
  fn bottom_bar_menu_goes_above_the_icon_centered() {
    let work = Area { left: 0, top: 0, right: 1920, bottom: 1040 };
    assert_eq!(menu_position(ICON, EDGE_BOTTOM, (200, 300), work, 4), (1018 - 100, 900 - 4 - 300));
  }

  #[test]
  fn top_bar_menu_goes_below() {
    let icon = Area { left: 1000, top: 60, right: 1036, bottom: 96 };
    let work = Area { left: 0, top: 40, right: 1920, bottom: 1080 };
    assert_eq!(menu_position(icon, EDGE_TOP, (200, 300), work, 4), (918, 100));
  }

  #[test]
  fn side_bars_put_the_menu_beside() {
    let icon = Area { left: 60, top: 500, right: 96, bottom: 536 };
    let work = Area { left: 40, top: 0, right: 1920, bottom: 1080 };
    assert_eq!(menu_position(icon, EDGE_LEFT, (200, 300), work, 4), (100, 518 - 150));
    let icon = Area { left: 1820, top: 500, right: 1856, bottom: 536 };
    let work = Area { left: 0, top: 0, right: 1880, bottom: 1080 };
    assert_eq!(menu_position(icon, EDGE_RIGHT, (200, 300), work, 4), (1820 - 4 - 200, 368));
  }

  #[test]
  fn the_menu_is_clamped_to_the_work_area() {
    let work = Area { left: 0, top: 0, right: 1920, bottom: 1040 };
    let icon = Area { left: 1880, top: 900, right: 1916, bottom: 936 };
    assert_eq!(menu_position(icon, EDGE_BOTTOM, (300, 300), work, 4).0, 1920 - 300);
    // a tall menu above an icon near the top: kept on screen
    let icon = Area { left: 500, top: 100, right: 536, bottom: 136 };
    assert_eq!(menu_position(icon, EDGE_BOTTOM, (200, 600), work, 4).1, 0);
  }

  #[test]
  fn only_menus_and_small_popups_qualify() {
    assert!(menu_like("#32768", 0, 0));
    assert!(menu_like("Qt5QWindowPopupDropShadowSaveBits", WS_POPUP.0, WS_EX_TOOLWINDOW.0));
    assert!(!menu_like("tooltips_class32", WS_POPUP.0, WS_EX_TOOLWINDOW.0));
    assert!(!menu_like("Chrome_WidgetWin_1", WS_POPUP.0 | WS_CAPTION.0, 0));
    assert!(!menu_like("Child", WS_CHILD.0, 0));
    assert!(!menu_like("Plain", 0, 0));
    assert!(!menu_like("Overlay", WS_POPUP.0, WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0));
  }

  #[test]
  fn huge_or_tiny_windows_are_not_menus() {
    let work = Area { left: 0, top: 0, right: 1920, bottom: 1040 };
    assert!(menu_sized(Area { left: 0, top: 0, right: 250, bottom: 400 }, work));
    assert!(!menu_sized(Area { left: 0, top: 0, right: 1600, bottom: 900 }, work));
    assert!(!menu_sized(Area { left: 0, top: 0, right: 4, bottom: 400 }, work));
  }
}
