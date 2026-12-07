//! Auto-hide for the bars (`barAutoHide`), ported from src-tauri/src/autohide.rs. A Slint timer
//! polls the pointer every 40 ms on the UI thread (GetCursorPos only: no hooks, no raw input,
//! see the Fixed rules) and slides each bar in or out (`Bar.hidden`, a Slint animation of the
//! content). The window itself never moves: while the content slides it has a full-size window
//! region, so DWM draws no shadow or frame around the empty strip (`BarCtl::slide`); once slid
//! out it is parked (click-through and cloaked, see `BarCtl::park`), and once slid in it is
//! settled (no region, backdrop back, `BarCtl::settle`).
//!
//! A hidden bar comes back only when the pointer rests on the edge strip for the reveal delay
//! (`settings::bar_reveal_ms`), so passing over the edge on the way to a maximized window's
//! scroll bar or status bar does nothing; with a mouse button down (a drag, a selection, a
//! scroll bar) it takes `BUTTON_REVEAL` instead, which still lets a file be dragged onto the bar.
//!
//! Smart: a bar only auto-hides while a maximized window (visible, not minimized, not cloaked)
//! is on its monitor, found by one EnumWindows pass at most every 250 ms. With the desktop or
//! only non-maximized windows there it stays in, as if auto-hide were off. Over a fullscreen app
//! it is hidden and the edge does nothing.
//!
//! Auto-hide bars are not registered as AppBars (see appbar.rs), so they reserve no space.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use choc_core::hwnd;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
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
/// Width of the screen-edge strip that reveals the bar (physical px): the row the cursor stops on.
const EDGE_STRIP: i32 = 1;
/// The least time on the edge strip that reveals the bar while a mouse button is down.
const BUTTON_REVEAL: Duration = Duration::from_millis(1000);
/// Extra room around the bar the pointer may wander into without hiding it (logical px).
const SLACK: f64 = 16.0;

struct State {
  revealed: bool,
  /// Since when the pointer rests on the edge strip (while not covered by a fullscreen app).
  edge_since: Option<Instant>,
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
    State { revealed: true, edge_since: None, away_since: None, click_through_at: None, click_through: false, moving_until: None }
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
    MAXIMIZED.with(|c| *c.borrow_mut() = None);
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

/// A mouse button is down (physical state, read without hooks).
fn button_down() -> bool {
  [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|k| (unsafe { GetAsyncKeyState(k.0 as i32) } as u16) & 0x8000 != 0)
}

/// How long the pointer must rest on the edge strip before the bar comes back.
fn reveal_delay(button: bool) -> Duration {
  let d = Duration::from_millis(choc_core::settings::bar_reveal_ms() as u64);
  if button { d.max(BUTTON_REVEAL) } else { d }
}

/// How long the list of monitors with a maximized window is reused (an EnumWindows pass is too
/// much for every 40 ms tick).
const MAXIMIZED_TTL: Duration = Duration::from_millis(250);

thread_local! {
  static MAXIMIZED: RefCell<Option<(Instant, Vec<isize>)>> = const { RefCell::new(None) };
}

/// HMONITORs showing a maximized window, refreshed at most every `MAXIMIZED_TTL`.
fn maximized_monitors(now: Instant) -> Vec<isize> {
  MAXIMIZED.with(|c| {
    let mut c = c.borrow_mut();
    match &*c {
      Some((at, v)) if now.duration_since(*at) < MAXIMIZED_TTL => v.clone(),
      _ => {
        let v = choc_core::windows_list::maximized_monitors();
        *c = Some((now, v.clone()));
        v
      }
    }
  })
}

fn monitor_of(h: windows::Win32::Foundation::HWND) -> isize {
  use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
  unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) }.0 as isize
}

struct Inputs {
  /// A fullscreen app covers the monitor.
  covered: bool,
  /// A maximized window is on the monitor.
  has_max: bool,
  /// The pointer rested on the edge for the reveal delay.
  edge: bool,
  /// A popup of the bar is open.
  popup: bool,
  revealed: bool,
  /// How long the pointer has been away from the revealed bar.
  away_for: Option<Duration>,
}

/// Whether the bar should be slid in.
fn wants_revealed(i: Inputs) -> bool {
  if i.edge || i.popup {
    return true;
  }
  if i.covered {
    return false;
  }
  // Nothing maximized: the bar stays in. Otherwise it hides once the pointer has been away.
  !i.has_max || (i.revealed && i.away_for.is_none_or(|t| t < HIDE_DELAY))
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
  let delay = reveal_delay(button_down());
  let maximized = maximized_monitors(now);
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
    // The edge counts once the pointer has rested on it for the reveal delay.
    if !covered && touches_edge(&g, cursor) {
      st.edge_since.get_or_insert(now);
    } else {
      st.edge_since = None;
    }
    let edge = st.edge_since.is_some_and(|t| now - t >= delay);
    let inside = !covered && contains(&zone, cursor);
    // A popup of this bar is open. It is the foreground window then, so this never reveals over
    // a fullscreen app by itself.
    let popup = crate::bar_has_open_popup(device);
    // Smart auto-hide: with no maximized window on the bar's monitor the bar just stays in.
    let has_max = maximized.contains(&monitor_of(hw));
    if inside || popup || edge || !has_max {
      st.away_since = None;
    } else if st.revealed && st.away_since.is_none() {
      st.away_since = Some(now);
    }
    let away_for = st.away_since.map(|t| now - t);
    let want = wants_revealed(Inputs { covered, has_max, edge, popup, revealed: st.revealed, away_for });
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

#[cfg(test)]
mod tests {
  use super::*;

  fn base() -> Inputs {
    Inputs { covered: false, has_max: true, edge: false, popup: false, revealed: true, away_for: None }
  }
  const LONG: Option<Duration> = Some(Duration::from_millis(500));

  #[test]
  fn stays_in_without_maximized_window() {
    assert!(wants_revealed(Inputs { has_max: false, away_for: LONG, ..base() }));
    assert!(wants_revealed(Inputs { has_max: false, revealed: false, ..base() }));
  }

  #[test]
  fn hides_over_maximized_after_delay() {
    assert!(wants_revealed(Inputs { away_for: Some(Duration::from_millis(100)), ..base() }));
    assert!(!wants_revealed(Inputs { away_for: LONG, ..base() }));
    assert!(!wants_revealed(Inputs { revealed: false, ..base() }));
  }

  #[test]
  fn edge_and_popup_reveal() {
    assert!(wants_revealed(Inputs { edge: true, revealed: false, ..base() }));
    assert!(wants_revealed(Inputs { popup: true, revealed: false, away_for: LONG, ..base() }));
  }

  #[test]
  fn fullscreen_hides_and_ignores_the_rest() {
    assert!(!wants_revealed(Inputs { covered: true, has_max: false, ..base() }));
    assert!(!wants_revealed(Inputs { covered: true, ..base() }));
    assert!(wants_revealed(Inputs { covered: true, popup: true, ..base() }));
  }
}
