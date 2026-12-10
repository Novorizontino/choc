//! The bar's tooltip: one small Slint window (ui/tip.slint), created once at startup and shown
//! next to the bar while the pointer rests on a button that has a tip (the update button).
//!
//! It never takes the focus: created with `with_active(false)` (winit shows it with
//! SW_SHOWNOACTIVATE) and WS_EX_NOACTIVATE, like the non-activating popups. It sits `GAP` away
//! from the bar, so the pointer cannot reach it without leaving the button, which hides it.
//! UI thread only.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use slint::{ComponentHandle, LogicalSize, PhysicalPosition, Timer};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos};

use crate::popups::{Area, flyout_position};
use crate::{TipWindow, appbar, dwm, popups, theme};

/// Logical px between the bar window and the tip.
const GAP: f32 = 6.0;

struct Tip {
  win: TipWindow,
  hwnd: Cell<isize>,
  shown: Cell<bool>,
}

thread_local! {
  static TIP: RefCell<Option<Tip>> = const { RefCell::new(None) };
}

fn dark() -> bool {
  theme::is_dark(&choc_core::settings::current().theme, theme::system_prefers_dark())
}

/// Creates the window (off screen, hidden). Needs the event loop.
pub fn init() {
  popups::set_no_activate_next();
  let win = match TipWindow::new() {
    Ok(w) => w,
    Err(e) => {
      log::warn!("[tip] could not create the tooltip window: {e}");
      return;
    }
  };
  win.window().set_position(PhysicalPosition::new(-32000, -32000));
  if let Err(e) = win.window().show() {
    log::warn!("[tip] create failed: {e}");
  }
  let _ = win.window().hide();
  TIP.with(|t| *t.borrow_mut() = Some(Tip { win, hwnd: Cell::new(0), shown: Cell::new(false) }));
  attach(0);
}

/// Sets the OS window up once it exists (winit creates it a few turns after `show`).
fn attach(tries: u32) {
  let done = TIP.with(|t| {
    let t = t.borrow();
    let Some(tip) = t.as_ref() else { return true };
    let Some(h) = crate::hwnd_of(tip.win.window()) else { return false };
    tip.hwnd.set(h.0 as isize);
    // No material: the panel is opaque. Rounded corners, tool window, never activated.
    dwm::backdrop(h, true, "none", dark());
    appbar::make_tool_window(h, true);
    true
  });
  if !done && tries < 200 {
    Timer::single_shot(Duration::from_millis(16), move || attach(tries + 1));
  }
}

/// Shows `text` next to the bar window `bar`, centred on `point` (physical screen px) along it.
pub fn show(text: &str, bar: HWND, point: (i32, i32)) {
  let Some(g) = appbar::geom(bar) else { return };
  TIP.with(|t| {
    let t = t.borrow();
    let Some(tip) = t.as_ref() else { return };
    if tip.hwnd.get() == 0 {
      return;
    }
    tip.win.set_dark(dark());
    tip.win.set_text(text.into());
    let (w, h) = (tip.win.get_tip_w(), tip.win.get_tip_h());
    let scale = g.scale as f32;
    let size = ((w * scale).ceil() as i32, (h * scale).ceil() as i32);
    let (x, y) = flyout_position(Area::from(g.bar), g.edge, point, size, Area::from(g.monitor), (GAP * scale) as i32, 4);
    tip.win.window().set_position(PhysicalPosition::new(x, y));
    tip.win.window().set_size(LogicalSize::new(w, h));
    if let Err(e) = tip.win.window().show() {
      log::warn!("[tip] show failed: {e}");
      return;
    }
    tip.shown.set(true);
    unsafe {
      let me = HWND(tip.hwnd.get() as *mut _);
      let _ = SetWindowPos(me, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
  });
}

pub fn hide() {
  TIP.with(|t| {
    if let Some(tip) = t.borrow().as_ref()
      && tip.shown.replace(false)
    {
      let _ = tip.win.window().hide();
    }
  });
}

/// The text of the tip on screen changed (the download's progress); None hides it.
pub fn update(text: Option<&str>) {
  let shown = TIP.with(|t| t.borrow().as_ref().is_some_and(|tip| tip.shown.get()));
  if !shown {
    return;
  }
  match text {
    Some(text) => TIP.with(|t| {
      if let Some(tip) = t.borrow().as_ref() {
        tip.win.set_text(text.into());
        tip.win.window().set_size(LogicalSize::new(tip.win.get_tip_w(), tip.win.get_tip_h()));
      }
    }),
    None => hide(),
  }
}
