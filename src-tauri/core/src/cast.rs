//! Win+K cast menu: discovers Miracast displays and paired Bluetooth audio devices while the
//! `cast` window is open (DeviceWatcher), and emits `cast-devices-changed`.
//!
//! Connecting is left to Windows: a desktop app can't start Miracast projection without a UWP
//! view (ProjectionManager.StartProjectingAsync), and there is no public API to connect a
//! Bluetooth audio device. So every device has `canConnect: false`, and connect/disconnect open
//! the system flow instead: the Windows Cast panel (a marked Win+K) for displays, Settings >
//! Bluetooth & devices for audio.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde::Serialize;
use windows::Devices::Enumeration::{
  DeviceInformation, DeviceInformationKind, DeviceInformationUpdate, DeviceWatcher, DeviceWatcherStatus,
};
use windows::Foundation::{IReference, TypedEventHandler};
use windows_collections::{IIterable, IMapView};
use windows_core::{HSTRING, IInspectable, Interface};

/// Miracast sinks (the Wi-Fi Direct half of ProjectionManager.GetDeviceSelector(); its other
/// half matches every wired monitor).
const DISPLAY_AQS: &str = "System.Devices.DevObjectType:=5 AND System.Devices.Aep.ProtocolId:=\"{0407d24e-53de-4c9a-9ba1-9ced54641188}\" AND System.Devices.WiFiDirect.Services:~=\"Miracast\"";
/// Paired Bluetooth (classic) devices; audio ones are picked by their class of device.
const BLUETOOTH_AQS: &str = "System.Devices.DevObjectType:=5 AND System.Devices.Aep.ProtocolId:=\"{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}\" AND System.Devices.Aep.IsPaired:=System.StructuredQueryType.Boolean#True";
const P_CONNECTED: &str = "System.Devices.Aep.IsConnected";
const P_MAJOR: &str = "System.Devices.Aep.Bluetooth.Cod.Major";
/// Bluetooth major device class "Audio/Video".
const MAJOR_AUDIO_VIDEO: u32 = 4;

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CastDevice {
  pub id: String,
  pub name: String,
  pub kind: &'static str,
  pub connected: bool,
  pub can_connect: bool,
}

struct Dev {
  name: String,
  kind: &'static str,
  connected: bool,
  major: Option<u32>,
}

static DEVICES: LazyLock<Mutex<HashMap<String, Dev>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Discovery session number; events from an older session's watchers are ignored.
static SESSION: AtomicU64 = AtomicU64::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);
/// Watchers of the current session that have not finished their first enumeration.
static PENDING: AtomicU32 = AtomicU32::new(0);
/// Every watcher of the current session failed to start.
static FAILED: AtomicBool = AtomicBool::new(false);
/// Asks the running session to drop its watchers and start over (`rescan`).
static RESCAN: AtomicBool = AtomicBool::new(false);

/// Where the discovery is, for the UI's spinner and empty state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Progress {
  /// The first enumeration of some watcher is still running (devices may still come in later).
  pub enumerating: bool,
  /// No watcher could be started.
  pub failed: bool,
}

pub fn progress() -> Progress {
  Progress { enumerating: PENDING.load(Ordering::SeqCst) > 0, failed: FAILED.load(Ordering::SeqCst) }
}

/// Counts one finished enumeration down, never below zero.
fn enumeration_done() {
  let _ = PENDING.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
}

fn lookup_bool(props: &IMapView<HSTRING, IInspectable>, key: &str) -> Option<bool> {
  props.Lookup(&HSTRING::from(key)).ok()?.cast::<IReference<bool>>().ok()?.Value().ok()
}

fn lookup_u32(props: &IMapView<HSTRING, IInspectable>, key: &str) -> Option<u32> {
  let v = props.Lookup(&HSTRING::from(key)).ok()?;
  if let Ok(r) = v.cast::<IReference<u16>>() {
    return r.Value().ok().map(u32::from);
  }
  if let Ok(r) = v.cast::<IReference<u8>>() {
    return r.Value().ok().map(u32::from);
  }
  v.cast::<IReference<u32>>().ok()?.Value().ok()
}

fn snapshot() -> Vec<CastDevice> {
  let map = DEVICES.lock().unwrap();
  let mut list: Vec<CastDevice> = map
    .iter()
    .filter(|(_, d)| d.kind == "display" || d.major == Some(MAJOR_AUDIO_VIDEO))
    .filter(|(_, d)| !d.name.is_empty())
    .map(|(id, d)| CastDevice { id: id.clone(), name: d.name.clone(), kind: d.kind, connected: d.connected, can_connect: false })
    .collect();
  list.sort_by(|a, b| a.kind.cmp(b.kind).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
  list
}

fn changed(session: u64) -> bool {
  if SESSION.load(Ordering::SeqCst) != session {
    return false;
  }
  DIRTY.store(true, Ordering::SeqCst);
  true
}

fn watch(aqs: &str, kind: &'static str, session: u64) -> windows_core::Result<DeviceWatcher> {
  let props: IIterable<HSTRING> = vec![HSTRING::from(P_CONNECTED), HSTRING::from(P_MAJOR)].into();
  let watcher = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
    &HSTRING::from(aqs),
    &props,
    DeviceInformationKind::AssociationEndpoint,
  )?;
  watcher.Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(move |_, info| {
    if SESSION.load(Ordering::SeqCst) != session {
      return Ok(());
    }
    if let Some(info) = info.as_ref() {
      let props = info.Properties()?;
      let dev = Dev {
        name: info.Name().map(|n| n.to_string()).unwrap_or_default(),
        kind,
        connected: lookup_bool(&props, P_CONNECTED).unwrap_or(false),
        major: lookup_u32(&props, P_MAJOR),
      };
      DEVICES.lock().unwrap().insert(info.Id()?.to_string(), dev);
      changed(session);
    }
    Ok(())
  }))?;
  watcher.Updated(&TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, upd| {
    if SESSION.load(Ordering::SeqCst) != session {
      return Ok(());
    }
    if let Some(upd) = upd.as_ref() {
      let props = upd.Properties()?;
      let id = upd.Id()?.to_string();
      if let Some(d) = DEVICES.lock().unwrap().get_mut(&id) {
        if let Some(c) = lookup_bool(&props, P_CONNECTED) {
          d.connected = c;
        }
        if let Some(m) = lookup_u32(&props, P_MAJOR) {
          d.major = Some(m);
        }
      }
      changed(session);
    }
    Ok(())
  }))?;
  watcher.Removed(&TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, upd| {
    if SESSION.load(Ordering::SeqCst) != session {
      return Ok(());
    }
    if let Some(upd) = upd.as_ref() {
      DEVICES.lock().unwrap().remove(&upd.Id()?.to_string());
      changed(session);
    }
    Ok(())
  }))?;
  watcher.EnumerationCompleted(&TypedEventHandler::<DeviceWatcher, IInspectable>::new(move |_, _| {
    if SESSION.load(Ordering::SeqCst) == session {
      enumeration_done();
    }
    changed(session);
    Ok(())
  }))?;
  watcher.Start()?;
  Ok(watcher)
}

fn cast_window_visible() -> bool {
  crate::host::menu_shown(crate::host::Menu::Cast)
}

/// Starts both watchers for `session`; devices not seen again by them drop out.
fn start_watchers(session: u64) -> Vec<DeviceWatcher> {
  DEVICES.lock().unwrap().clear();
  let watchers: Vec<DeviceWatcher> = [(DISPLAY_AQS, "display"), (BLUETOOTH_AQS, "audio")]
    .into_iter()
    .filter_map(|(aqs, kind)| match watch(aqs, kind, session) {
      Ok(w) => Some(w),
      Err(e) => {
        log::warn!("cast: {kind} watcher failed: {e}");
        None
      }
    })
    .collect();
  PENDING.store(watchers.len() as u32, Ordering::SeqCst);
  FAILED.store(watchers.is_empty(), Ordering::SeqCst);
  DIRTY.store(true, Ordering::SeqCst);
  watchers
}

fn stop_watchers(watchers: Vec<DeviceWatcher>) {
  for w in watchers {
    if matches!(w.Status(), Ok(DeviceWatcherStatus::Started | DeviceWatcherStatus::EnumerationCompleted)) {
      let _ = w.Stop();
    }
  }
}

/// Runs one discovery session: watchers live until the cast window has been hidden for ~1 s.
fn run_session(session: u64) {
  crate::winrt::mta_init();
  let mut session = session;
  let mut watchers = start_watchers(session);
  let mut hidden_ticks = 0;
  let mut tick = 0u32;
  loop {
    std::thread::sleep(Duration::from_millis(150));
    if RESCAN.swap(false, Ordering::SeqCst) {
      // Events of the old watchers carry the old number and are ignored from here on.
      session = SESSION.fetch_add(1, Ordering::SeqCst) + 1;
      stop_watchers(std::mem::take(&mut watchers));
      watchers = start_watchers(session);
    }
    if DIRTY.swap(false, Ordering::SeqCst) {
      crate::events::emit(crate::Event::CastDevicesChanged(snapshot()));
    }
    tick += 1;
    if tick.is_multiple_of(3) {
      hidden_ticks = if cast_window_visible() { 0 } else { hidden_ticks + 1 };
      if hidden_ticks >= 2 {
        break;
      }
    }
  }
  SESSION.fetch_add(1, Ordering::SeqCst);
  stop_watchers(watchers);
  PENDING.store(0, Ordering::SeqCst);
  RUNNING.store(false, Ordering::SeqCst);
  // Reopened while this session was winding down.
  if cast_window_visible() {
    start_discovery();
  }
}

/// Starts discovery (no-op while it runs). It stops by itself once the cast window is hidden.
pub fn start_discovery() {
  if RUNNING.swap(true, Ordering::SeqCst) {
    return;
  }
  let session = SESSION.fetch_add(1, Ordering::SeqCst) + 1;
  // Until the watchers are up the UI counts as enumerating.
  PENDING.store(1, Ordering::SeqCst);
  FAILED.store(false, Ordering::SeqCst);
  DEVICES.lock().unwrap().clear();
  if std::thread::Builder::new().name("choc-cast".into()).spawn(move || run_session(session)).is_err() {
    RUNNING.store(false, Ordering::SeqCst);
    PENDING.store(0, Ordering::SeqCst);
    FAILED.store(true, Ordering::SeqCst);
  }
}

/// Searches again from scratch (starts discovery if it is not running).
pub fn rescan() {
  if RUNNING.load(Ordering::SeqCst) {
    PENDING.store(1, Ordering::SeqCst);
    FAILED.store(false, Ordering::SeqCst);
    RESCAN.store(true, Ordering::SeqCst);
  } else {
    start_discovery();
  }
}

pub fn get_cast_devices() -> Vec<CastDevice> {
  start_discovery();
  snapshot()
}

/// Hands the device to the Windows flow that can actually connect it.
/// The caller hides the cast popup first.
pub fn open_system_flow(id: &str) -> Result<(), String> {
  let kind = DEVICES.lock().unwrap().get(id).map(|d| d.kind);
  match kind {
    Some("audio") => {
      std::thread::spawn(|| crate::powermenu::shell_execute("ms-settings:bluetooth", None, false));
      Ok(())
    }
    _ => {
      // The Windows Cast panel. Choc's hook lets marked input through, so this reaches the shell
      // even with replaceCastMenu on. Give the foreground back to the previous app first.
      std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(120));
        crate::keyhook::win_combo(Some(windows::Win32::UI::Input::KeyboardAndMouse::VK_K));
      });
      Ok(())
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn enumeration_count_never_goes_negative() {
    PENDING.store(1, Ordering::SeqCst);
    enumeration_done();
    enumeration_done();
    assert!(!progress().enumerating);
    PENDING.store(2, Ordering::SeqCst);
    enumeration_done();
    assert!(progress().enumerating);
    PENDING.store(0, Ordering::SeqCst);
  }

  /// Diagnostic: runs both watchers for 12 s and prints what shows up and when.
  /// `cargo test --lib cast::tests::discover -- --ignored --nocapture`
  #[test]
  #[ignore]
  fn discover() {
    crate::winrt::mta_init();
    let session = SESSION.fetch_add(1, Ordering::SeqCst) + 1;
    let t0 = std::time::Instant::now();
    let watchers: Vec<_> = [(DISPLAY_AQS, "display"), (BLUETOOTH_AQS, "audio")]
      .into_iter()
      .map(|(aqs, kind)| {
        let w = watch(aqs, kind, session);
        println!("{kind}: watch() -> {:?} after {:?}", w.as_ref().map(|_| ()), t0.elapsed());
        w
      })
      .collect();
    let mut last = 0;
    for _ in 0..80 {
      std::thread::sleep(Duration::from_millis(150));
      let s = snapshot();
      let raw = DEVICES.lock().unwrap().len();
      if s.len() + raw != last {
        last = s.len() + raw;
        for (id, d) in DEVICES.lock().unwrap().iter() {
          println!("  raw {id} name={:?} kind={} major={:?} conn={}", d.name, d.kind, d.major, d.connected);
        }
        println!("{:?}: raw={raw} shown={:?}", t0.elapsed(), s.iter().map(|d| (&d.name, d.kind)).collect::<Vec<_>>());
      }
    }
    for w in watchers.into_iter().flatten() {
      println!("status {:?}", w.Status());
      let _ = w.Stop();
    }
  }
}
