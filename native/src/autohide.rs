//! Auto-hide for the bars (`barAutoHide`), ported from src-tauri/src/autohide.rs. A Slint timer
//! polls the pointer every 40 ms on the UI thread (GetCursorPos only: no hooks, no raw input,
//! see the Fixed rules) and slides each bar in or out (`Bar.hidden`, a Slint animation of the
//! content). The window itself never moves: while the content slides, a frame timer clips the
//! window to the part the content still covers (`BarCtl::clip_to_content`), so DWM's shadow or
//! stale pixels never outline the empty strip; once slid out it is parked (click-through and
//! cloaked, see `BarCtl::park`).
//!
//! Auto-hide bars are not registered as AppBars (see appbar.rs), so they reserve no space.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use choc_core::{hwnd, settings};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use choc_core::settings::{EDGE_BOTTOM, EDGE_LEFT, EDGE_RIGHT};

use crate::appbar::{self, BarGeom};
use crate::bar;

const TICK: Duration = Duration::from_millis(40);
/// Clip updates while a bar slides (about one per frame).
const FRAME: Duration = Duration::from_millis(8);
/// Longest slide (280 ms out, 240 ms in, in bar.slint) plus a margin.
const SLIDE_TIME: Duration = Duration::from_millis(300);
/// How long the pointer may be away from a revealed bar before it slides out.
const HIDE_DELAY: Duration = Duration::from_millis(400);
/// Time given to the slide-out (a 280 ms animation in bar.slint) before the window is parked.
const CLICK_THROUGH_DELAY: Duration = Duration::from_millis(320);
/// Width of the screen-edge strip that reveals the bar (physical px).
const EDGE_STRIP: i32 = 2;
/// Extra room around the bar the pointer may wander into without hiding it (logical px).
const SLACK: f64 = 16.0;

struct State {
  revealed: bool,
  /// When the pointer left the bar (while revealed).
  away_since: Option<Instant>,
  /// When to park the window (while slid out).
  click_through_at: Option<Instant>,
  click_through: bool,
  /// Until when the content is sliding (the window clip follows it).
  moving_until: Option<Instant>,
}

impl State {
  fn new() -> Self {
    State { revealed: true, away_since: None, click_through_at: None, click_through: false, moving_until: None }
  }
}

thread_local! {
  static STATES: RefCell<HashMap<isize, State>> = RefCell::new(HashMap::new());
  static TIMER: slint::Timer = slint::Timer::default();
  static FRAMES: slint::Timer = slint::Timer::default();
}

/// Starts or stops the polling to match `barAutoHide`; with it off every bar is brought back.
/// UI thread.
pub fn update() {
  if settings::bar_auto_hide() {
    TIMER.with(|t| {
      if !t.running() {
        t.start(slint::TimerMode::Repeated, TICK, tick);
      }
    });
  } else {
    TIMER.with(|t| t.stop());
    FRAMES.with(|t| t.stop());
    STATES.with(|s| s.borrow_mut().clear());
    for (h, _) in appbar::list() {
      bar::with_ctl(|c| {
        c.park(h, false);
        c.slide(h, false);
        c.settle(h);
      });
      appbar::set_revealed(hwnd(h), true);
    }
  }
}

/// A bar is going away.
pub fn forget(h: isize) {
  STATES.with(|s| {
    s.borrow_mut().remove(&h);
  });
}

fn contains(r: &RECT, p: POINT) -> bool {
  p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

/// The pointer is in the strip along the bar's screen edge (and within the bar's extent).
fn touches_edge(g: &BarGeom, p: POINT) -> bool {
  let (m, b) = (g.monitor, g.bar);
  match g.edge {
    EDGE_BOTTOM => p.y >= m.bottom - EDGE_STRIP && p.y < m.bottom && p.x >= b.left && p.x < b.right,
    EDGE_LEFT => p.x >= m.left && p.x < m.left + EDGE_STRIP && p.y >= b.top && p.y < b.bottom,
    EDGE_RIGHT => p.x >= m.right - EDGE_STRIP && p.x < m.right && p.y >= b.top && p.y < b.bottom,
    _ => p.y >= m.top && p.y < m.top + EDGE_STRIP && p.x >= b.left && p.x < b.right,
  }
}

fn tick() {
  if !settings::bar_auto_hide() {
    return;
  }
  let mut cursor = POINT::default();
  if unsafe { GetCursorPos(&mut cursor) }.is_err() {
    // Secure desktop or similar: keep the current states.
    return;
  }
  let bars = appbar::list();
  // Taken out so the callbacks below can't hit a borrowed map.
  let mut states = STATES.with(|s| std::mem::take(&mut *s.borrow_mut()));
  states.retain(|h, _| bars.iter().any(|(b, _)| b == h));
  let now = Instant::now();
  for (h, device) in &bars {
    let hw = hwnd(*h);
    let Some(g) = appbar::geom(hw) else { continue };
    // A bar seen for the first time starts revealed and slides out once the pointer is away.
    let st = states.entry(*h).or_insert_with(State::new);
    let slack = (SLACK * g.scale).round() as i32;
    let zone = RECT {
      left: g.bar.left - slack,
      top: g.bar.top - slack,
      right: g.bar.right + slack,
      bottom: g.bar.bottom + slack,
    };
    let edge = touches_edge(&g, cursor);
    let inside = contains(&zone, cursor);
    // A popup of this bar is open. It is the foreground window then, so this never reveals over
    // a fullscreen app by itself.
    let popup = crate::bar_has_open_popup(device);
    if inside || popup || edge {
      st.away_since = None;
    } else if st.revealed && st.away_since.is_none() {
      st.away_since = Some(now);
    }
    let want = edge || popup || (st.revealed && st.away_since.is_none_or(|t| now - t < HIDE_DELAY));
    if want && !st.revealed {
      bar::with_ctl(|c| {
        c.park(*h, false);
        c.slide(*h, false);
      });
      st.revealed = true;
      st.click_through = false;
      st.click_through_at = None;
      st.moving_until = Some(now + SLIDE_TIME);
      appbar::set_revealed(hw, true);
    } else if !want && st.revealed {
      st.revealed = false;
      st.away_since = None;
      st.click_through_at = Some(now + CLICK_THROUGH_DELAY);
      st.moving_until = Some(now + SLIDE_TIME);
      appbar::set_revealed(hw, false);
      bar::with_ctl(|c| c.slide(*h, true));
    }
    if !st.revealed && !st.click_through && st.click_through_at.is_some_and(|t| now >= t) {
      bar::with_ctl(|c| c.park(*h, true));
      st.click_through = true;
    }
  }
  let moving = states.values().any(|st| st.moving_until.is_some());
  STATES.with(|s| *s.borrow_mut() = states);
  if moving {
    FRAMES.with(|t| {
      if !t.running() {
        t.start(slint::TimerMode::Repeated, FRAME, frame);
      }
    });
  }
}

/// Keeps the clip of each sliding bar on its content; at the end of a slide in, removes it.
fn frame() {
  let now = Instant::now();
  let mut moving = false;
  STATES.with(|s| {
    for (h, st) in s.borrow_mut().iter_mut() {
      let Some(until) = st.moving_until else { continue };
      bar::with_ctl(|c| {
        c.clip_to_content(*h);
        if now >= until {
          st.moving_until = None;
          if st.revealed {
            c.settle(*h);
          }
        }
      });
      moving |= st.moving_until.is_some();
    }
  });
  if !moving {
    FRAMES.with(|t| t.stop());
  }
}
