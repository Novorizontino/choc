//! Renders GearIcon offscreen with the software renderer (the one Choc ships) and checks that the
//! hover spin really moves pixels, and that on leave it comes to rest on a tooth position (which
//! looks the same as the start: the gear has 8 teeth, 45 deg apart).
//!
//! Why this exists: the software renderer ignores `transform-rotation` (its `rotate` is a TODO in
//! Slint 1.19), so a gear rotated that way never turned on screen.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use slint::ComponentHandle;
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};

// No `#[edition]`, like build.rs's `slint_build::compile`: the probe gets the same language
// behaviour as the app. That makes slint! emit a deprecation warning, silenced here only.
#[allow(deprecated)]
mod probe {
  slint::slint! {
    import { GearIcon } from "ui/widgets/icons.slint";
    export component GearProbe inherits Window {
      in property <bool> spin;
      width: 40px;
      height: 40px;
      background: black;
      GearIcon { size: 40px; ink: white; spinning: root.spin; }
    }
  }
}
use probe::GearProbe;

const SIZE: u32 = 40;

struct TestPlatform {
  window: Rc<MinimalSoftwareWindow>,
  now: Rc<Cell<Duration>>,
}

impl Platform for TestPlatform {
  fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
    Ok(self.window.clone())
  }
  fn duration_since_start(&self) -> Duration {
    self.now.get()
  }
}

fn render(window: &MinimalSoftwareWindow) -> Vec<PremultipliedRgbaColor> {
  let mut buf = vec![PremultipliedRgbaColor::default(); (SIZE * SIZE) as usize];
  window.request_redraw();
  window.draw_if_needed(|r| {
    r.render(&mut buf, SIZE as usize);
  });
  buf
}

/// Sum of absolute differences of the red channel (the gear is white on black).
fn diff(a: &[PremultipliedRgbaColor], b: &[PremultipliedRgbaColor]) -> u32 {
  a.iter().zip(b).map(|(x, y)| (x.red as i32 - y.red as i32).unsigned_abs()).sum()
}

#[test]
fn gear_spins_on_hover_and_rests_on_a_tooth() {
  let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
  window.set_size(slint::PhysicalSize::new(SIZE, SIZE));
  let now = Rc::new(Cell::new(Duration::ZERO));
  slint::platform::set_platform(Box::new(TestPlatform { window: window.clone(), now: now.clone() })).unwrap();

  let advance = |ms: u64| {
    for _ in 0..ms / 4 {
      now.set(now.get() + Duration::from_millis(4));
      slint::platform::update_timers_and_animations();
    }
  };

  let probe = GearProbe::new().unwrap();
  probe.show().unwrap();
  let rest = render(&window);
  let ink: u32 = rest.iter().map(|p| p.red as u32).sum();
  assert!(ink > 0, "the gear is drawn");

  // Hover: 4 ticks of 16 ms at 5.5 deg = 22 deg, about half a tooth (the most visible offset).
  probe.set_spin(true);
  advance(4 * 16 + 4);
  let turned = render(&window);
  let moved = diff(&rest, &turned);
  assert!(moved > ink / 4, "pixels move while hovered (diff {moved}, ink {ink})");

  // Leave: eases on to the next multiple of 45 deg, which looks like the start.
  probe.set_spin(false);
  advance(1000);
  let settled = render(&window);
  let left = diff(&rest, &settled);
  assert!(left * 10 < moved, "comes to rest on a tooth position (diff {left} vs {moved})");
}
