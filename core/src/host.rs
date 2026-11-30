//! Calls from the core into the host app, which owns the windows. The app installs a `Host`
//! once at startup; until then every call is a harmless no-op (or the stated default).

use std::sync::OnceLock;

/// The popup menus the core can ask about or open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
  Project,
  Cast,
  Clipboard,
  PowerMenu,
}

/// What the host provides: callbacks, all callable from any thread.
pub struct Host {
  /// Is the popup of this menu on screen?
  pub menu_shown: fn(Menu) -> bool,
  /// HWND of the settings window (0 if none).
  pub settings_hwnd: fn() -> isize,
  /// Ask the appbar to re-register (explorer restarted).
  pub request_reregister: fn(),
  /// Ask the appbar to re-dock after a display change.
  pub request_redock: fn(),
  /// Ask the appbar to sync its bars with the monitors.
  pub request_sync: fn(),
  /// Ask the appbar to restore its z-order.
  pub request_zorder: fn(),
}

static HOST: OnceLock<Host> = OnceLock::new();

pub fn install(host: Host) {
  let _ = HOST.set(host);
}

pub fn menu_shown(m: Menu) -> bool {
  HOST.get().is_some_and(|h| (h.menu_shown)(m))
}

pub fn settings_hwnd() -> isize {
  HOST.get().map_or(0, |h| (h.settings_hwnd)())
}

pub fn request_reregister() {
  if let Some(h) = HOST.get() {
    (h.request_reregister)();
  }
}

pub fn request_redock() {
  if let Some(h) = HOST.get() {
    (h.request_redock)();
  }
}

pub fn request_sync() {
  if let Some(h) = HOST.get() {
    (h.request_sync)();
  }
}

pub fn request_zorder() {
  if let Some(h) = HOST.get() {
    (h.request_zorder)();
  }
}
