//! Audio output devices: listing (Core Audio), switching the default (the undocumented
//! IPolicyConfig interface, as used by the Windows sound settings) and change notifications.

use std::sync::mpsc::{Sender, channel};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
  DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient,
  IMMNotificationClient_Impl, MMDeviceEnumerator, eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::{GUID, PCWSTR, PWSTR, implement};

use crate::winrt::{mta, mta_init};

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AudioDevice {
  pub id: String,
  pub name: String,
  pub is_default: bool,
}

const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY =
  PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };

const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

#[allow(non_snake_case)]
mod policy {
  use windows::Win32::Foundation::PROPERTYKEY;
  use windows::Win32::Media::Audio::ERole;
  use windows::core::{HRESULT, IUnknown, IUnknown_Vtbl, PCWSTR, interface};

  /// Undocumented; vtable order matches the Windows 7+ IPolicyConfig. Only SetDefaultEndpoint is
  /// called, the other slots are declared to keep the layout.
  #[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
  pub unsafe trait IPolicyConfig: IUnknown {
    fn GetMixFormat(&self, id: PCWSTR, format: *mut *mut core::ffi::c_void) -> HRESULT;
    fn GetDeviceFormat(&self, id: PCWSTR, default: i32, format: *mut *mut core::ffi::c_void) -> HRESULT;
    fn ResetDeviceFormat(&self, id: PCWSTR) -> HRESULT;
    fn SetDeviceFormat(&self, id: PCWSTR, endpoint: *mut core::ffi::c_void, mix: *mut core::ffi::c_void) -> HRESULT;
    fn GetProcessingPeriod(&self, id: PCWSTR, default: i32, default_period: *mut i64, min_period: *mut i64) -> HRESULT;
    fn SetProcessingPeriod(&self, id: PCWSTR, period: *mut i64) -> HRESULT;
    fn GetShareMode(&self, id: PCWSTR, mode: *mut core::ffi::c_void) -> HRESULT;
    fn SetShareMode(&self, id: PCWSTR, mode: *mut core::ffi::c_void) -> HRESULT;
    fn GetPropertyValue(&self, id: PCWSTR, key: *const PROPERTYKEY, value: *mut core::ffi::c_void) -> HRESULT;
    fn SetPropertyValue(&self, id: PCWSTR, key: *const PROPERTYKEY, value: *mut core::ffi::c_void) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
    fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
  }

  /// The generated methods are private to this module.
  pub fn set_default_endpoint(p: &IPolicyConfig, id: PCWSTR, role: ERole) -> HRESULT {
    unsafe { p.SetDefaultEndpoint(id, role) }
  }
}
use policy::IPolicyConfig;

static DEVICES: LazyLock<Mutex<Option<Vec<AudioDevice>>>> = LazyLock::new(|| Mutex::new(None));
static WAKE: OnceLock<Sender<()>> = OnceLock::new();

fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
  unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn take_pwstr(p: PWSTR) -> String {
  let s = unsafe { p.to_string() }.unwrap_or_default();
  unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
  s
}

fn device_id(d: &IMMDevice) -> String {
  unsafe { d.GetId() }.map(take_pwstr).unwrap_or_default()
}

fn friendly_name(d: &IMMDevice) -> String {
  unsafe {
    let Ok(mut v) = d.OpenPropertyStore(STGM_READ).and_then(|store| store.GetValue(&PKEY_DEVICE_FRIENDLY_NAME))
    else {
      return String::new();
    };
    let name = PropVariantToStringAlloc(&v).map(take_pwstr).unwrap_or_default();
    let _ = PropVariantClear(&mut v);
    name
  }
}

/// Active output devices. Must run on a COM thread.
fn list() -> windows::core::Result<Vec<AudioDevice>> {
  let e = enumerator()?;
  let default_id = unsafe { e.GetDefaultAudioEndpoint(eRender, eConsole) }.map(|d| device_id(&d)).unwrap_or_default();
  let coll = unsafe { e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)? };
  let n = unsafe { coll.GetCount()? };
  let mut out = Vec::with_capacity(n as usize);
  for i in 0..n {
    let Ok(d) = (unsafe { coll.Item(i) }) else { continue };
    let id = device_id(&d);
    if id.is_empty() {
      continue;
    }
    let name = friendly_name(&d);
    out.push(AudioDevice { is_default: id == default_id, name: if name.is_empty() { id.clone() } else { name }, id });
  }
  out.sort_by_key(|d| d.name.to_lowercase());
  Ok(out)
}

fn publish(list: Vec<AudioDevice>) {
  let mut cur = DEVICES.lock().unwrap();
  if cur.as_ref() != Some(&list) {
    let first = cur.is_none();
    *cur = Some(list.clone());
    drop(cur);
    if !first {
      crate::events::emit(crate::Event::AudioDevicesChanged(list));
    }
  }
}

#[implement(IMMNotificationClient)]
struct DeviceWatcher;

fn nudge() {
  if let Some(tx) = WAKE.get() {
    let _ = tx.send(());
  }
}

// Callbacks run on a Core Audio thread: just signal the worker.
impl IMMNotificationClient_Impl for DeviceWatcher_Impl {
  fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> {
    nudge();
    Ok(())
  }
  fn OnDeviceAdded(&self, _id: &PCWSTR) -> windows::core::Result<()> {
    nudge();
    Ok(())
  }
  fn OnDeviceRemoved(&self, _id: &PCWSTR) -> windows::core::Result<()> {
    nudge();
    Ok(())
  }
  fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _id: &PCWSTR) -> windows::core::Result<()> {
    if flow == eRender && role == eConsole {
      nudge();
      crate::media::wake_volume();
    }
    Ok(())
  }
  fn OnPropertyValueChanged(&self, _id: &PCWSTR, key: &PROPERTYKEY) -> windows::core::Result<()> {
    if *key == PKEY_DEVICE_FRIENDLY_NAME {
      nudge();
    }
    Ok(())
  }
}

fn run() {
  mta_init();
  let (tx, rx) = channel::<()>();
  let _ = WAKE.set(tx);
  let watcher: IMMNotificationClient = DeviceWatcher.into();
  // Both stay alive for the life of the thread (i.e. the process).
  let _enumerator = match enumerator() {
    Ok(e) => {
      if let Err(err) = unsafe { e.RegisterEndpointNotificationCallback(&watcher) } {
        log::warn!("RegisterEndpointNotificationCallback failed: {err}");
      }
      Some(e)
    }
    Err(err) => {
      log::warn!("audio device enumerator unavailable: {err}");
      None
    }
  };
  loop {
    match list() {
      Ok(l) => publish(l),
      Err(e) => log::warn!("listing audio devices failed: {e}"),
    }
    match rx.recv_timeout(Duration::from_secs(60)) {
      Ok(()) => {
        std::thread::sleep(Duration::from_millis(250));
        while rx.try_recv().is_ok() {}
      }
      Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
      Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
    }
  }
}

pub fn start() {
  std::thread::Builder::new().name("choc-audio-devices".into()).spawn(run).ok();
}

/// Blocking: cached list, or a fresh enumeration.
pub fn get_audio_devices() -> Vec<AudioDevice> {
  let cached = DEVICES.lock().unwrap().clone();
  if let Some(l) = cached {
    return l;
  }
  mta(list).and_then(|r| r.map_err(|e| log::warn!("get_audio_devices failed: {e}")).ok()).unwrap_or_default()
}

/// Blocking.
pub fn set_default_audio_device(id: String) -> Result<(), String> {
  mta(move || -> Result<(), String> {
    let config: IPolicyConfig =
      unsafe { CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL) }.map_err(|e| e.to_string())?;
    let wid = crate::wide(&id);
    for role in [eConsole, eMultimedia, eCommunications] {
      policy::set_default_endpoint(&config, PCWSTR(wid.as_ptr()), role)
        .ok()
        .map_err(|e| format!("Não foi possível trocar o dispositivo de áudio: {e}"))?;
    }
    nudge();
    crate::media::wake_volume();
    Ok(())
  })
  .unwrap_or_else(|| Err("audio worker failed".into()))
}
