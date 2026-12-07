//! "Start with Windows": a `Choc` value under HKCU\...\CurrentVersion\Run with the path of this
//! exe (the same entry the web version's autostart wrote, so an update keeps it working).
//!
//! The registry is the only state: nothing goes to settings.json, so turning it off in Task
//! Manager or Settings > Apps > Startup shows up here too. Those two keep their choice in
//! Explorer\StartupApproved\Run (odd first byte = disabled); turning it on here clears that.
//!
//! The package's registry writes are not virtualized (AppxManifest.xml), so these are real keys.

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
  HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::{PCWSTR, w};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const NAME: PCWSTR = w!("Choc");

fn check(r: WIN32_ERROR) -> Result<(), String> {
  if r.is_ok() || r == ERROR_FILE_NOT_FOUND { Ok(()) } else { Err(format!("registry error {}", r.0)) }
}

/// The command line in the Run value, if there is one.
fn run_value() -> Option<String> {
  let mut buf = [0u16; 1024];
  let mut size = (buf.len() * 2) as u32;
  let r = unsafe {
    RegGetValueW(HKEY_CURRENT_USER, RUN, NAME, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
  };
  if r.is_err() {
    return None;
  }
  let len = (size as usize / 2).min(buf.len());
  Some(String::from_utf16_lossy(&buf[..len]).trim_end_matches('\0').to_string())
}

/// Task Manager or Settings turned the entry off.
fn disabled_by_user() -> bool {
  let mut buf = [0u8; 16];
  let mut size = buf.len() as u32;
  let r = unsafe {
    RegGetValueW(HKEY_CURRENT_USER, APPROVED, NAME, RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
  };
  r.is_ok() && size > 0 && is_disabled_flag(buf[0])
}

fn is_disabled_flag(b: u8) -> bool {
  b & 1 == 1
}

/// The Run command for `exe`: quoted, so a path with spaces works.
fn command_for(exe: &std::path::Path) -> String {
  format!("\"{}\"", exe.display())
}

/// The exe path in a Run command (`"C:\x\choc.exe" args` or an unquoted path).
fn exe_of(command: &str) -> &str {
  let c = command.trim();
  match c.strip_prefix('"') {
    Some(rest) => rest.split('"').next().unwrap_or(rest),
    None => c,
  }
}

/// Whether Choc starts with Windows. Any thread.
pub fn is_enabled() -> bool {
  run_value().is_some() && !disabled_by_user()
}

/// Turns starting with Windows on (for this exe) or off. Any thread.
pub fn set_enabled(on: bool) -> Result<(), String> {
  if on {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    write_run(&command_for(&exe))?;
  } else {
    check(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) })?;
  }
  check(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED, NAME) })
}

fn write_run(command: &str) -> Result<(), String> {
  let wide: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
  check(unsafe {
    RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ.0, Some(wide.as_ptr().cast()), (wide.len() * 2) as u32)
  })
}

/// Startup: if the Run entry points to an exe that is gone (Choc moved to another folder), point
/// it at this one. An entry that still works is left alone, so a dev build does not take it over.
pub fn repair() {
  let Some(cmd) = run_value() else { return };
  if std::path::Path::new(exe_of(&cmd)).is_file() {
    return;
  }
  if let Ok(exe) = std::env::current_exe()
    && let Err(e) = write_run(&command_for(&exe))
  {
    log::warn!("[autostart] repair failed: {e}");
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn exe_of_quoted_and_bare() {
    assert_eq!(exe_of("\"C:\\Program Files\\Choc\\choc.exe\" --x"), "C:\\Program Files\\Choc\\choc.exe");
    assert_eq!(exe_of("C:\\Choc\\choc.exe"), "C:\\Choc\\choc.exe");
  }

  #[test]
  fn command_is_quoted() {
    assert_eq!(command_for(std::path::Path::new("C:\\a b\\choc.exe")), "\"C:\\a b\\choc.exe\"");
  }

  #[test]
  fn approved_flags() {
    assert!(!is_disabled_flag(0x02));
    assert!(!is_disabled_flag(0x06));
    assert!(is_disabled_flag(0x03));
  }
}

#[cfg(test)]
mod live {
  /// Touches the real HKCU Run key: `cargo test -- --ignored autostart_round_trip`.
  #[test]
  #[ignore]
  fn autostart_round_trip() {
    super::set_enabled(true).unwrap();
    assert!(super::is_enabled());
    super::set_enabled(false).unwrap();
    assert!(!super::is_enabled());
  }
}
