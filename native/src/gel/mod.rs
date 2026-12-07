//! Gel material: what is behind each Choc window, captured (capture.rs, a GDI copy of the screen on
//! a worker thread), bent, blurred and saturated (filter.rs, a CPU port of the web's SVG filter)
//! at 1/2 (bars) or 1/3 (popups, settings) resolution, and shown stretched under the window's
//! content as its `gel-backdrop` image. The tint stays a Slint layer on top.
//!
//! While gel is on, Choc windows are excluded from capture (`WDA_EXCLUDEFROMCAPTURE`), so the
//! screen copy sees the desktop under them. The affinity is changed only on visible windows
//! (on a hidden one DWM keeps drawing its last frame as a ghost): hidden popups and the hidden
//! settings window are synced right before they are shown (`sync_affinity`).
//!
//! UI-thread API: `set_material` (first thing in `crate::apply_settings`), `apply` (once the
//! windows exist), `update_targets` (a gel window was created or removed), `stop` (quit).
//!
//! Recording mode (`set_recording`, not saved): Choc's windows show in recordings and
//! screenshots. Excluded from capture they are invisible to every recorder, and visible to it the
//! capture would copy them into their own glass. So the capture thread first takes one snapshot of
//! the whole desktop while they are still excluded, the windows become capturable only once it
//! has (`snapshot_ready`), and the gel is then filtered from that still snapshot: the glass stays
//! on the desktop as it was, which a clean wallpaper makes indistinguishable. Leaving it reverses
//! the order: excluded first, then the snapshot is dropped.

mod capture;
mod filter;
mod noise;
mod region;

use std::sync::atomic::{AtomicBool, Ordering};

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use windows::Win32::Foundation::HWND;

pub use filter::Params;

/// Bars get more frames and a finer buffer than popups and the settings window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
  Bar,
  Panel,
}

#[derive(Clone, Copy, Debug)]
pub struct Target {
  pub hwnd: isize,
  pub kind: Kind,
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Recording mode is on (the user's toggle).
static RECORDING: AtomicBool = AtomicBool::new(false);
/// Choc's windows may show in captures: recording mode is on and, with gel, the snapshot exists.
static CAPTURABLE: AtomicBool = AtomicBool::new(false);

/// Whether the material is gel.
pub fn active() -> bool {
  ACTIVE.load(Ordering::SeqCst)
}

/// Whether recording mode is on.
pub fn recording() -> bool {
  RECORDING.load(Ordering::SeqCst)
}

/// Records the material and the gel sliders (live: the next frame uses them). Call before the
/// material is applied to the windows, which reads `active` for the capture affinity.
pub fn set_material(material: &str, refraction: f64, blur: f64) {
  let gel = material == "gel";
  let was = ACTIVE.swap(gel, Ordering::SeqCst);
  if gel != was && recording() {
    // Into gel: excluded again until the capture has its snapshot. Out of it: nothing to copy.
    CAPTURABLE.store(!gel, Ordering::SeqCst);
    capture::set_snapshot(gel);
  }
  capture::set_params(Params { refraction: refraction as f32, blur: blur as f32 });
}

/// Turns recording mode on or off (see the module docs). UI thread.
pub fn set_recording(on: bool) {
  if RECORDING.swap(on, Ordering::SeqCst) == on {
    return;
  }
  if on && active() {
    // The windows become capturable in `snapshot_ready`, once the snapshot is taken.
    capture::set_snapshot(true);
    capture::wake();
    return;
  }
  CAPTURABLE.store(on, Ordering::SeqCst);
  sync_shown();
  capture::set_snapshot(false);
  capture::wake();
}

/// The capture thread has its snapshot: the windows may show in captures now. UI thread.
fn snapshot_ready() {
  if recording() && active() && !CAPTURABLE.swap(true, Ordering::SeqCst) {
    sync_shown();
  }
}

/// Syncs the affinity of every shown Choc window (a hidden or slid-out one syncs right before it
/// shows: popups, the settings window and `BarCtl::park`).
fn sync_shown() {
  use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
  let mut list = Vec::new();
  crate::bar::with_ctl(|c| list.extend(c.shown_hwnds()));
  list.extend(crate::popups::hwnds());
  list.push(crate::settings_view::hwnd());
  for h in list.into_iter().filter(|&h| h != 0) {
    let hw = HWND(h as *mut _);
    if unsafe { IsWindowVisible(hw) }.as_bool() {
      sync_affinity(hw);
    }
  }
}

/// Starts or stops the capture for the current material. UI thread, windows created.
pub fn apply() {
  if active() {
    capture::start(collect_targets());
  } else {
    capture::stop();
    clear_all();
  }
}

/// Re-reads the gel windows (a bar or the settings window was created or removed).
pub fn update_targets() {
  if active() {
    capture::set_targets(collect_targets());
  }
}

/// A gel window was just shown: capture it now rather than at the capture loop's next tick.
pub fn wake() {
  if active() {
    capture::wake();
  }
}

/// Stops the capture (quit).
pub fn stop() {
  capture::stop();
}

/// Sets a window's capture affinity for the current material. Call on visible windows, or on a
/// hidden one right before showing it.
pub fn sync_affinity(h: HWND) {
  use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE};
  if h.is_invalid() {
    return;
  }
  let affinity = if active() && !CAPTURABLE.load(Ordering::SeqCst) { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
  // WDA_EXCLUDEFROMCAPTURE needs Windows 10 2004+; without it the gel shows Choc itself.
  if let Err(e) = unsafe { SetWindowDisplayAffinity(h, affinity) } {
    log::warn!("[gel] SetWindowDisplayAffinity failed: {e}");
  }
}

fn collect_targets() -> Vec<Target> {
  let mut list = Vec::new();
  crate::bar::with_ctl(|c| list.extend(c.hwnds().into_iter().map(|hwnd| Target { hwnd, kind: Kind::Bar })));
  list.extend(crate::popups::hwnds().into_iter().map(|hwnd| Target { hwnd, kind: Kind::Panel }));
  let s = crate::settings_view::hwnd();
  if s != 0 {
    list.push(Target { hwnd: s, kind: Kind::Panel });
  }
  list
}

/// A filtered frame for `hwnd` (UI thread, from the capture thread).
fn deliver(hwnd: isize, buf: SharedPixelBuffer<Rgba8Pixel>) {
  if active() {
    set_image(hwnd, &Image::from_rgba8(buf));
  }
}

fn set_image(hwnd: isize, img: &Image) {
  if crate::popups::set_gel(hwnd, img) {
    return;
  }
  let mut done = false;
  crate::bar::with_ctl(|c| done = c.set_gel(hwnd, img));
  if !done {
    crate::settings_view::set_gel(hwnd, img);
  }
}

/// Drops every window's gel image (material switched away).
fn clear_all() {
  let none = Image::default();
  crate::popups::clear_gel(&none);
  crate::bar::with_ctl(|c| c.clear_gel(&none));
  crate::settings_view::clear_gel(&none);
}
