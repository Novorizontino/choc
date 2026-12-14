//! The bar's tooltip: one small Slint window (ui/tip.slint), created once at startup and shown
//! next to the bar while the pointer rests on a button that has a tip (the update button).
//!
//! It never takes the focus: created with `with_active(false)` (winit shows it with
//! SW_SHOWNOACTIVATE) and WS_EX_NOACTIVATE, like the non-activating popups. It sits `GAP` away
//! from the bar, so the pointer cannot reach it without leaving the button, which hides it.
//!
//! Motion: it shows `SHOW_DELAY` after the request (one timer, started by the first `show` and
//! dropped by `hide`; later `show`s only update where and what it will say), fades in over
//! 120 ms and, on `hide`, fades out over 80 ms before the OS window goes (a timer, cancelled if it
//! is shown again meanwhile). Windows' animation effects off: no fade, the delay stays. UI thread only.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use slint::{ComponentHandle, LogicalSize, PhysicalPosition, Timer, TimerMode};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos};

use crate::popups::{Area, flyout_position};
use crate::{TipWindow, appbar, dwm, popups, theme};

/// Logical px between the bar window and the tip.
const GAP: f32 = 6.0;

/// How long the pointer rests on a button before its tip appears.
const SHOW_DELAY: Duration = Duration::from_millis(400);
/// The fade-out (tip.slint, 80 ms) plus time for its last frame to be painted.
const EXIT_TIME: Duration = Duration::from_millis(100);

/// How long a hidden tip's window stays up for its fade-out; zero without motion.
fn hide_delay(motion: bool) -> Duration {
  if motion { EXIT_TIME } else { Duration::ZERO }
}

/// A `show` waiting for its delay: the text, the bar window and the point on it.
struct Request {
  text: String,
  bar: isize,
  point: (i32, i32),
}

struct Tip {
  win: TipWindow,
  hwnd: Cell<isize>,
  /// Logically shown (between `show` landing and `hide`); the window may outlive it by the fade-out.
  shown: Cell<bool>,
  /// The delay before the first show.
  delay: Timer,
  pending: RefCell<Option<Request>>,
  /// Hides the OS window once the fade-out has played.
  hide_timer: Timer,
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
  TIP.with(|t| *t.borrow_mut() = Some(Tip {
    win,
    hwnd: Cell::new(0),
    shown: Cell::new(false),
    delay: Timer::default(),
    pending: RefCell::new(None),
    hide_timer: Timer::default(),
  }));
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

/// Asks for `text` next to the bar window `bar`, centred on `point` (physical screen px) along
/// it. It appears after `SHOW_DELAY` (at once when a tip is already up: moving between buttons
/// doesn't wait again); asking again meanwhile only updates the request.
pub fn show(text: &str, bar: HWND, point: (i32, i32)) {
  let req = Request { text: text.to_owned(), bar: bar.0 as isize, point };
  TIP.with(|t| {
    let t = t.borrow();
    let Some(tip) = t.as_ref() else { return };
    if tip.hwnd.get() == 0 {
      return;
    }
    if tip.shown.get() {
      place(tip, &req);
    } else if tip.delay.running() {
      *tip.pending.borrow_mut() = Some(req);
    } else {
      *tip.pending.borrow_mut() = Some(req);
      tip.delay.start(TimerMode::SingleShot, SHOW_DELAY, || {
        TIP.with(|t| {
          if let Some(tip) = t.borrow().as_ref()
            && let Some(req) = tip.pending.borrow_mut().take()
          {
            place(tip, &req);
          }
        });
      });
    }
  });
}

/// Puts the tip on screen with the request's text and starts its fade-in.
fn place(tip: &Tip, req: &Request) {
  let bar = HWND(req.bar as *mut _);
  let Some(g) = appbar::geom(bar) else { return };
  // Back from a fade-out that has not finished: the window is still up, the fade turns around.
  tip.hide_timer.stop();
  tip.win.set_dark(dark());
  tip.win.set_motion(crate::motion::enabled());
  tip.win.set_text(req.text.as_str().into());
  let (w, h) = (tip.win.get_tip_w(), tip.win.get_tip_h());
  let scale = g.scale as f32;
  let size = ((w * scale).ceil() as i32, (h * scale).ceil() as i32);
  let (x, y) = flyout_position(Area::from(g.bar), g.edge, req.point, size, Area::from(g.monitor), (GAP * scale) as i32, 4);
  tip.win.window().set_position(PhysicalPosition::new(x, y));
  tip.win.window().set_size(LogicalSize::new(w, h));
  if let Err(e) = tip.win.window().show() {
    log::warn!("[tip] show failed: {e}");
    return;
  }
  // Read before the write: an unevaluated closed state would make the fade start at 1.
  let _ = tip.win.get_fade();
  tip.win.set_shown(true);
  tip.shown.set(true);
  unsafe {
    let me = HWND(tip.hwnd.get() as *mut _);
    let _ = SetWindowPos(me, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
  }
}

/// Drops a waiting request, or fades the tip out and hides its window.
pub fn hide() {
  TIP.with(|t| {
    let t = t.borrow();
    let Some(tip) = t.as_ref() else { return };
    tip.delay.stop();
    tip.pending.borrow_mut().take();
    if !tip.shown.replace(false) {
      return;
    }
    tip.win.set_shown(false);
    let delay = hide_delay(crate::motion::enabled());
    if delay.is_zero() {
      let _ = tip.win.window().hide();
    } else {
      tip.hide_timer.start(TimerMode::SingleShot, delay, || {
        TIP.with(|t| {
          if let Some(tip) = t.borrow().as_ref()
            && !tip.shown.get()
          {
            let _ = tip.win.window().hide();
          }
        });
      });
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

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_fade_out_holds_the_window_only_with_motion() {
    assert_eq!(hide_delay(false), Duration::ZERO);
    assert!(hide_delay(true) >= Duration::from_millis(80));
    assert!(SHOW_DELAY >= Duration::from_millis(300));
  }
}
