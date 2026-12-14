//! Where the bars are: which monitors get one, on which edge, with or without auto-hide. The
//! settings are read from choc-core (`bar_edge`, `bar_all_monitors`, `bar_auto_hide`,
//! `bar_height`); `apply_layout` makes the windows match them.
//!
//! `apply_layout` runs at startup and, through `crate::apply_settings`, after every change made
//! in the settings window.
//!
//! All of it runs on the UI thread; `request_sync` is the entry for other threads.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use choc_core::settings;
use slint::Timer;

use crate::{appbar, autohide, bar};

static SYNC_PENDING: AtomicBool = AtomicBool::new(false);
static RESCALE_PENDING: AtomicBool = AtomicBool::new(false);

/// The monitors that get a bar: all of them with `barAllMonitors`, else the primary one.
fn wanted() -> Vec<appbar::Monitor> {
  let all = appbar::monitors();
  if settings::bar_all_monitors() { all } else { all.into_iter().filter(|m| m.primary).collect() }
}

/// Creates / destroys bars to match the monitors and the `barAllMonitors` setting.
pub fn sync() {
  let wanted = wanted();
  if wanted.is_empty() {
    // No monitor for a moment (display off, dock / undock, RDP switch). Dropping every bar would
    // leave no window to hear the next WM_DISPLAYCHANGE: keep them and look again shortly.
    if !SYNC_PENDING.swap(true, Ordering::SeqCst) {
      Timer::single_shot(Duration::from_secs(1), || {
        SYNC_PENDING.store(false, Ordering::SeqCst);
        sync();
      });
    }
    return;
  }
  bar::with_ctl(|c| c.sync_bars(&wanted));
}

/// Makes the windows match the settings: bars per monitor, their edge and thickness (re-registers
/// the AppBars when the edge changed), the vertical / horizontal layout, auto-hide.
pub fn apply_layout() {
  sync();
  // Pushes the edge to the bars (their layout switches) before they are docked.
  bar::with_ctl(|c| c.apply_settings());
  appbar::dock_all();
  autohide::update();
}

/// `Host::request_sync`: any thread.
pub fn request_sync() {
  let _ = slint::invoke_from_event_loop(sync);
}

/// A monitor came, went or changed (WM_DISPLAYCHANGE reaches every bar): one sync for the burst.
pub fn display_changed() {
  if !SYNC_PENDING.swap(true, Ordering::SeqCst) {
    Timer::single_shot(Duration::from_millis(250), || {
      SYNC_PENDING.store(false, Ordering::SeqCst);
      sync();
    });
  }
}

/// A bar was docked, maybe on a monitor with another DPI: size the icons again once winit has
/// told Slint the new scale.
pub fn rescale_soon() {
  if !RESCALE_PENDING.swap(true, Ordering::SeqCst) {
    Timer::single_shot(Duration::from_millis(120), || {
      RESCALE_PENDING.store(false, Ordering::SeqCst);
      bar::with_ctl(|c| c.rescale());
    });
  }
}
