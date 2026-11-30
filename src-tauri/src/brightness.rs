//! Built-in display brightness through WMI (root\WMI WmiMonitorBrightness). External monitors
//! (DDC/CI) have no instance there, so desktops report `null`.

use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use windows::Win32::System::Com::{
  CoSetProxyBlanket, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, CLSCTX_INPROC_SERVER,
  CoCreateInstance,
};
use windows::Win32::System::Variant::{VARIANT, VT_I4, VT_UI1, VariantClear, VariantToString, VariantToUInt32};
use windows::Win32::System::Wmi::{
  IEnumWbemClassObject, IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY,
  WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE, WBEM_INFINITE, WbemLocator,
};
use windows::core::{BSTR, PCWSTR, w};

use crate::winrt::{mta_async, mta_init};

static LEVEL: LazyLock<Mutex<Option<f64>>> = LazyLock::new(|| Mutex::new(None));

const RPC_C_AUTHN_WINNT: u32 = 10;
const RPC_C_AUTHZ_NONE: u32 = 0;

fn connect() -> windows::core::Result<IWbemServices> {
  unsafe {
    let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
    let services = locator.ConnectServer(
      &BSTR::from("root\\WMI"),
      &BSTR::new(),
      &BSTR::new(),
      &BSTR::new(),
      0,
      &BSTR::new(),
      None,
    )?;
    // The process never calls CoInitializeSecurity; set impersonation on this proxy instead.
    CoSetProxyBlanket(
      &services,
      RPC_C_AUTHN_WINNT,
      RPC_C_AUTHZ_NONE,
      PCWSTR::null(),
      RPC_C_AUTHN_LEVEL_CALL,
      RPC_C_IMP_LEVEL_IMPERSONATE,
      None,
      EOAC_NONE,
    )?;
    Ok(services)
  }
}

fn first(services: &IWbemServices, query: &str) -> windows::core::Result<Option<IWbemClassObject>> {
  unsafe {
    let e: IEnumWbemClassObject = services.ExecQuery(
      &BSTR::from("WQL"),
      &BSTR::from(query),
      WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0),
      None,
    )?;
    let mut objs = [None];
    let mut returned = 0u32;
    e.Next(WBEM_INFINITE, &mut objs, &mut returned).ok()?;
    Ok(if returned == 1 { objs[0].take() } else { None })
  }
}

fn int_variant(vt: windows::Win32::System::Variant::VARENUM, v: i32) -> VARIANT {
  let mut var = VARIANT::default();
  unsafe {
    let inner = &mut *var.Anonymous.Anonymous;
    inner.vt = vt;
    if vt == VT_UI1 {
      inner.Anonymous.bVal = v as u8;
    } else {
      inner.Anonymous.lVal = v;
    }
  }
  var
}

/// Current brightness 0..1, or None when there is no WMI-controllable display. COM thread only.
fn read() -> Option<f64> {
  let services = connect().ok()?;
  let obj = first(&services, "SELECT CurrentBrightness FROM WmiMonitorBrightness WHERE Active=TRUE").ok()??;
  let mut v = VARIANT::default();
  unsafe {
    obj.Get(w!("CurrentBrightness"), 0, &mut v, None, None).ok()?;
    let level = VariantToUInt32(&v).ok();
    let _ = VariantClear(&mut v);
    level.map(|l| (l.min(100) as f64) / 100.0)
  }
}

fn write(level: f64) -> Result<(), String> {
  let err = |e: windows::core::Error| format!("Não foi possível ajustar o brilho: {e}");
  let services = connect().map_err(err)?;
  let instance = first(&services, "SELECT __PATH FROM WmiMonitorBrightnessMethods WHERE Active=TRUE")
    .map_err(err)?
    .ok_or("Este monitor não permite ajustar o brilho")?;
  unsafe {
    let mut path_var = VARIANT::default();
    instance.Get(w!("__PATH"), 0, &mut path_var, None, None).map_err(err)?;
    let mut buf = [0u16; 1024];
    let r = VariantToString(&path_var, &mut buf);
    let _ = VariantClear(&mut path_var);
    r.map_err(err)?;
    let path = BSTR::from_wide(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]);

    let mut class = None;
    services
      .GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class), None)
      .map_err(err)?;
    let class = class.ok_or("WmiMonitorBrightnessMethods indisponível")?;
    let mut in_sig = None;
    class.GetMethod(w!("WmiSetBrightness"), 0, &mut in_sig, std::ptr::null_mut()).map_err(err)?;
    let params = in_sig.ok_or("WmiSetBrightness indisponível")?.SpawnInstance(0).map_err(err)?;
    let timeout = int_variant(VT_I4, 1);
    let brightness = int_variant(VT_UI1, (level * 100.0).round().clamp(0.0, 100.0) as i32);
    params.Put(w!("Timeout"), 0, &timeout, 0).map_err(err)?;
    params.Put(w!("Brightness"), 0, &brightness, 0).map_err(err)?;
    services
      .ExecMethod(&path, &BSTR::from("WmiSetBrightness"), WBEM_GENERIC_FLAG_TYPE(0), None, &params, None, None)
      .map_err(err)?;
  }
  Ok(())
}

fn publish(level: Option<f64>, force: bool) {
  let mut cur = LEVEL.lock().unwrap();
  if force || *cur != level {
    *cur = level;
    drop(cur);
    crate::emit("brightness-changed", level);
  }
}

#[tauri::command]
pub async fn get_brightness() -> Option<f64> {
  mta_async(read).await.flatten()
}

#[tauri::command]
pub async fn set_brightness(level: f64) -> Result<(), String> {
  if !level.is_finite() {
    return Err("invalid level".into());
  }
  let level = level.clamp(0.0, 1.0);
  mta_async(move || {
    write(level)?;
    // The driver applies the change asynchronously; report what it settled on.
    std::thread::sleep(Duration::from_millis(50));
    publish(read().or(Some(level)), true);
    Ok(())
  })
  .await
  .unwrap_or_else(|| Err("brightness worker failed".into()))
}

/// Polls every 10 s, only on machines that have a controllable display (laptops, tablets).
pub fn start() {
  std::thread::Builder::new()
    .name("choc-brightness".into())
    .spawn(|| {
      mta_init();
      let initial = read();
      *LEVEL.lock().unwrap() = initial;
      if initial.is_none() {
        return;
      }
      loop {
        std::thread::sleep(Duration::from_secs(10));
        publish(read(), false);
      }
    })
    .ok();
}
