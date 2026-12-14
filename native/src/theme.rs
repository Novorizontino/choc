//! Settings -> design tokens (the Rust half of src/settings/useSettings.ts `applyTheme`). The
//! colours are written to the `Theme` global of every window. Mixing is done in sRGB, which is
//! close to the web's oklch mixes for these small accent shares.

use choc_core::settings::Settings;

/// Straight-alpha colour, each channel 0..=255.
pub type Rgba = [f32; 4];

#[derive(Clone, Debug, PartialEq)]
pub struct Colors {
  pub dark: bool,
  pub accent: Rgba,
  pub accent_strong: Rgba,
  /// Text on an accent fill (src/settings/contrast.ts `onAccent`).
  pub on_accent: Rgba,
  pub tint: Rgba,
  pub panel_tint: Rgba,
  pub text: Rgba,
  pub muted: Rgba,
  pub line: Rgba,
  pub hover: Rgba,
  pub active: Rgba,
  pub edge: Rgba,
  pub warn: Rgba,
}

pub fn parse_hex(s: &str) -> Option<[f32; 3]> {
  let h = s.trim().strip_prefix('#')?;
  if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
    return None;
  }
  let v = u32::from_str_radix(h, 16).ok()?;
  Some([((v >> 16) & 255) as f32, ((v >> 8) & 255) as f32, (v & 255) as f32])
}

/// OKLab lightness (0..1) of an sRGB colour (0..=255 channels).
pub fn oklab_l(c: [f32; 3]) -> f32 {
  let lin = |v: f32| {
    let c = v / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
  };
  let (r, g, b) = (lin(c[0]), lin(c[1]), lin(c[2]));
  let l = (0.412_221_47 * r + 0.536_332_5 * g + 0.051_445_995 * b).cbrt();
  let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
  let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
  0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
  [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// CSS `color-mix(in srgb, a pct%, b)`: premultiplied mix of two straight-alpha colours.
fn mix(a: Rgba, pct: f32, b: Rgba) -> Rgba {
  let (wa, wb) = (pct * a[3] / 255.0, (1.0 - pct) * b[3] / 255.0);
  let alpha = wa + wb;
  if alpha <= 0.0 {
    return [0.0; 4];
  }
  let ch = |i: usize| (a[i] * wa + b[i] * wb) / alpha;
  [ch(0), ch(1), ch(2), (pct * a[3] + (1.0 - pct) * b[3]).clamp(0.0, 255.0)]
}

const WHITE: [f32; 3] = [255.0, 255.0, 255.0];
const BLACK: [f32; 3] = [0.0, 0.0, 0.0];

fn rgba(c: [f32; 3], alpha: f32) -> Rgba {
  [c[0], c[1], c[2], (alpha * 255.0).clamp(0.0, 255.0)]
}

/// The accent as the controls draw it (toggles, selections, indicators): the chosen colour,
/// moved towards white on a dark theme (black on a light one) until it stands out from the
/// panels. A near-black accent such as the default #0f0f0f still tints the bar with itself, but
/// its controls are a grey that can be seen on it.
fn legible(accent: [f32; 3], dark: bool) -> [f32; 3] {
  let (toward, ok): ([f32; 3], fn(f32) -> bool) = if dark { (WHITE, |l| l >= 0.55) } else { (BLACK, |l| l <= 0.8) };
  (0..=20).map(|i| lerp3(accent, toward, i as f32 * 0.05)).find(|c| ok(oklab_l(*c))).unwrap_or(toward)
}

pub fn derive(s: &Settings, dark: bool) -> Colors {
  let chosen = parse_hex(&s.accent).unwrap_or([15.0, 15.0, 15.0]);
  // `chosen` tints the surfaces; `accent3` is what the controls draw.
  let accent3 = legible(chosen, dark);
  let accent = rgba(accent3, 1.0);
  let (base, white_hi) = if dark { ([24.0, 27.0, 33.0], WHITE) } else { ([248.0, 250.0, 252.0], WHITE) };
  let tinted = lerp3(base, chosen, s.accent_tint.clamp(0.0, 1.0) as f32);
  let opacity = s.tint_opacity.clamp(0.0, 1.0) as f32;
  let panel = (opacity + 0.2).min(1.0);
  let (hover, active) = if dark {
    (mix(accent, 0.22, rgba(white_hi, 0.08)), mix(accent, 0.34, rgba(white_hi, 0.10)))
  } else {
    (mix(accent, 0.16, rgba(white_hi, 0.40)), mix(accent, 0.26, rgba(white_hi, 0.55)))
  };
  let toward = if dark { WHITE } else { BLACK };
  let strong = lerp3(accent3, toward, 0.18);
  Colors {
    dark,
    accent,
    accent_strong: rgba(strong, 1.0),
    on_accent: if oklab_l(accent3) > 0.68 { rgba([20.0, 24.0, 36.0], 1.0) } else { rgba([252.0, 252.0, 252.0], 1.0) },
    tint: rgba(tinted, opacity),
    panel_tint: rgba(tinted, panel),
    text: if dark { rgba([245.0, 246.0, 248.0], 1.0) } else { rgba([24.0, 27.0, 33.0], 1.0) },
    muted: if dark { rgba([188.0, 192.0, 202.0], 1.0) } else { rgba([84.0, 90.0, 102.0], 1.0) },
    line: if dark { rgba(WHITE, 0.10) } else { rgba([24.0, 27.0, 33.0], 0.12) },
    hover,
    active,
    edge: if dark { rgba(WHITE, 0.36) } else { rgba(WHITE, 0.95) },
    warn: if dark { rgba([245.0, 176.0, 46.0], 1.0) } else { rgba([213.0, 98.0, 43.0], 1.0) },
  }
}

/// Dark or light for `settings.theme` ("auto" follows the system app theme).
pub fn is_dark(setting: &str, system_dark: bool) -> bool {
  match setting {
    "light" => false,
    "auto" => system_dark,
    _ => true,
  }
}

/// `AppsUseLightTheme` from the registry; dark if it cannot be read.
pub fn system_prefers_dark() -> bool {
  use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
  use windows::core::w;
  let mut value = 0u32;
  let mut size = size_of::<u32>() as u32;
  let r = unsafe {
    RegGetValueW(
      HKEY_CURRENT_USER,
      w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
      w!("AppsUseLightTheme"),
      RRF_RT_REG_DWORD,
      None,
      Some(&mut value as *mut u32 as *mut _),
      Some(&mut size),
    )
  };
  !(r.is_ok() && value == 1)
}

pub fn color(c: Rgba) -> slint::Color {
  slint::Color::from_argb_u8(c[3].round() as u8, c[0].round() as u8, c[1].round() as u8, c[2].round() as u8)
}

/// Writes the tokens to a window's `Theme` global (each window has its own copy of a global),
/// with Windows' animation setting (`motion`).
macro_rules! apply_colors {
  ($win:expr, $theme:ty, $c:expr, $bar_h:expr) => {{
    use $crate::theme::color;
    let t = $win.global::<$theme>();
    let c: &$crate::theme::Colors = $c;
    t.set_bar_h($bar_h);
    t.set_light(!c.dark);
    t.set_accent(color(c.accent));
    t.set_accent_strong(color(c.accent_strong));
    t.set_on_accent(color(c.on_accent));
    t.set_tint(color(c.tint));
    t.set_panel_tint(color(c.panel_tint));
    t.set_text(color(c.text));
    t.set_muted(color(c.muted));
    t.set_line(color(c.line));
    t.set_hover(color(c.hover));
    t.set_active(color(c.active));
    t.set_edge(color(c.edge));
    t.set_warn(color(c.warn));
    t.set_motion($crate::motion::enabled());
  }};
}
pub(crate) use apply_colors;

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_near_black_accent_keeps_its_controls_visible() {
    let s = Settings { accent: "#0f0f0f".into(), ..Settings::default() };
    // Dark theme: the controls turn to a grey, the bar's tint still goes towards the black.
    let d = derive(&s, true);
    assert!(oklab_l([d.accent[0], d.accent[1], d.accent[2]]) >= 0.55);
    assert!(d.tint[0] < 24.0);
    // Light theme: black stands out as it is.
    assert_eq!(&derive(&s, false).accent[..3], &[15.0, 15.0, 15.0]);
    // A colour that already stands out is left alone, and a near-white one darkens on light.
    assert_eq!(&derive(&Settings { accent: "#3b82f6".into(), ..Settings::default() }, true).accent[..3], &[59.0, 130.0, 246.0]);
    let w = derive(&Settings { accent: "#ffffff".into(), ..Settings::default() }, false);
    assert!(oklab_l([w.accent[0], w.accent[1], w.accent[2]]) <= 0.8);
  }

  #[test]
  fn text_on_accent_follows_the_accent_lightness() {
    assert!(oklab_l([255.0, 255.0, 255.0]) > 0.99);
    assert!(oklab_l([0.0, 0.0, 0.0]) < 0.01);
    let light = derive(&Settings { accent: "#ffe08a".into(), ..Settings::default() }, true);
    let dark = derive(&Settings { accent: "#1d4ed8".into(), ..Settings::default() }, true);
    assert!(light.on_accent[0] < 60.0);
    assert!(dark.on_accent[0] > 200.0);
  }

  #[test]
  fn parses_hex() {
    assert_eq!(parse_hex("#8e8e93"), Some([142.0, 142.0, 147.0]));
    assert_eq!(parse_hex("8e8e93"), None);
    assert_eq!(parse_hex("#12345"), None);
    assert_eq!(parse_hex("#gggggg"), None);
  }

  #[test]
  fn tint_follows_opacity_and_accent_share() {
    let mut s = Settings { accent: "#ff0000".into(), tint_opacity: 0.5, accent_tint: 0.0, ..Settings::default() };
    let c = derive(&s, true);
    assert_eq!(c.tint[3].round(), 128.0);
    assert_eq!(c.tint[0], 24.0); // no accent share: the dark base
    s.accent_tint = 1.0;
    let c = derive(&s, true);
    assert_eq!(c.tint[0], 255.0);
    assert_eq!(c.tint[1], 0.0);
    // panels are 20 points denser, capped at 1
    s.tint_opacity = 0.9;
    assert_eq!(derive(&s, true).panel_tint[3], 255.0);
  }

  #[test]
  fn light_and_dark_text_differ_and_mix_is_translucent() {
    let s = Settings::default();
    let (d, l) = (derive(&s, true), derive(&s, false));
    assert!(d.text[0] > 200.0 && l.text[0] < 60.0);
    assert!(d.hover[3] > 0.0 && d.hover[3] < d.active[3]);
  }

  #[test]
  fn theme_setting_resolution() {
    assert!(is_dark("dark", false));
    assert!(!is_dark("light", true));
    assert!(is_dark("auto", true));
    assert!(!is_dark("auto", false));
  }
}
