//! Wi-Fi and Bluetooth radios (Windows.Devices.Radios): on/off switches and the Bluetooth status.

use std::sync::mpsc::{Sender, channel};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState};
use windows::Foundation::TypedEventHandler;

use crate::winrt::{mta_async, mta_init};

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct BluetoothStatus {
  pub available: bool,
  pub enabled: bool,
}

static BLUETOOTH: LazyLock<Mutex<Option<BluetoothStatus>>> = LazyLock::new(|| Mutex::new(None));
static WAKE: OnceLock<Sender<()>> = OnceLock::new();

fn radios() -> windows::core::Result<Vec<Radio>> {
  Ok(Radio::GetRadiosAsync()?.join()?.into_iter().collect())
}

fn bluetooth_of(list: &[Radio]) -> BluetoothStatus {
  let bt: Vec<&Radio> = list.iter().filter(|r| r.Kind().is_ok_and(|k| k == RadioKind::Bluetooth)).collect();
  BluetoothStatus {
    available: !bt.is_empty(),
    enabled: bt.iter().any(|r| r.State().is_ok_and(|s| s == RadioState::On)),
  }
}

fn publish_bluetooth(b: BluetoothStatus) {
  let mut cur = BLUETOOTH.lock().unwrap();
  if *cur != Some(b) {
    *cur = Some(b);
    drop(cur);
    crate::emit("bluetooth-changed", b);
  }
}

/// Turns every radio of `kind` on or off. Blocking: call on an MTA thread.
fn set_radio(kind: RadioKind, on: bool, missing: &str) -> Result<(), String> {
  let access = Radio::RequestAccessAsync().and_then(|op| op.join()).map_err(|e| e.to_string())?;
  if access != RadioAccessStatus::Allowed {
    return Err("O Windows negou o acesso aos rádios".into());
  }
  let list = radios().map_err(|e| e.to_string())?;
  let targets: Vec<&Radio> = list.iter().filter(|r| r.Kind().is_ok_and(|k| k == kind)).collect();
  if targets.is_empty() {
    return Err(missing.into());
  }
  let state = if on { RadioState::On } else { RadioState::Off };
  for r in targets {
    let status = r.SetStateAsync(state).and_then(|op| op.join()).map_err(|e| e.to_string())?;
    if status != RadioAccessStatus::Allowed {
      return Err("O Windows negou o acesso ao rádio".into());
    }
  }
  if let Some(tx) = WAKE.get() {
    let _ = tx.send(());
  }
  Ok(())
}

pub async fn set_wifi_radio(on: bool) -> Result<(), String> {
  mta_async(move || set_radio(RadioKind::WiFi, on, "Nenhum adaptador Wi-Fi encontrado"))
    .await
    .unwrap_or_else(|| Err("radio worker failed".into()))
}

#[tauri::command]
pub async fn get_bluetooth() -> BluetoothStatus {
  let cached = *BLUETOOTH.lock().unwrap();
  if let Some(b) = cached {
    return b;
  }
  mta_async(|| radios().map(|l| bluetooth_of(&l)).unwrap_or_default()).await.unwrap_or_default()
}

#[tauri::command]
pub async fn set_bluetooth_enabled(enabled: bool) -> Result<(), String> {
  mta_async(move || set_radio(RadioKind::Bluetooth, enabled, "Nenhum adaptador Bluetooth encontrado"))
    .await
    .unwrap_or_else(|| Err("radio worker failed".into()))
}

/// Watches radio state: Bluetooth changes are broadcast, Wi-Fi changes refresh the network status.
fn run() {
  mta_init();
  let (tx, rx) = channel::<()>();
  let _ = WAKE.set(tx.clone());
  let mut subs: Vec<(Radio, i64)> = Vec::new();
  loop {
    // Radios come and go (USB dongles, driver resets): re-enumerate on every wake-up.
    for (r, token) in subs.drain(..) {
      let _ = r.RemoveStateChanged(token);
    }
    match radios() {
      Ok(list) => {
        for r in &list {
          let t = tx.clone();
          if let Ok(token) = r.StateChanged(&TypedEventHandler::new(move |_, _| {
            let _ = t.send(());
            Ok(())
          })) {
            subs.push((r.clone(), token));
          }
        }
        publish_bluetooth(bluetooth_of(&list));
      }
      Err(e) => log::warn!("GetRadiosAsync failed: {e}"),
    }
    crate::network::refresh_soon();
    match rx.recv_timeout(Duration::from_secs(30)) {
      Ok(()) => {
        std::thread::sleep(Duration::from_millis(200));
        while rx.try_recv().is_ok() {}
      }
      Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
      Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
    }
  }
}

pub fn start() {
  std::thread::Builder::new().name("choc-radios".into()).spawn(run).ok();
}
