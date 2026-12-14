//! Windows' "Animation effects" setting (Settings > Accessibility > Visual effects), read with
//! `SPI_GETCLIENTAREAANIMATION`. Off: every Slint duration is 0 (`Theme.motion`, written to each
//! window by `theme::apply_colors!`) and the popups hide at once instead of after their exit.
//!
//! Read at startup and again when a bar receives `WM_SETTINGCHANGE` (broadcast to every
//! top-level window when the user flips the switch); a change re-applies the tokens to every
//! window (`crate::apply_motion`).

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::UI::WindowsAndMessaging::{
  SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Whether the UI animates (the cached setting).
pub fn enabled() -> bool {
  ENABLED.load(Ordering::Relaxed)
}

/// Reads the setting now; on by default when it can't be read (what Windows does).
fn read() -> bool {
  let mut on = windows::core::BOOL(1);
  let ok = unsafe {
    SystemParametersInfoW(
      SPI_GETCLIENTAREAANIMATION,
      0,
      Some(&mut on as *mut windows::core::BOOL as *mut _),
      SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    )
  }
  .is_ok();
  !ok || on.as_bool()
}

/// Caches the setting. Call once at startup, before the theme is applied.
pub fn init() {
  ENABLED.store(read(), Ordering::Relaxed);
}

/// Reads the setting again (a `WM_SETTINGCHANGE`); true when it changed.
pub fn refresh() -> bool {
  let on = read();
  ENABLED.swap(on, Ordering::Relaxed) != on
}
