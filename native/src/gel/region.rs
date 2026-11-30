//! Pure geometry of the capture: a window's client rect (desktop px) to a crop of its output's
//! duplicated image, the downscaled buffer size, and how many buffer px one CSS px is.

/// A rectangle in physical pixels (desktop or output coordinates).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
  pub left: i32,
  pub top: i32,
  pub right: i32,
  pub bottom: i32,
}

impl Rect {
  pub fn width(&self) -> i32 {
    self.right - self.left
  }
  pub fn height(&self) -> i32 {
    self.bottom - self.top
  }
  pub fn intersects(&self, o: &Rect) -> bool {
    self.left < o.right && o.left < self.right && self.top < o.bottom && o.top < self.bottom
  }
}

impl From<windows::Win32::Foundation::RECT> for Rect {
  fn from(r: windows::Win32::Foundation::RECT) -> Self {
    Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
  }
}

/// `r` (desktop px) relative to an output whose top-left is `origin` (desktop px).
pub fn to_local(r: &Rect, origin: (i32, i32)) -> Rect {
  Rect { left: r.left - origin.0, top: r.top - origin.1, right: r.right - origin.0, bottom: r.bottom - origin.1 }
}

/// `r` (output px) clamped to an output of `w` x `h`; None when nothing of it is on the output.
pub fn crop(r: &Rect, w: u32, h: u32) -> Option<Rect> {
  let c = Rect {
    left: r.left.clamp(0, w as i32),
    top: r.top.clamp(0, h as i32),
    right: r.right.clamp(0, w as i32),
    bottom: r.bottom.clamp(0, h as i32),
  };
  (c.right > c.left && c.bottom > c.top).then_some(c)
}

/// Size of a `w` x `h` crop box-downscaled by `n` (a partial last block still makes a pixel).
pub fn downscaled(w: u32, h: u32, n: u32) -> (u32, u32) {
  let n = n.max(1);
  (w.div_ceil(n).max(1), h.div_ceil(n).max(1))
}

/// Buffer px per CSS (logical) px: the web filter's parameters are in CSS px, the buffer is the
/// physical capture divided by `n`.
pub fn px_per_css(scale: f64, n: u32) -> f32 {
  (scale.max(0.1) / n.max(1) as f64) as f32
}

#[cfg(test)]
mod tests {
  use super::*;

  fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect { left, top, right, bottom }
  }

  #[test]
  fn bar_on_primary_and_secondary_monitors() {
    // Primary 1920x1080 at (0, 0), 100 %: a 40 px top bar.
    let bar = r(0, 0, 1920, 40);
    let local = to_local(&bar, (0, 0));
    assert_eq!(crop(&local, 1920, 1080), Some(bar));
    assert_eq!(downscaled(1920, 40, 2), (960, 20));
    assert_eq!(px_per_css(1.0, 2), 0.5);

    // Secondary 2560x1440 to the left at (-2560, -200), 150 %: a 60 px (40 logical) bar.
    let bar = r(-2560, -200, 0, -140);
    let local = to_local(&bar, (-2560, -200));
    assert_eq!(local, r(0, 0, 2560, 60));
    assert_eq!(crop(&local, 2560, 1440), Some(local));
    assert_eq!(downscaled(2560, 60, 2), (1280, 30));
    assert_eq!(px_per_css(1.5, 2), 0.75);
  }

  #[test]
  fn popup_on_a_high_dpi_monitor_to_the_right() {
    // 3840x2160 at (1920, 0), 200 %: a 380x600 logical flyout = 760x1200 physical.
    let pop = r(1920 + 3000, 900, 1920 + 3760, 2100);
    let local = to_local(&pop, (1920, 0));
    assert_eq!(local, r(3000, 900, 3760, 2100));
    let c = crop(&local, 3840, 2160).unwrap();
    assert_eq!((c.width(), c.height()), (760, 1200));
    assert_eq!(downscaled(760, 1200, 3), (254, 400));
    assert!((px_per_css(2.0, 3) - 0.6667).abs() < 1e-3);
  }

  #[test]
  fn crop_clamps_and_rejects() {
    // Hanging off the right and bottom edges.
    assert_eq!(crop(&r(1800, 1000, 2000, 1100), 1920, 1080), Some(r(1800, 1000, 1920, 1080)));
    // Off the top-left.
    assert_eq!(crop(&r(-50, -10, 100, 30), 1920, 1080), Some(r(0, 0, 100, 30)));
    // Entirely on another output.
    assert_eq!(crop(&r(1920, 0, 2200, 40), 1920, 1080), None);
    assert_eq!(crop(&r(-300, 0, -1, 40), 1920, 1080), None);
    // Empty.
    assert_eq!(crop(&r(10, 10, 10, 50), 1920, 1080), None);
  }

  #[test]
  fn downscale_rounds_up_and_never_zero() {
    assert_eq!(downscaled(7, 5, 3), (3, 2));
    assert_eq!(downscaled(1, 1, 3), (1, 1));
    assert_eq!(downscaled(9, 9, 0), (9, 9));
  }

  #[test]
  fn intersection() {
    assert!(r(0, 0, 10, 10).intersects(&r(9, 9, 20, 20)));
    assert!(!r(0, 0, 10, 10).intersects(&r(10, 0, 20, 10)));
  }
}
