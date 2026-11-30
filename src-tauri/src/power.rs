//! Battery status (GetSystemPowerStatus, polled) and the Windows 11 power mode (power overlay
//! schemes from powrprof.dll, loaded at run time because the functions are undocumented).

use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::core::{GUID, s, w};

// --- Battery ---------------------------------------------------------------------------------

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct BatteryStatus {
  pub present: bool,
  pub percent: u8,
  pub charging: bool,
  pub plugged_in: bool,
  pub seconds_left: Option<u32>,
  pub saver: bool,
}

static BATTERY: LazyLock<Mutex<Option<BatteryStatus>>> = LazyLock::new(|| Mutex::new(None));

fn read_battery() -> BatteryStatus {
  let mut st = SYSTEM_POWER_STATUS::default();
  if unsafe { GetSystemPowerStatus(&mut st) }.is_err() {
    return BatteryStatus::default();
  }
  let present = st.BatteryFlag != 128 && st.BatteryFlag != 255;
  let plugged_in = st.ACLineStatus == 1;
  BatteryStatus {
    present,
    percent: if st.BatteryLifePercent <= 100 { st.BatteryLifePercent } else { 0 },
    charging: present && st.BatteryFlag & 8 != 0,
    plugged_in,
    seconds_left: if present && !plugged_in && st.BatteryLifeTime != u32::MAX {
      Some(st.BatteryLifeTime)
    } else {
      None
    },
    saver: st.SystemStatusFlag == 1,
  }
}

fn publish_battery() -> BatteryStatus {
  let b = read_battery();
  let mut cur = BATTERY.lock().unwrap();
  if *cur != Some(b) {
    let first = cur.is_none();
    *cur = Some(b);
    drop(cur);
    if !first {
      crate::emit("battery-changed", b);
    }
  }
  b
}

#[tauri::command]
pub fn get_battery() -> BatteryStatus {
  let cached = *BATTERY.lock().unwrap();
  cached.unwrap_or_else(publish_battery)
}

// --- Power mode ------------------------------------------------------------------------------

const EFFICIENCY: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const BALANCED: GUID = GUID::zeroed();
/// The Balanced power plan's own GUID, which some builds report as the balanced overlay.
const BALANCED_PLAN: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
const PERFORMANCE: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);

type GetOverlay = unsafe extern "system" fn(*mut GUID) -> u32;
type SetOverlay = unsafe extern "system" fn(GUID) -> u32;

struct OverlayApi {
  get: Option<GetOverlay>,
  set: Option<SetOverlay>,
}

fn overlay_api() -> &'static OverlayApi {
  static API: OnceLock<OverlayApi> = OnceLock::new();
  API.get_or_init(|| unsafe {
    let Ok(module) = LoadLibraryW(w!("powrprof.dll")) else {
      return OverlayApi { get: None, set: None };
    };
    let get = GetProcAddress(module, s!("PowerGetEffectiveOverlayScheme"))
      .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, GetOverlay>(f));
    let set = GetProcAddress(module, s!("PowerSetActiveOverlayScheme"))
      .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, SetOverlay>(f));
    OverlayApi { get, set }
  })
}

#[tauri::command]
pub fn get_power_mode() -> &'static str {
  let Some(get) = overlay_api().get else { return "balanced" };
  let mut guid = GUID::zeroed();
  if unsafe { get(&mut guid) } != 0 {
    return "balanced";
  }
  match guid {
    g if g == EFFICIENCY => "efficiency",
    g if g == PERFORMANCE => "performance",
    g if g == BALANCED || g == BALANCED_PLAN => "balanced",
    _ => "balanced",
  }
}

#[tauri::command]
pub fn set_power_mode(mode: String) -> Result<(), String> {
  let guid = match mode.as_str() {
    "efficiency" => EFFICIENCY,
    "balanced" => BALANCED,
    "performance" => PERFORMANCE,
    _ => return Err(format!("unknown power mode: {mode}")),
  };
  let set = overlay_api().set.ok_or("Modo de energia indisponível neste sistema")?;
  match unsafe { set(guid) } {
    0 => Ok(()),
    code => Err(format!("Não foi possível alterar o modo de energia (erro {code})")),
  }
}

/// Starts the battery watcher (a cheap poll: GetSystemPowerStatus reads cached kernel state).
pub fn start() {
  std::thread::Builder::new()
    .name("choc-battery".into())
    .spawn(|| {
      loop {
        publish_battery();
        std::thread::sleep(Duration::from_secs(5));
      }
    })
    .ok();
}
