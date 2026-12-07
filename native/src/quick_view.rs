//! Quick settings (src/quick/QuickView.tsx, WifiPage.tsx, AudioPage.tsx): Wi-Fi / Bluetooth /
//! power-mode tiles, brightness and volume sliders, the battery and, in the same window, the Wi-Fi
//! network list and the audio output picker.
//!
//! State lives here (`State`), the window only shows it. The core's events keep it current
//! (`on_event`, called by the bar controller), `refresh_all` re-reads everything every time the
//! popup opens (the web does it on focus). Every call that can block (radios, Wi-Fi scan and
//! connect, audio device switch, volume writes) runs on a worker thread and comes back through
//! `slint::invoke_from_event_loop` to the thread-local `View`, which holds a `Weak` window handle.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use choc_core::audio::{self, AudioDevice};
use choc_core::media::{self, VolumeInfo};
use choc_core::network::{self, NetworkStatus, WifiNetwork};
use choc_core::power::{self, BatteryStatus};
use choc_core::radios::{self, BluetoothStatus};
use choc_core::{Event, brightness, windows_list};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, VecModel};

use crate::popups::{self, OpenCtx, PopupKind};
use crate::status;
use crate::{DeviceRow, QuickWindow, WifiRow};

/// A change coming from the core within this long after the user moved a slider is an echo of
/// that change: it would make the thumb jump back, so it is ignored.
const ECHO_WINDOW: Duration = Duration::from_millis(500);
/// Minimum gap between two slider writes to the core.
const WRITE_GAP: Duration = Duration::from_millis(60);
/// The Wi-Fi radio needs a moment before it can scan after being switched on.
const SCAN_AFTER_ENABLE: Duration = Duration::from_millis(1500);

// --- Pure logic ---------------------------------------------------------------------------------------

/// Windows power mode (the overlay scheme), cycled by its tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
  Efficiency,
  Balanced,
  Performance,
}

impl Mode {
  pub fn parse(s: &str) -> Mode {
    match s {
      "efficiency" => Mode::Efficiency,
      "performance" => Mode::Performance,
      _ => Mode::Balanced,
    }
  }

  /// The id the core takes.
  pub fn id(self) -> &'static str {
    match self {
      Mode::Efficiency => "efficiency",
      Mode::Balanced => "balanced",
      Mode::Performance => "performance",
    }
  }

  /// Index the window shows (its icon).
  pub fn index(self) -> i32 {
    match self {
      Mode::Efficiency => 0,
      Mode::Balanced => 1,
      Mode::Performance => 2,
    }
  }

  pub fn label(self) -> &'static str {
    match self {
      Mode::Efficiency => "Eficiência",
      Mode::Balanced => "Equilibrado",
      Mode::Performance => "Desempenho",
    }
  }

  pub fn next(self) -> Mode {
    match self {
      Mode::Efficiency => Mode::Balanced,
      Mode::Balanced => Mode::Performance,
      Mode::Performance => Mode::Efficiency,
    }
  }
}

/// A slider position (0..1, any float) as the level sent to the core: whole percent, clamped.
pub fn slider_level(v: f32) -> f32 {
  if !v.is_finite() {
    return 0.0;
  }
  (v.clamp(0.0, 1.0) * 100.0).round() / 100.0
}

/// Whole percent of a 0..1 level.
pub fn percent(level: f32) -> i32 {
  (level.clamp(0.0, 1.0) * 100.0).round() as i32
}

/// Name of the Wi-Fi tile: the network when connected to one, else "Wi-Fi".
pub fn wifi_label(net: &NetworkStatus) -> String {
  match (net.kind, net.ssid.as_deref()) {
    ("wifi", Some(s)) if !s.is_empty() => s.to_string(),
    _ => "Wi-Fi".to_string(),
  }
}

pub fn wifi_sub(net: &NetworkStatus) -> &'static str {
  if !net.wifi_enabled {
    "Desativado"
  } else if net.kind == "wifi" {
    if net.internet { "Conectado" } else { "Sem internet" }
  } else {
    "Desconectado"
  }
}

pub fn bluetooth_sub(bt: &BluetoothStatus) -> &'static str {
  if bt.enabled { "Ativado" } else { "Desativado" }
}

/// The footer text next to the battery percentage.
pub fn battery_text(b: &BatteryStatus) -> String {
  if !b.present {
    String::new()
  } else if b.charging {
    "Carregando".into()
  } else if b.plugged_in {
    "Conectado".into()
  } else if let Some(s) = b.seconds_left.filter(|s| *s > 0) {
    format!("{} restantes", status::format_duration(s))
  } else {
    String::new()
  }
}

/// What to hand the core as the password: nothing for open networks and the ones Windows already
/// has a profile for.
pub fn connect_password(net: &WifiNetwork, typed: &str) -> Option<String> {
  if net.known || !net.secured { None } else { Some(typed.to_string()) }
}

/// The message under a network that failed to connect.
pub fn error_text(e: &str) -> String {
  if e.trim().is_empty() { "Não foi possível conectar a esta rede.".to_string() } else { e.trim().to_string() }
}

/// Coalesces writes: `send` keeps only the latest value and a worker thread delivers it, at most
/// once per `gap` (the web's `useThrottled`, with a trailing write so the last value always lands).
pub(crate) struct Throttle {
  slot: Arc<Mutex<Slot>>,
  gap: Duration,
  write: fn(f32),
}

#[derive(Default)]
struct Slot {
  pending: Option<f32>,
  running: bool,
}

impl Throttle {
  pub(crate) fn new(gap: Duration, write: fn(f32)) -> Self {
    Throttle { slot: Arc::new(Mutex::new(Slot::default())), gap, write }
  }

  pub(crate) fn send(&self, v: f32) {
    {
      let mut s = self.slot.lock().unwrap();
      s.pending = Some(v);
      if s.running {
        return;
      }
      s.running = true;
    }
    let (slot, gap, write) = (self.slot.clone(), self.gap, self.write);
    let spawned = std::thread::Builder::new().name("choc-slider".into()).spawn(move || {
      loop {
        let next = {
          let mut s = slot.lock().unwrap();
          let n = s.pending.take();
          if n.is_none() {
            s.running = false;
          }
          n
        };
        let Some(v) = next else { break };
        write(v);
        std::thread::sleep(gap);
      }
    });
    if spawned.is_err() {
      self.slot.lock().unwrap().running = false;
    }
  }
}

// --- State and view -------------------------------------------------------------------------------------

#[derive(Default)]
struct State {
  net: NetworkStatus,
  bt: BluetoothStatus,
  /// `None`: no controllable display (the slider is hidden).
  bright: Option<f64>,
  mode: Option<Mode>,
  vol: VolumeInfo,
  battery: BatteryStatus,
  devices: Vec<AudioDevice>,
  networks: Vec<WifiNetwork>,
  /// Bumped to drop the result of a scan that was started before the page changed.
  scan_gen: u32,
  scanning: bool,
  vol_local: Option<Instant>,
  bright_local: Option<Instant>,
}

struct View {
  win: slint::Weak<QuickWindow>,
  wifi: Rc<VecModel<WifiRow>>,
  devices: Rc<VecModel<DeviceRow>>,
  st: RefCell<State>,
  vol_throttle: Throttle,
  bright_throttle: Throttle,
}

thread_local! {
  static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}

fn with_view<R>(f: impl FnOnce(&Rc<View>) -> R) -> Option<R> {
  VIEW.with(|v| v.borrow().clone()).map(|v| f(&v))
}

/// Runs `f` on the UI thread against the view.
fn on_ui(f: impl FnOnce(&Rc<View>) + Send + 'static) {
  let _ = slint::invoke_from_event_loop(move || {
    with_view(f);
  });
}

/// Runs blocking core work off the UI thread.
fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
  if let Err(e) = std::thread::Builder::new().name(format!("choc-quick-{name}")).spawn(f) {
    log::warn!("[quick] could not start {name}: {e}");
  }
}

fn recent(t: Option<Instant>) -> bool {
  t.is_some_and(|t| t.elapsed() < ECHO_WINDOW)
}

/// Everything `refresh_all` reads.
struct Fetched {
  net: NetworkStatus,
  bt: BluetoothStatus,
  bright: Option<f64>,
  mode: Mode,
  vol: VolumeInfo,
  battery: BatteryStatus,
  devices: Vec<AudioDevice>,
}

fn fetch_all() -> Fetched {
  Fetched {
    net: network::get_network_status(),
    bt: radios::get_bluetooth(),
    bright: brightness::get_brightness(),
    mode: Mode::parse(power::get_power_mode()),
    vol: media::get_volume(),
    battery: power::get_battery(),
    devices: audio::get_audio_devices(),
  }
}

fn refresh_all() {
  spawn("refresh", || {
    let f = fetch_all();
    on_ui(move |v| v.apply_fetched(f));
  });
}

impl View {
  fn apply_fetched(&self, f: Fetched) {
    {
      let mut st = self.st.borrow_mut();
      st.net = f.net;
      st.bt = f.bt;
      st.mode = Some(f.mode);
      st.battery = f.battery;
      st.devices = f.devices;
      if !recent(st.vol_local) {
        st.vol = f.vol;
      }
      if !recent(st.bright_local) {
        st.bright = f.bright;
      }
    }
    self.push_main();
    self.push_devices();
  }

  /// Main-page properties from the state.
  fn push_main(&self) {
    let Some(win) = self.win.upgrade() else { return };
    let st = self.st.borrow();
    let (kind, bars, warn) = status::net_icon(&st.net);
    win.set_wifi_available(st.net.wifi_available);
    win.set_wifi_enabled(st.net.wifi_enabled);
    win.set_wifi_label(wifi_label(&st.net).into());
    win.set_wifi_sub(wifi_sub(&st.net).into());
    win.set_net_kind(kind.into());
    win.set_net_bars(bars);
    win.set_net_warn(warn);
    win.set_bt_available(st.bt.available);
    win.set_bt_enabled(st.bt.enabled);
    win.set_bt_sub(bluetooth_sub(&st.bt).into());
    let mode = st.mode.unwrap_or(Mode::Balanced);
    win.set_mode(mode.index());
    win.set_mode_label(mode.label().into());
    win.set_has_brightness(st.bright.is_some());
    win.set_brightness(st.bright.unwrap_or(0.0) as f32);
    let pct = percent(st.vol.level) as u32;
    win.set_volume(st.vol.level);
    win.set_vol_muted(st.vol.muted);
    win.set_vol_waves(status::volume_waves(pct));
    win.set_battery_present(st.battery.present);
    win.set_battery_percent(st.battery.percent as i32);
    win.set_battery_charging(st.battery.charging);
    win.set_battery_text(battery_text(&st.battery).into());
  }

  fn push_wifi(&self) {
    let st = self.st.borrow();
    let rows: Vec<WifiRow> = st
      .networks
      .iter()
      .map(|n| WifiRow {
        ssid: SharedString::from(n.ssid.as_str()),
        bars: status::signal_bars(n.signal),
        secured: n.secured,
        connected: n.connected,
        known: n.known,
      })
      .collect();
    self.wifi.set_vec(rows);
    if let Some(win) = self.win.upgrade() {
      win.set_scanning(st.scanning);
    }
  }

  fn push_devices(&self) {
    let rows: Vec<DeviceRow> = self
      .st
      .borrow()
      .devices
      .iter()
      .map(|d| DeviceRow { id: d.id.as_str().into(), name: d.name.as_str().into(), is_default: d.is_default })
      .collect();
    self.devices.set_vec(rows);
  }

  // --- Events ---------------------------------------------------------------------------------------

  fn event(&self, ev: &Event) {
    match ev {
      Event::VolumeChanged(v) => {
        let mut st = self.st.borrow_mut();
        if recent(st.vol_local) {
          return;
        }
        st.vol = *v;
      }
      Event::NetworkChanged(n) => self.st.borrow_mut().net = n.clone(),
      Event::BatteryChanged(b) => self.st.borrow_mut().battery = *b,
      Event::BluetoothChanged(b) => self.st.borrow_mut().bt = *b,
      Event::BrightnessChanged(b) => {
        let mut st = self.st.borrow_mut();
        if recent(st.bright_local) {
          return;
        }
        st.bright = *b;
      }
      Event::AudioDevicesChanged(d) => {
        self.st.borrow_mut().devices = d.clone();
        self.push_devices();
        return;
      }
      _ => return,
    }
    self.push_main();
  }

  // --- Main page actions -----------------------------------------------------------------------------

  fn toggle_wifi(&self) {
    let enabled = {
      let mut st = self.st.borrow_mut();
      st.net.wifi_enabled = !st.net.wifi_enabled;
      st.net.wifi_enabled
    };
    self.push_main();
    spawn("wifi-radio", move || {
      if let Err(e) = network::set_wifi_enabled(enabled) {
        log::warn!("[quick] Wi-Fi radio: {e}");
        refresh_all();
      }
    });
  }

  fn toggle_bluetooth(&self) {
    let enabled = {
      let mut st = self.st.borrow_mut();
      st.bt.enabled = !st.bt.enabled;
      st.bt.enabled
    };
    self.push_main();
    spawn("bluetooth", move || {
      if let Err(e) = radios::set_bluetooth_enabled(enabled) {
        log::warn!("[quick] Bluetooth: {e}");
        refresh_all();
      }
    });
  }

  fn cycle_mode(&self) {
    let next = {
      let mut st = self.st.borrow_mut();
      let next = st.mode.unwrap_or(Mode::Balanced).next();
      st.mode = Some(next);
      next
    };
    self.push_main();
    spawn("power-mode", move || {
      if let Err(e) = power::set_power_mode(next.id().to_string()) {
        log::warn!("[quick] power mode: {e}");
        refresh_all();
      }
    });
  }

  fn volume_changed(&self, v: f32) {
    let level = slider_level(v);
    {
      let mut st = self.st.borrow_mut();
      st.vol.level = level;
      st.vol_local = Some(Instant::now());
    }
    self.push_main();
    self.vol_throttle.send(level);
  }

  fn brightness_changed(&self, v: f32) {
    let level = slider_level(v);
    {
      let mut st = self.st.borrow_mut();
      st.bright = Some(level as f64);
      st.bright_local = Some(Instant::now());
    }
    self.push_main();
    self.bright_throttle.send(level);
  }

  fn toggle_mute(&self) {
    let muted = {
      let mut st = self.st.borrow_mut();
      st.vol.muted = !st.vol.muted;
      st.vol_local = Some(Instant::now());
      st.vol.muted
    };
    self.push_main();
    spawn("mute", move || {
      let _ = media::set_muted(muted);
    });
  }

  // --- Navigation --------------------------------------------------------------------------------------

  fn navigate(&self, page: i32) {
    self.st.borrow_mut().scan_gen += 1;
    match page {
      1 => {
        self.push_wifi();
        if self.st.borrow().net.wifi_enabled {
          self.scan();
        }
      }
      2 => self.push_devices(),
      _ => {}
    }
  }

  // --- Wi-Fi page ----------------------------------------------------------------------------------------

  fn scan(&self) {
    let gen_now = {
      let mut st = self.st.borrow_mut();
      st.scan_gen += 1;
      st.scanning = true;
      st.scan_gen
    };
    self.push_wifi();
    spawn("scan", move || {
      let list = network::scan_wifi();
      on_ui(move |v| v.scan_done(gen_now, list));
    });
  }

  fn scan_done(&self, gen_now: u32, list: Vec<WifiNetwork>) {
    {
      let mut st = self.st.borrow_mut();
      if st.scan_gen != gen_now {
        return;
      }
      st.scanning = false;
      st.networks = list;
    }
    self.push_wifi();
  }

  fn enable_wifi(&self) {
    self.st.borrow_mut().net.wifi_enabled = true;
    self.push_main();
    spawn("wifi-radio", || {
      match network::set_wifi_enabled(true) {
        Ok(()) => on_ui(|_| {
          Timer::single_shot(SCAN_AFTER_ENABLE, || {
            with_view(|v| v.scan());
          });
        }),
        Err(e) => {
          log::warn!("[quick] Wi-Fi radio: {e}");
          refresh_all();
        }
      }
    });
  }

  fn set_busy(&self, ssid: &str, error: Option<String>) {
    if let Some(win) = self.win.upgrade() {
      win.set_busy_ssid(ssid.into());
      match error {
        Some(text) => {
          win.set_error_ssid(ssid.into());
          win.set_error_text(text.into());
        }
        None => win.set_error_ssid("".into()),
      }
    }
  }

  fn connect(&self, ssid: String, typed: String) {
    let Some(net) = self.st.borrow().networks.iter().find(|n| n.ssid == ssid).cloned() else { return };
    self.set_busy(&ssid, None);
    let password = connect_password(&net, &typed);
    spawn("connect", move || {
      let res = network::connect_wifi(ssid.clone(), password).map(|()| after_change());
      on_ui(move |v| v.change_done(&ssid, res));
    });
  }

  fn disconnect(&self, ssid: String) {
    self.set_busy(&ssid, None);
    spawn("disconnect", move || {
      let res = network::disconnect_wifi().map(|()| after_change());
      on_ui(move |v| v.change_done(&ssid, res));
    });
  }

  /// A connect or disconnect finished: collapse the row and take the new status and scan list, or
  /// show the error under the network.
  fn change_done(&self, ssid: &str, res: Result<(NetworkStatus, Vec<WifiNetwork>), String>) {
    match res {
      Ok((net, list)) => {
        {
          let mut st = self.st.borrow_mut();
          st.net = net;
          st.networks = list;
          st.scanning = false;
        }
        self.set_busy("", None);
        if let Some(win) = self.win.upgrade() {
          win.set_open_ssid("".into());
        }
        self.push_main();
        self.push_wifi();
      }
      Err(e) => self.set_busy(ssid, Some(error_text(&e))),
    }
  }

  // --- Audio page -------------------------------------------------------------------------------------------

  fn pick_device(&self, id: String) {
    for d in self.st.borrow_mut().devices.iter_mut() {
      d.is_default = d.id == id;
    }
    self.push_devices();
    spawn("audio-device", move || {
      if let Err(e) = audio::set_default_audio_device(id) {
        log::warn!("[quick] audio device: {e}");
        refresh_all();
      }
    });
  }
}

/// After a connect or disconnect: the new network status and a fresh scan.
fn after_change() -> (NetworkStatus, Vec<WifiNetwork>) {
  network::refresh_soon();
  (network::get_network_status(), network::scan_wifi())
}

fn write_volume(level: f32) {
  let _ = media::set_volume(level);
}

fn write_brightness(level: f32) {
  let _ = brightness::set_brightness(level as f64);
}

// --- Public API (UI thread) ----------------------------------------------------------------------------

/// Wires the window and reads the state once, so the first open already shows it. Call once at startup.
pub fn install(win: &QuickWindow) {
  let wifi = Rc::new(VecModel::<WifiRow>::default());
  let devices = Rc::new(VecModel::<DeviceRow>::default());
  win.set_networks(ModelRc::from(wifi.clone()));
  win.set_devices(ModelRc::from(devices.clone()));
  let view = Rc::new(View {
    win: win.as_weak(),
    wifi,
    devices,
    st: RefCell::new(State::default()),
    vol_throttle: Throttle::new(WRITE_GAP, write_volume),
    bright_throttle: Throttle::new(WRITE_GAP, write_brightness),
  });
  VIEW.with(|c| *c.borrow_mut() = Some(view));

  win.on_navigate(|p| {
    with_view(|v| v.navigate(p));
  });
  win.on_toggle_wifi(|| {
    with_view(|v| v.toggle_wifi());
  });
  win.on_toggle_bluetooth(|| {
    with_view(|v| v.toggle_bluetooth());
  });
  win.on_cycle_mode(|| {
    with_view(|v| v.cycle_mode());
  });
  win.on_brightness_changed(|x| {
    with_view(|v| v.brightness_changed(x));
  });
  win.on_volume_changed(|x| {
    with_view(|v| v.volume_changed(x));
  });
  win.on_toggle_mute(|| {
    with_view(|v| v.toggle_mute());
  });
  win.on_open_settings(|target| {
    let target = target.to_string();
    spawn("launch", move || {
      if let Err(e) = windows_list::launch(target) {
        log::warn!("[quick] launch failed: {e}");
      }
    });
    popups::hide(PopupKind::Quick, false);
  });
  win.on_rescan(|| {
    with_view(|v| v.scan());
  });
  win.on_enable_wifi(|| {
    with_view(|v| v.enable_wifi());
  });
  win.on_connect(|ssid, pw| {
    with_view(|v| v.connect(ssid.to_string(), pw.to_string()));
  });
  win.on_disconnect(|ssid| {
    with_view(|v| v.disconnect(ssid.to_string()));
  });
  win.on_pick_device(|id| {
    with_view(|v| v.pick_device(id.to_string()));
  });
  win.on_escape(|| popups::hide(PopupKind::Quick, false));
  // The page grew or shrank (sub-page, a network expanded): the window moves so it stays next to
  // the bar. The layout is read on the next turn of the loop, once it has settled.
  win.on_content_changed(|| {
    Timer::single_shot(Duration::ZERO, || popups::reposition(PopupKind::Quick));
  });

  refresh_all();
}

/// Forwards the core's events (the bar controller calls it for every one).
pub fn on_event(ev: &Event) {
  if matches!(
    ev,
    Event::VolumeChanged(_)
      | Event::NetworkChanged(_)
      | Event::BatteryChanged(_)
      | Event::BluetoothChanged(_)
      | Event::BrightnessChanged(_)
      | Event::AudioDevicesChanged(_)
  ) {
    with_view(|v| v.event(ev));
  }
}

pub fn prepare(_ctx: &OpenCtx) {
  with_view(|v| {
    v.st.borrow_mut().scan_gen += 1;
    v.push_main();
    v.push_devices();
    if let Some(win) = v.win.upgrade() {
      win.set_page(0);
      win.set_open_ssid("".into());
      win.set_busy_ssid("".into());
      win.set_error_ssid("".into());
    }
  });
}

pub fn after_show() {
  with_view(|v| {
    if let Some(win) = v.win.upgrade() {
      win.invoke_focus_panel();
    }
  });
  refresh_all();
}

pub fn hidden() {
  with_view(|v| v.st.borrow_mut().scan_gen += 1);
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::sync::atomic::{AtomicU32, Ordering};

  fn net(kind: &'static str, ssid: Option<&str>, enabled: bool, internet: bool) -> NetworkStatus {
    NetworkStatus {
      kind,
      ssid: ssid.map(String::from),
      signal: 60,
      wifi_available: true,
      wifi_enabled: enabled,
      internet,
    }
  }

  fn wifi(secured: bool, known: bool) -> WifiNetwork {
    WifiNetwork { ssid: "Casa".into(), signal: 70, secured, connected: false, known }
  }

  #[test]
  fn power_mode_cycles_through_all_three() {
    assert_eq!(Mode::Efficiency.next(), Mode::Balanced);
    assert_eq!(Mode::Balanced.next(), Mode::Performance);
    assert_eq!(Mode::Performance.next(), Mode::Efficiency);
    for m in [Mode::Efficiency, Mode::Balanced, Mode::Performance] {
      assert_eq!(Mode::parse(m.id()), m);
    }
    assert_eq!(Mode::parse("nonsense"), Mode::Balanced);
    assert_eq!(Mode::Efficiency.label(), "Eficiência");
    assert_eq!(Mode::Performance.index(), 2);
  }

  #[test]
  fn slider_levels_are_whole_percent_and_clamped() {
    assert_eq!(slider_level(0.504), 0.5);
    assert_eq!(slider_level(-0.3), 0.0);
    assert_eq!(slider_level(1.7), 1.0);
    assert_eq!(slider_level(f32::NAN), 0.0);
    assert_eq!(percent(0.499), 50);
    assert_eq!(percent(2.0), 100);
  }

  #[test]
  fn wifi_tile_text() {
    assert_eq!(wifi_label(&net("wifi", Some("Casa"), true, true)), "Casa");
    assert_eq!(wifi_label(&net("ethernet", Some("Casa"), true, true)), "Wi-Fi");
    assert_eq!(wifi_label(&net("wifi", None, true, true)), "Wi-Fi");
    assert_eq!(wifi_sub(&net("wifi", Some("Casa"), true, true)), "Conectado");
    assert_eq!(wifi_sub(&net("wifi", Some("Casa"), true, false)), "Sem internet");
    assert_eq!(wifi_sub(&net("none", None, true, false)), "Desconectado");
    assert_eq!(wifi_sub(&net("none", None, false, false)), "Desativado");
    assert_eq!(bluetooth_sub(&BluetoothStatus { available: true, enabled: true }), "Ativado");
  }

  #[test]
  fn battery_footer_text() {
    let b = BatteryStatus { present: true, percent: 50, charging: false, plugged_in: false, seconds_left: Some(5400), saver: false };
    assert_eq!(battery_text(&b), "1 h 30 min restantes");
    assert_eq!(battery_text(&BatteryStatus { charging: true, ..b }), "Carregando");
    assert_eq!(battery_text(&BatteryStatus { plugged_in: true, ..b }), "Conectado");
    assert_eq!(battery_text(&BatteryStatus { seconds_left: None, ..b }), "");
    assert_eq!(battery_text(&BatteryStatus { present: false, ..b }), "");
  }

  #[test]
  fn password_only_for_new_secured_networks() {
    assert_eq!(connect_password(&wifi(true, false), "segredo"), Some("segredo".to_string()));
    assert_eq!(connect_password(&wifi(true, true), "segredo"), None);
    assert_eq!(connect_password(&wifi(false, false), "segredo"), None);
  }

  #[test]
  fn connect_errors_have_a_fallback() {
    assert_eq!(error_text(""), "Não foi possível conectar a esta rede.");
    assert_eq!(error_text("  Senha incorreta \n"), "Senha incorreta");
  }

  #[test]
  fn throttle_delivers_the_last_value() {
    static LAST: AtomicU32 = AtomicU32::new(0);
    static CALLS: AtomicU32 = AtomicU32::new(0);
    fn write(v: f32) {
      LAST.store((v * 100.0) as u32, Ordering::SeqCst);
      CALLS.fetch_add(1, Ordering::SeqCst);
    }
    let t = Throttle::new(Duration::from_millis(30), write);
    for i in 1..=20 {
      t.send(i as f32 / 100.0);
    }
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(LAST.load(Ordering::SeqCst), 20);
    let calls = CALLS.load(Ordering::SeqCst);
    assert!((1..20).contains(&calls), "coalesced, got {calls} writes");
    // it keeps working after going idle
    t.send(0.5);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(LAST.load(Ordering::SeqCst), 50);
  }
}
