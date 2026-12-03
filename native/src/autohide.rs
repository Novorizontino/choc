//! Auto-hide for the bars (`barAutoHide`), ported from src-tauri/src/autohide.rs. A Slint timer
//! polls the pointer every 40 ms on the UI thread (GetCursorPos only: no hooks, no raw input,
//! see the Fixed rules) and slides each bar in or out (`Bar.hidden`, a Slint animation of the
//! content). The window itself never moves: while the content slides it has a full-size window
//! region, so DWM draws no shadow or frame around the empty strip (`BarCtl::slide`); once slid
//! out it is parked (click-through and cloaked, see `BarCtl::park`), and once slid in it is
//! settled (no region, backdrop back, `BarCtl::settle`).
//!
//! Auto-hide bars are not registered as AppBars (see appbar.rs), so they reserve no space.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use choc_core::hwnd;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use choc_core::settings::{EDGE_BOTTOM, EDGE_LEFT, EDGE_RIGHT};

use crate::appbar::{self, BarGeom};
use crate::bar;

const TICK: Duration = Duration::from_millis(40);
/// The slide in (240 ms in bar.slint) plus a margin.
const SLIDE_TIME: Duration = Duration::from_millis(300);
/// How long the pointer may be away from a revealed bar before it slides out.
const HIDE_DELAY: Duration = Duration::from_millis(400);
/// Time given to the slide-out (a 320 ms animation in bar.slint) before the window is parked.
const CLICK_THROUGH_DELAY: Duration = Duration::from_millis(360);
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
  /// Until when the content is sliding in (then the bar is settled).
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
}

/// Starts or stops the polling: it runs while any bar auto-hides (`barAutoHide`, a style that
/// forces it, the mac dock). Bars that do not auto-hide are brought back. UI thread.
pub fn update() {
  let bars = appbar::list();
  for b in bars.iter().filter(|b| !b.auto_hide) {
    // Forget what the bar was doing; a bar that never slid is already in.
    forget(b.hwnd);
    bar::with_ctl(|c| {
      c.park(b.hwnd, false);
      c.slide(b.hwnd, false);
      c.settle(b.hwnd);
    });
    appbar::set_revealed(hwnd(b.hwnd), true);
  }
  if appbar::any_auto_hide() {
    TIMER.with(|t| {
      if !t.running() {
        t.start(slint::TimerMode::Repeated, TICK, tick);
      }
    });
  } else {
    TIMER.with(|t| t.stop());
    STATES.with(|s| s.borrow_mut().clear());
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
  if !appbar::any_auto_hide() {
    return;
  }
  let mut cursor = POINT::default();
  if unsafe { GetCursorPos(&mut cursor) }.is_err() {
    // Secure desktop or similar: keep the current states.
    return;
  }
  // Only the bars that slide away (the mac menu bar stays put next to its dock).
  let bars: Vec<_> = appbar::list().into_iter().filter(|b| b.auto_hide).collect();
  // Taken out so the callbacks below can't hit a borrowed map.
  let mut states = STATES.with(|s| std::mem::take(&mut *s.borrow_mut()));
  states.retain(|h, _| bars.iter().any(|b| b.hwnd == *h));
  let now = Instant::now();
  for info in &bars {
    let (h, device) = (&info.hwnd, &info.device);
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
    // Over a fullscreen app (game, video, borderless window) the edge and the pointer do nothing,
    // like the Windows taskbar; a revealed bar slides out. Only a popup (opened from the keyboard,
    // so it is the foreground window and nothing is fullscreen anymore) brings it back.
    let covered = appbar::fullscreen_covers(hw);
    let edge = !covered && touches_edge(&g, cursor);
    let inside = !covered && contains(&zone, cursor);
    // A popup of this bar is open. It is the foreground window then, so this never reveals over
    // a fullscreen app by itself.
    let popup = crate::bar_has_open_popup(device);
    if inside || popup || edge {
      st.away_since = None;
    } else if st.revealed && st.away_since.is_none() {
      st.away_since = Some(now);
    }
    let want = edge || popup || (!covered && st.revealed && st.away_since.is_none_or(|t| now - t < HIDE_DELAY));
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
      st.moving_until = None;
      appbar::set_revealed(hw, false);
      bar::with_ctl(|c| c.slide(*h, true));
    }
    if !st.revealed && !st.click_through && st.click_through_at.is_some_and(|t| now >= t) {
      bar::with_ctl(|c| c.park(*h, true));
      st.click_through = true;
    }
    if st.revealed && st.moving_until.is_some_and(|t| now >= t) {
      st.moving_until = None;
      bar::with_ctl(|c| c.settle(*h));
    }
  }
  STATES.with(|s| *s.borrow_mut() = states);
}
