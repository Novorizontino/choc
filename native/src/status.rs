//! Status icons logic (src/quick/useStatus.ts, src/bar/StatusGroup.tsx): signal bars, speaker
//! waves, durations and the tooltip text.

use choc_core::media::VolumeInfo;
use choc_core::network::NetworkStatus;
use choc_core::power::BatteryStatus;

pub fn signal_bars(signal: u32) -> i32 {
  match signal {
    0 => 0,
    75.. => 4,
    50.. => 3,
    25.. => 2,
    _ => 1,
  }
}

/// 0..=3 waves for a volume percentage.
pub fn volume_waves(pct: u32) -> i32 {
  match pct {
    0 => 0,
    1..=33 => 1,
    34..=66 => 2,
    _ => 3,
  }
}

pub fn format_duration(sec: u32) -> String {
  let m = ((sec as f64 / 60.0).round() as u32).max(1);
  let (h, r) = (m / 60, m % 60);
  if h == 0 {
    format!("{r} min")
  } else if r == 0 {
    format!("{h} h")
  } else {
    format!("{h} h {r} min")
  }
}

/// Volume after one wheel notch (+-2 %), rounded to whole percent and clamped.
pub fn wheel_volume(level: f32, delta_y: f32) -> f32 {
  let step = if delta_y > 0.0 { 0.02 } else { -0.02 };
  (((level + step) * 100.0).round() / 100.0).clamp(0.0, 1.0)
}

/// What the network icon shows: (kind, bars, warn).
pub fn net_icon(net: &NetworkStatus) -> (&'static str, i32, bool) {
  match net.kind {
    "ethernet" => ("ethernet", 0, !net.internet),
    "wifi" => ("wifi", signal_bars(net.signal), !net.internet),
    _ => ("none", 0, false),
  }
}

pub fn tooltip(net: &NetworkStatus, volume: &VolumeInfo, battery: &BatteryStatus) -> String {
  let net_tip = match net.kind {
    "ethernet" if net.internet => "Ethernet".to_string(),
    "ethernet" => "Ethernet, sem internet".to_string(),
    "wifi" => format!("{}{}", net.ssid.as_deref().unwrap_or("Wi-Fi"), if net.internet { "" } else { " (sem internet)" }),
    _ => "Desconectado".to_string(),
  };
  let pct = (volume.level * 100.0).round() as u32;
  let vol_tip = format!("Volume {}", if volume.muted { "silenciado".to_string() } else { format!("{pct}%") });
  let mut lines = vec![net_tip, vol_tip];
  if battery.present {
    let mut b = format!("Bateria {}%", battery.percent);
    if battery.charging {
      b += ", carregando";
    } else if battery.plugged_in {
      b += ", conectada";
    } else if let Some(s) = battery.seconds_left.filter(|s| *s > 0) {
      b += &format!(", {} restantes", format_duration(s));
    }
    lines.push(b);
  }
  lines.join("\n")
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn bars_and_waves() {
    assert_eq!([0, 1, 24, 25, 49, 50, 74, 75, 100].map(signal_bars), [0, 1, 1, 2, 2, 3, 3, 4, 4]);
    assert_eq!([0, 1, 33, 34, 66, 67, 100].map(volume_waves), [0, 1, 1, 2, 2, 3, 3]);
  }

  #[test]
  fn durations() {
    assert_eq!(format_duration(10), "1 min");
    assert_eq!(format_duration(45 * 60), "45 min");
    assert_eq!(format_duration(2 * 3600), "2 h");
    assert_eq!(format_duration(2 * 3600 + 5 * 60), "2 h 5 min");
  }

  #[test]
  fn wheel_steps_and_clamps() {
    assert_eq!(wheel_volume(0.5, 120.0), 0.52);
    assert_eq!(wheel_volume(0.5, -120.0), 0.48);
    assert_eq!(wheel_volume(0.99, 120.0), 1.0);
    assert_eq!(wheel_volume(0.01, -120.0), 0.0);
  }

  fn net(kind: &'static str, internet: bool) -> NetworkStatus {
    NetworkStatus { kind, ssid: Some("Casa".into()), signal: 80, wifi_available: true, wifi_enabled: true, internet }
  }

  #[test]
  fn network_icon_and_tooltip() {
    assert_eq!(net_icon(&net("wifi", true)), ("wifi", 4, false));
    assert_eq!(net_icon(&net("ethernet", false)), ("ethernet", 0, true));
    assert_eq!(net_icon(&net("none", false)), ("none", 0, false));
    let bat = BatteryStatus { present: true, percent: 80, charging: false, plugged_in: false, seconds_left: Some(5400), saver: false };
    let tip = tooltip(&net("wifi", false), &VolumeInfo { level: 0.4, muted: false }, &bat);
    assert_eq!(tip, "Casa (sem internet)\nVolume 40%\nBateria 80%, 1 h 30 min restantes");
    let tip = tooltip(&net("none", false), &VolumeInfo { level: 0.4, muted: true }, &BatteryStatus { present: false, ..bat });
    assert_eq!(tip, "Desconectado\nVolume silenciado");
  }
}
