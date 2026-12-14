//! Live window thumbnails drawn by DWM into a Choc popup (the window previews panel and the strip
//! on top of an app's right-click menu).
//!
//! `DwmRegisterThumbnail(dest, src)` asks the compositor to draw a live, scaled copy of `src`
//! inside `dest`: no bitmap passes through our process (it costs DWM some video memory, us
//! nothing) and it is not scaled by the software renderer. It sits above everything Slint paints
//! in `dest`, so the Slint layout leaves empty slots where they go and draws the titles, the
//! close buttons and the hover highlight around them.
//!
//! The thumbnails can't follow Slint's opacity nor its slide, so a `Thumbs` set stays invisible
//! while the panel enters and fades in on its own in a few DWM opacity steps once the panel is in
//! place (`fade_in`); at the start of the exit it hides at once (`clear`). The fade timer runs
//! only during those ~150 ms.
//!
//! A minimized window has no up-to-date picture (DWM keeps the last one or nothing): its slot
//! shows a fallback card drawn by Slint (app icon and title) and no thumbnail is registered.
//! UI thread only.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use slint::{Timer, TimerMode};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
  DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
  DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
  DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsIconic, IsWindow};

/// One fade step.
const FADE_EVERY: Duration = Duration::from_millis(20);
/// Steps of the fade in (6 x 20 ms = 120 ms).
const FADE_STEPS: u32 = 6;

/// A rectangle in physical px of the destination window's client area: x, y, width, height.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
  pub x: i32,
  pub y: i32,
  pub w: i32,
  pub h: i32,
}

impl Rect {
  /// `(x, y, w, h)` logical px scaled to physical px at `scale`.
  pub fn from_logical(x: f32, y: f32, w: f32, h: f32, scale: f32) -> Rect {
    let r = |v: f32| (v * scale).round() as i32;
    Rect { x: r(x), y: r(y), w: r(w), h: r(h) }
  }
}

// --- Pure math -------------------------------------------------------------------------------------

/// Where a source of `src` px (width, height) goes inside `slot`: as large as fits with its
/// aspect ratio kept, never enlarged past 1:1, centred. An unknown size fills the slot.
pub fn fit(src: (i32, i32), slot: Rect) -> Rect {
  let (sw, sh) = src;
  if sw <= 0 || sh <= 0 || slot.w <= 0 || slot.h <= 0 {
    return slot;
  }
  let k = (slot.w as f64 / sw as f64).min(slot.h as f64 / sh as f64).min(1.0);
  let w = ((sw as f64 * k).round() as i32).clamp(1, slot.w);
  let h = ((sh as f64 * k).round() as i32).clamp(1, slot.h);
  Rect { x: slot.x + (slot.w - w) / 2, y: slot.y + (slot.h - h) / 2, w, h }
}

/// The DWM opacity at fade tick `tick` (0 is the first tick after the start): nothing during
/// `wait` ticks (the panel's own enter), then up to opaque in `steps` steps.
pub fn fade_opacity(tick: u32, wait: u32, steps: u32) -> u8 {
  if tick < wait {
    return 0;
  }
  let k = (tick - wait + 1).min(steps.max(1)) as f32 / steps.max(1) as f32;
  (k * 255.0).round() as u8
}

/// The visible part of a window inside its window rect: the extended frame bounds (without the
/// invisible resize borders of Windows 10/11), relative to the window rect's top-left. None when
/// either can't be read or they don't nest.
pub fn visible_part(window: RECT, frame: RECT) -> Option<RECT> {
  let r = RECT {
    left: frame.left - window.left,
    top: frame.top - window.top,
    right: frame.right - window.left,
    bottom: frame.bottom - window.top,
  };
  let (w, h) = (window.right - window.left, window.bottom - window.top);
  (r.left >= 0 && r.top >= 0 && r.right <= w && r.bottom <= h && r.right > r.left && r.bottom > r.top).then_some(r)
}

// --- Window facts ----------------------------------------------------------------------------------

/// Whether `hwnd` is minimized (no live thumbnail: the fallback card shows instead).
pub fn is_minimized(hwnd: isize) -> bool {
  unsafe { IsIconic(HWND(hwnd as *mut _)).as_bool() }
}

/// Whether `hwnd` still is a window.
pub fn exists(hwnd: isize) -> bool {
  unsafe { IsWindow(Some(HWND(hwnd as *mut _))).as_bool() }
}

/// The title of `hwnd` (empty when it has none).
pub fn title(hwnd: isize) -> String {
  let h = HWND(hwnd as *mut _);
  let n = unsafe { GetWindowTextLengthW(h) };
  if n <= 0 {
    return String::new();
  }
  let mut buf = vec![0u16; n as usize + 1];
  let got = unsafe { GetWindowTextW(h, &mut buf) };
  String::from_utf16_lossy(&buf[..got.max(0) as usize])
}

/// The visible part of `hwnd` in its thumbnail's source coordinates (see `visible_part`).
fn source_crop(hwnd: isize, src_size: (i32, i32)) -> Option<RECT> {
  let h = HWND(hwnd as *mut _);
  let mut window = RECT::default();
  let mut frame = RECT::default();
  unsafe {
    GetWindowRect(h, &mut window).ok()?;
    DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut frame as *mut RECT as *mut _, size_of::<RECT>() as u32)
      .ok()?;
  }
  // A DPI-virtualized window: its thumbnail isn't in window-rect pixels, don't crop.
  if (window.right - window.left, window.bottom - window.top) != src_size {
    return None;
  }
  visible_part(window, frame)
}

// --- A set of thumbnails ---------------------------------------------------------------------------

struct Thumb {
  src: isize,
  id: isize,
  slot: Rect,
}

/// The thumbnails one popup shows. Create with `Thumbs::new` and keep the `Rc`.
pub struct Thumbs {
  dest: Cell<isize>,
  items: RefCell<Vec<Thumb>>,
  opacity: Cell<u8>,
  tick: Cell<u32>,
  wait: Cell<u32>,
  fade: Timer,
  me: RefCell<Weak<Thumbs>>,
}

impl Thumbs {
  pub fn new() -> Rc<Thumbs> {
    let t = Rc::new(Thumbs {
      dest: Cell::new(0),
      items: RefCell::new(Vec::new()),
      opacity: Cell::new(0),
      tick: Cell::new(0),
      wait: Cell::new(0),
      fade: Timer::default(),
      me: RefCell::new(Weak::new()),
    });
    *t.me.borrow_mut() = Rc::downgrade(&t);
    t
  }

  /// Shows a thumbnail of each `(source window, slot)` in `dest` (slots in physical px of its
  /// client area): registers the new sources, unregisters the ones no longer listed, moves the
  /// rest. They keep the set's current opacity (invisible until `fade_in` on a fresh set).
  pub fn set(&self, dest: isize, slots: &[(isize, Rect)]) {
    if dest != self.dest.get() {
      self.clear();
      self.dest.set(dest);
    }
    if dest == 0 {
      return;
    }
    let mut items = self.items.borrow_mut();
    items.retain(|t| {
      let keep = slots.iter().any(|(s, _)| *s == t.src);
      if !keep {
        unregister(t.id);
      }
      keep
    });
    for &(src, slot) in slots {
      match items.iter_mut().find(|t| t.src == src) {
        Some(t) => {
          if t.slot != slot {
            t.slot = slot;
            update(t, self.opacity.get());
          }
        }
        None => {
          let Ok(id) = (unsafe { DwmRegisterThumbnail(HWND(dest as *mut _), HWND(src as *mut _)) }) else {
            log::debug!("[thumbs] DwmRegisterThumbnail failed for a window");
            continue;
          };
          let t = Thumb { src, id, slot };
          update(&t, self.opacity.get());
          items.push(t);
        }
      }
    }
  }

  /// Drops the thumbnail of `src` at once (its window is closing).
  pub fn remove(&self, src: isize) {
    self.items.borrow_mut().retain(|t| {
      if t.src == src {
        unregister(t.id);
      }
      t.src != src
    });
  }

  /// Hides every thumbnail now (they come back with `fade_in`), without unregistering them.
  pub fn hide(&self) {
    self.fade.stop();
    self.apply_opacity(0);
  }

  /// Fades the thumbnails in: invisible for `wait` (the panel's own enter), then opaque in
  /// ~120 ms. Without animations (`motion` off) they show at once.
  pub fn fade_in(&self, wait: Duration) {
    if !crate::motion::enabled() {
      self.fade.stop();
      self.apply_opacity(255);
      return;
    }
    self.apply_opacity(0);
    self.tick.set(0);
    self.wait.set(wait.as_millis().div_ceil(FADE_EVERY.as_millis()) as u32);
    let me = self.me.borrow().clone();
    self.fade.start(TimerMode::Repeated, FADE_EVERY, move || {
      let Some(t) = me.upgrade() else { return };
      let tick = t.tick.get();
      t.tick.set(tick + 1);
      let o = fade_opacity(tick, t.wait.get(), FADE_STEPS);
      if o != t.opacity.get() {
        t.apply_opacity(o);
      }
      if o == 255 {
        t.fade.stop();
      }
    });
  }

  /// Unregisters everything (the popup closed or the slots went away).
  pub fn clear(&self) {
    self.fade.stop();
    self.opacity.set(0);
    for t in self.items.borrow_mut().drain(..) {
      unregister(t.id);
    }
  }

  fn apply_opacity(&self, o: u8) {
    self.opacity.set(o);
    for t in self.items.borrow().iter() {
      update(t, o);
    }
  }
}

impl Drop for Thumbs {
  fn drop(&mut self) {
    for t in self.items.borrow_mut().drain(..) {
      unregister(t.id);
    }
  }
}

fn unregister(id: isize) {
  let _ = unsafe { DwmUnregisterThumbnail(id) };
}

/// Places thumbnail `t` in its slot (aspect kept, the invisible borders cropped) at `opacity`.
fn update(t: &Thumb, opacity: u8) {
  let size = unsafe { DwmQueryThumbnailSourceSize(t.id) }.map(|s| (s.cx, s.cy)).unwrap_or((0, 0));
  let crop = source_crop(t.src, size);
  let shown = crop.map_or(size, |c| (c.right - c.left, c.bottom - c.top));
  let r = fit(shown, t.slot);
  let mut flags = DWM_TNP_RECTDESTINATION | DWM_TNP_OPACITY | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY;
  if crop.is_some() {
    flags |= DWM_TNP_RECTSOURCE;
  }
  let props = DWM_THUMBNAIL_PROPERTIES {
    dwFlags: flags,
    rcDestination: RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h },
    rcSource: crop.unwrap_or_default(),
    opacity,
    fVisible: (opacity > 0).into(),
    fSourceClientAreaOnly: false.into(),
  };
  if let Err(e) = unsafe { DwmUpdateThumbnailProperties(t.id, &props) } {
    log::debug!("[thumbs] DwmUpdateThumbnailProperties failed: {e}");
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const SLOT: Rect = Rect { x: 10, y: 20, w: 200, h: 120 };

  #[test]
  fn a_wide_window_fills_the_width_centred_vertically() {
    let r = fit((1920, 1080), SLOT);
    assert_eq!((r.w, r.h), (200, 113));
    assert_eq!((r.x, r.y), (10, 20 + (120 - 113) / 2));
  }

  #[test]
  fn a_tall_window_fills_the_height_centred_horizontally() {
    let r = fit((600, 1200), SLOT);
    assert_eq!((r.w, r.h), (60, 120));
    assert_eq!((r.x, r.y), (10 + 70, 20));
  }

  #[test]
  fn a_small_window_is_never_enlarged() {
    let r = fit((100, 50), SLOT);
    assert_eq!((r.w, r.h), (100, 50));
    assert_eq!((r.x, r.y), (60, 55));
  }

  #[test]
  fn an_unknown_size_fills_the_slot() {
    assert_eq!(fit((0, 0), SLOT), SLOT);
    assert_eq!(fit((-5, 10), SLOT), SLOT);
  }

  #[test]
  fn logical_rects_scale_to_physical() {
    assert_eq!(Rect::from_logical(10.0, 5.0, 200.0, 120.0, 1.5), Rect { x: 15, y: 8, w: 300, h: 180 });
  }

  #[test]
  fn the_fade_waits_then_rises_to_opaque() {
    assert_eq!(fade_opacity(0, 2, 6), 0);
    assert_eq!(fade_opacity(1, 2, 6), 0);
    assert!(fade_opacity(2, 2, 6) > 0);
    assert!(fade_opacity(3, 2, 6) > fade_opacity(2, 2, 6));
    assert_eq!(fade_opacity(7, 2, 6), 255);
    assert_eq!(fade_opacity(100, 2, 6), 255);
    assert_eq!(fade_opacity(0, 0, 0), 255);
  }

  #[test]
  fn the_invisible_borders_are_cropped() {
    let window = RECT { left: 100, top: 50, right: 916, bottom: 659 };
    let frame = RECT { left: 107, top: 50, right: 909, bottom: 652 };
    assert_eq!(visible_part(window, frame), Some(RECT { left: 7, top: 0, right: 809, bottom: 602 }));
    // A frame that doesn't nest in the window rect is not trusted.
    let bad = RECT { left: 90, top: 50, right: 909, bottom: 652 };
    assert_eq!(visible_part(window, bad), None);
  }
}
