//! "Não perturbe" (Windows 11 Do Not Disturb, formerly Focus assist / quiet hours).
//!
//! There is no public API. Settings itself goes through the undocumented QuietHoursSettings COM
//! class: its user-selected profile is Unrestricted when Do Not Disturb is off, PriorityOnly (or
//! AlarmsOnly) when it is on. Writing the WNF state WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED
//! does not work: Settings and the toast system ignore it.

use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::core::{GUID, PCWSTR, PWSTR};

use crate::winrt::mta;

const CLSID_QUIET_HOURS_SETTINGS: GUID = GUID::from_u128(0xf53321fa_34f8_4b7f_b9a3_361877cb94cf);
const OFF: &str = "Microsoft.QuietHoursProfile.Unrestricted";
const ON: &str = "Microsoft.QuietHoursProfile.PriorityOnly";

#[allow(non_snake_case)]
mod com {
  use windows::core::{HRESULT, IUnknown, IUnknown_Vtbl, PCWSTR, PWSTR, interface};

  /// Undocumented. Only the first two slots are used; nothing after them is called.
  #[interface("6bff4732-81ec-4ffb-ae67-b6c1bc29631f")]
  pub unsafe trait IQuietHoursSettings: IUnknown {
    fn get_UserSelectedProfile(&self, id: *mut PWSTR) -> HRESULT;
    fn put_UserSelectedProfile(&self, id: PCWSTR) -> HRESULT;
  }

  /// The generated methods are private to this module.
  pub fn get(s: &IQuietHoursSettings, id: *mut PWSTR) -> HRESULT {
    unsafe { s.get_UserSelectedProfile(id) }
  }
  pub fn put(s: &IQuietHoursSettings, id: PCWSTR) -> HRESULT {
    unsafe { s.put_UserSelectedProfile(id) }
  }
}
use com::IQuietHoursSettings;

fn settings() -> Result<IQuietHoursSettings, String> {
  unsafe { CoCreateInstance(&CLSID_QUIET_HOURS_SETTINGS, None, CLSCTX_ALL) }.map_err(|e| e.to_string())
}

fn profile(s: &IQuietHoursSettings) -> Result<String, String> {
  let mut p = PWSTR::null();
  com::get(s, &mut p).ok().map_err(|e| e.to_string())?;
  if p.is_null() {
    return Err("no profile".into());
  }
  let id = unsafe { p.to_string() }.unwrap_or_default();
  unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
  Ok(id)
}

/// Whether Do Not Disturb is on, from a profile id: anything but the unrestricted profile.
fn is_on(profile: &str) -> bool {
  !profile.eq_ignore_ascii_case(OFF)
}

/// Blocking. None when Windows does not offer the setting (older builds, errors).
pub fn get_dnd() -> Option<bool> {
  mta(|| settings().and_then(|s| profile(&s)))
    .and_then(|r| r.map_err(|e| log::warn!("get_dnd failed: {e}")).ok())
    .map(|p| is_on(&p))
}

/// Blocking. Turns Do Not Disturb on (priority only, as the Windows switch does) or off, and
/// returns the state Windows reports afterwards.
pub fn set_dnd(on: bool) -> Result<bool, String> {
  mta(move || -> Result<bool, String> {
    let s = settings()?;
    let id = crate::wide(if on { ON } else { OFF });
    com::put(&s, PCWSTR(id.as_ptr())).ok().map_err(|e| format!("Não foi possível mudar o Não perturbe: {e}"))?;
    profile(&s).map(|p| is_on(&p))
  })
  .unwrap_or_else(|| Err("quiet hours worker failed".into()))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn profiles_map_to_state() {
    assert!(!is_on(OFF));
    assert!(is_on(ON));
    assert!(is_on("Microsoft.QuietHoursProfile.AlarmsOnly"));
  }

  /// Reads the real setting (no write).
  #[test]
  #[ignore]
  fn reads_windows_setting() {
    assert!(get_dnd().is_some());
  }
}
