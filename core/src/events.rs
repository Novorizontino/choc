//! Typed events leaving the core. The host app subscribes once and forwards them to its UI
//! (the Tauri app emits them to the webviews, a native app drains them on its UI thread).
//! Before `subscribe` is called `emit` is a no-op.

use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender, channel};

use serde_json::Value;

use crate::audio::AudioDevice;
use crate::cast::CastDevice;
use crate::clipboard::ClipboardHistory;
use crate::media::{MediaInfo, VolumeInfo};
use crate::network::NetworkStatus;
use crate::notifications::Notification;
use crate::pinned::PinnedApp;
use crate::power::BatteryStatus;
use crate::radios::BluetoothStatus;
use crate::tray::TrayIcon;
use crate::windows_list::AppWindow;

#[derive(Clone)]
pub enum Event {
  AudioDevicesChanged(Vec<AudioDevice>),
  BatteryChanged(BatteryStatus),
  BluetoothChanged(BluetoothStatus),
  BrightnessChanged(Option<f64>),
  CastDevicesChanged(Vec<CastDevice>),
  /// For the clipboard popup only (see `target`).
  ClipboardChanged(ClipboardHistory),
  MediaChanged(Option<MediaInfo>),
  NetworkChanged(NetworkStatus),
  NotificationsChanged(Vec<Notification>),
  PinnedChanged(Vec<PinnedApp>),
  TaskbarHiddenChanged(bool),
  TrayChanged(Vec<TrayIcon>),
  VolumeChanged(VolumeInfo),
  WindowsChanged(Vec<AppWindow>),
}

fn json<T: serde::Serialize>(v: &T) -> Value {
  serde_json::to_value(v).unwrap_or(Value::Null)
}

impl Event {
  /// The event name the web frontend listens to.
  pub fn name(&self) -> &'static str {
    match self {
      Event::AudioDevicesChanged(_) => "audio-devices-changed",
      Event::BatteryChanged(_) => "battery-changed",
      Event::BluetoothChanged(_) => "bluetooth-changed",
      Event::BrightnessChanged(_) => "brightness-changed",
      Event::CastDevicesChanged(_) => "cast-devices-changed",
      Event::ClipboardChanged(_) => "clipboard-changed",
      Event::MediaChanged(_) => "media-changed",
      Event::NetworkChanged(_) => "network-changed",
      Event::NotificationsChanged(_) => "notifications-changed",
      Event::PinnedChanged(_) => "pinned-changed",
      Event::TaskbarHiddenChanged(_) => "taskbar-hidden-changed",
      Event::TrayChanged(_) => "tray-changed",
      Event::VolumeChanged(_) => "volume-changed",
      Event::WindowsChanged(_) => "windows-changed",
    }
  }

  /// The JSON payload the web frontend receives.
  pub fn payload(&self) -> Value {
    match self {
      Event::AudioDevicesChanged(v) => json(v),
      Event::BatteryChanged(v) => json(v),
      Event::BluetoothChanged(v) => json(v),
      Event::BrightnessChanged(v) => json(v),
      Event::CastDevicesChanged(v) => json(v),
      Event::ClipboardChanged(v) => json(v),
      Event::MediaChanged(v) => json(v),
      Event::NetworkChanged(v) => json(v),
      Event::NotificationsChanged(v) => json(v),
      Event::PinnedChanged(v) => json(v),
      Event::TaskbarHiddenChanged(v) => json(v),
      Event::TrayChanged(v) => json(v),
      Event::VolumeChanged(v) => json(v),
      Event::WindowsChanged(v) => json(v),
    }
  }

  /// `Some(window label)` when the event goes to one window only (all others are global).
  pub fn target(&self) -> Option<&'static str> {
    match self {
      Event::ClipboardChanged(_) => Some("clipboard"),
      _ => None,
    }
  }
}

static SENDER: OnceLock<Sender<Event>> = OnceLock::new();

/// Installs the (single) consumer and returns its receiver. Call once, before starting the
/// modules; a second call returns a receiver that never gets anything.
pub fn subscribe() -> Receiver<Event> {
  let (tx, rx) = channel();
  let _ = SENDER.set(tx);
  rx
}

pub(crate) fn emit(ev: Event) {
  if let Some(tx) = SENDER.get() {
    let _ = tx.send(ev);
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn names_and_payloads_match_the_frontend_contract() {
    let ev = Event::TaskbarHiddenChanged(true);
    assert_eq!(ev.name(), "taskbar-hidden-changed");
    assert_eq!(ev.payload(), serde_json::json!(true));

    let ev = Event::BrightnessChanged(Some(0.5));
    assert_eq!(ev.name(), "brightness-changed");
    assert_eq!(ev.payload(), serde_json::json!(0.5));
    assert_eq!(Event::BrightnessChanged(None).payload(), serde_json::Value::Null);

    let ev = Event::VolumeChanged(VolumeInfo { level: 0.25, muted: true });
    assert_eq!(ev.name(), "volume-changed");
    assert_eq!(ev.payload(), serde_json::json!({ "level": 0.25, "muted": true }));

    let ev = Event::TrayChanged(vec![TrayIcon { id: "1:2".into(), key: "exe:a.exe:2".into(), tooltip: "t".into(), icon: "data:".into() }]);
    assert_eq!(ev.name(), "tray-changed");
    assert_eq!(ev.payload(), serde_json::json!([{ "id": "1:2", "key": "exe:a.exe:2", "tooltip": "t", "icon": "data:" }]));
  }

  #[test]
  fn only_the_clipboard_event_is_targeted() {
    assert_eq!(Event::TaskbarHiddenChanged(false).target(), None);
    let empty = crate::clipboard::empty_history();
    assert_eq!(Event::ClipboardChanged(empty).target(), Some("clipboard"));
  }
}
