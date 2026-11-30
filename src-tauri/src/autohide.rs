//! Auto-hide for the bars (`barAutoHide`). A light thread polls the mouse position every 40 ms
//! (GetCursorPos only: no hooks, no raw input, see keyhook.rs) and tells each bar window to
//! slide in or out with the `bar-reveal` event. The window itself never moves: while slid out
//! it is made click-through (WS_EX_TRANSPARENT | WS_EX_LAYERED, as tao does for
//! `set_ignore_cursor_events`) once the CSS slide-out had time to finish.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use tauri::Emitter;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
  GWL_EXSTYLE, GetCursorPos, GetWindowLongPtrW, SetWindowLongPtrW, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

use crate::settings::{EDGE_BOTTOM, EDGE_LEFT, EDGE_RIGHT};

const TICK: Duration = Duration::from_millis(40);
/// How long the pointer may be away from a revealed bar before it slides out.
const HIDE_DELAY: Duration = Duration::from_millis(400);
/// Time given to the CSS slide-out before the window becomes click-through.
const CLICK_THROUGH_DELAY: Duration = Duration::from_millis(250);
/// Width of the screen-edge strip that reveals the bar (physical px).
const EDGE_STRIP: i32 = 2;
/// Extra room around the bar the pointer may wander into without hiding it (logical px).
const SLACK: f64 = 16.0;

/// Bars that must be told their state at a given time (page loaded, settings changed).
static PENDING: LazyLock<Mutex<Vec<(String, Instant)>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// Sends a bar its current state now and again a little later (the page's listener may not be
/// registered yet when it finishes loading). Any thread.
pub fn announce(label: &str) {
  let now = Instant::now();
  let mut p = PENDING.lock().unwrap();
  p.push((label.to_string(), now));
  p.push((label.to_string(), now + Duration::from_millis(700)));
}

/// `announce` for every bar.
pub fn announce_all() {
  for (label, _) in crate::appbar::list() {
    announce(&label);
  }
}

struct State {
  revealed: bool,
  /// When the pointer left the bar (while revealed).
  away_since: Option<Instant>,
  /// When to make the window click-through (while slid out).
  click_through_at: Option<Instant>,
  click_through: bool,
}

pub fn start() {
  let spawned = std::thread::Builder::new().name("choc-autohide".into()).spawn(run);
  if let Err(e) = spawned {
    log::warn!("autohide thread failed to start: {e}");
  }
}

fn set_click_through(h: isize, on: bool) {
  let h = crate::hwnd(h);
  let bits = (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize;
  unsafe {
    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
    let new = if on { ex | bits } else { ex & !bits };
    if new != ex {
      SetWindowLongPtrW(h, GWL_EXSTYLE, new);
    }
  }
}

fn emit(label: &str, revealed: bool) {
  if let Some(app) = crate::app() {
    let _ = app.emit_to(label, "bar-reveal", revealed);
  }
}

fn contains(r: &RECT, p: POINT) -> bool {
  p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

/// The pointer is in the strip along the bar's screen edge (and within the bar's extent).
fn touches_edge(g: &crate::appbar::BarGeom, p: POINT) -> bool {
  let (m, b) = (g.monitor, g.bar);
  match g.edge {
    EDGE_BOTTOM => p.y >= m.bottom - EDGE_STRIP && p.y < m.bottom && p.x >= b.left && p.x < b.right,
    EDGE_LEFT => p.x >= m.left && p.x < m.left + EDGE_STRIP && p.y >= b.top && p.y < b.bottom,
    EDGE_RIGHT => p.x >= m.right - EDGE_STRIP && p.x < m.right && p.y >= b.top && p.y < b.bottom,
    _ => p.y >= m.top && p.y < m.top + EDGE_STRIP && p.x >= b.left && p.x < b.right,
  }
}

fn run() {
  let mut states: HashMap<String, State> = HashMap::new();
  loop {
    std::thread::sleep(TICK);
    let bars = crate::appbar::list();
    states.retain(|label, _| bars.iter().any(|(l, _)| l == label));
    let now = Instant::now();
    let announced: Vec<String> = {
      let mut p = PENDING.lock().unwrap();
      let (due, later): (Vec<_>, Vec<_>) = p.drain(..).partition(|(_, t)| *t <= now);
      *p = later;
      due.into_iter().map(|(l, _)| l).collect()
    };
    let autohide = crate::settings::bar_auto_hide();

    if !autohide {
      for (label, h) in &bars {
        let st = states.entry(label.clone()).or_insert(State {
          revealed: true,
          away_since: None,
          click_through_at: None,
          click_through: false,
        });
        let was_hidden = !st.revealed || st.click_through;
        if was_hidden {
          set_click_through(*h, false);
          *st = State { revealed: true, away_since: None, click_through_at: None, click_through: false };
          crate::appbar::set_revealed(label, true);
        }
        if was_hidden || announced.contains(label) {
          emit(label, true);
        }
      }
      continue;
    }

    let mut cursor = POINT::default();
    if unsafe { GetCursorPos(&mut cursor) }.is_err() {
      // Secure desktop or similar: keep the current states.
      continue;
    }
    for (label, h) in &bars {
      let Some(g) = crate::appbar::geom(label) else { continue };
      // A bar seen for the first time starts revealed and slides out once the pointer is away.
      let st = states.entry(label.clone()).or_insert(State {
        revealed: true,
        away_since: None,
        click_through_at: None,
        click_through: false,
      });
      let slack = (SLACK * g.scale).round() as i32;
      let zone = RECT {
        left: g.bar.left - slack,
        top: g.bar.top - slack,
        right: g.bar.right + slack,
        bottom: g.bar.bottom + slack,
      };
      let edge = touches_edge(&g, cursor);
      let inside = contains(&zone, cursor);
      // A popup of this bar is open (its button, a Win+key shortcut on this monitor). It is the
      // foreground window then, so this never reveals over a fullscreen app by itself.
      let popup = crate::popups::bar_has_open_popup(label);
      if inside || popup || edge {
        st.away_since = None;
      } else if st.revealed && st.away_since.is_none() {
        st.away_since = Some(now);
      }
      let want = edge || popup || (st.revealed && st.away_since.is_none_or(|t| now - t < HIDE_DELAY));
      if want && !st.revealed {
        set_click_through(*h, false);
        st.revealed = true;
        st.click_through = false;
        st.click_through_at = None;
        crate::appbar::set_revealed(label, true);
        emit(label, true);
      } else if !want && st.revealed {
        st.revealed = false;
        st.away_since = None;
        st.click_through_at = Some(now + CLICK_THROUGH_DELAY);
        crate::appbar::set_revealed(label, false);
        emit(label, false);
      } else if announced.contains(label) {
        emit(label, st.revealed);
      }
      if !st.revealed && !st.click_through && st.click_through_at.is_some_and(|t| now >= t) {
        set_click_through(*h, true);
        st.click_through = true;
      }
    }
  }
}
