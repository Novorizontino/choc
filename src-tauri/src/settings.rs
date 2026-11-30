//! User settings: stored in settings.json next to pinned.json, applied to the native windows and
//! broadcast to every webview as `settings-changed`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, RwLock};

use serde::{Deserialize, Serialize};
use tauri::window::{Effect, EffectsBuilder};
use tauri::{AppHandle, Emitter, Manager};

/// Windows whose native material follows the `material` setting.
pub const GLASS_WINDOWS: [&str; 10] =
  ["bar", "tray", "launcher", "center", "settings", "quick", "project", "cast", "clipboard", "powermenu"];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
  pub accent: String,
  pub tint_opacity: f64,
  pub accent_tint: f64,
  pub material: String,
  pub theme: String,
  pub bar_height: f64,
  pub app_alignment: String,
  pub show_search_button: bool,
  pub show_task_view_button: bool,
  pub show_taskbar_toggle: bool,
  pub clock24h: bool,
  pub clock_seconds: bool,
  pub show_date: bool,
  pub replace_start_menu: bool,
  pub replace_search: bool,
  pub replace_notifications: bool,
  pub web_search: String,
  pub replace_quick_settings: bool,
  pub show_battery_percent: bool,
  pub replace_project_menu: bool,
  pub replace_power_menu: bool,
  pub replace_cast_menu: bool,
  pub replace_clipboard: bool,
  pub gel_refraction: f64,
  pub gel_blur: f64,
  pub bar_position: String,
  pub bar_all_monitors: bool,
  pub bar_auto_hide: bool,
}

impl Default for Settings {
  fn default() -> Self {
    Self {
      accent: "#8e8e93".into(),
      tint_opacity: 0.6,
      accent_tint: 0.45,
      material: "gel".into(),
      theme: "dark".into(),
      bar_height: 36.0,
      app_alignment: "center".into(),
      show_search_button: false,
      show_task_view_button: true,
      show_taskbar_toggle: true,
      clock24h: false,
      clock_seconds: false,
      show_date: true,
      replace_start_menu: true,
      replace_search: true,
      replace_notifications: true,
      web_search: "google".into(),
      replace_quick_settings: true,
      show_battery_percent: true,
      replace_project_menu: true,
      replace_power_menu: true,
      replace_cast_menu: true,
      replace_clipboard: true,
      gel_refraction: 0.6,
      gel_blur: 0.3,
      bar_position: "top".into(),
      bar_all_monitors: true,
      bar_auto_hide: false,
    }
  }
}

fn one_of(value: &str, allowed: &[&str], fallback: &str) -> String {
  if allowed.contains(&value) { value.to_string() } else { fallback.to_string() }
}

fn unit(v: f64, fallback: f64) -> f64 {
  if v.is_finite() { v.clamp(0.0, 1.0) } else { fallback }
}

impl Settings {
  /// Clamps numbers and replaces unknown enum values with the defaults.
  fn sanitized(mut self) -> Self {
    let d = Settings::default();
    let accent = self.accent.trim().to_ascii_lowercase();
    let hex = accent.strip_prefix('#').unwrap_or(&accent);
    self.accent = match hex.len() {
      6 if hex.chars().all(|c| c.is_ascii_hexdigit()) => format!("#{hex}"),
      3 if hex.chars().all(|c| c.is_ascii_hexdigit()) => {
        format!("#{}", hex.chars().flat_map(|c| [c, c]).collect::<String>())
      }
      _ => d.accent.clone(),
    };
    self.tint_opacity = unit(self.tint_opacity, d.tint_opacity);
    self.accent_tint = unit(self.accent_tint, d.accent_tint);
    self.gel_refraction = unit(self.gel_refraction, d.gel_refraction);
    self.gel_blur = unit(self.gel_blur, d.gel_blur);
    self.bar_height =
      if self.bar_height.is_finite() { self.bar_height.round().clamp(32.0, 56.0) } else { d.bar_height };
    self.material = one_of(&self.material, &["acrylic", "mica", "blur", "none", "gel"], &d.material);
    self.theme = one_of(&self.theme, &["auto", "dark", "light"], &d.theme);
    self.app_alignment = one_of(&self.app_alignment, &["left", "center"], &d.app_alignment);
    self.bar_position = one_of(&self.bar_position, &["top", "bottom", "left", "right"], &d.bar_position);
    self.web_search = one_of(&self.web_search, &["google", "bing", "duckduckgo"], &d.web_search);
    self
  }
}

static SETTINGS: LazyLock<RwLock<Settings>> = LazyLock::new(|| {
  let s = load();
  publish_flags(&s);
  RwLock::new(s)
});

// Lock-free copies read by the keyboard hook and the AppBar code.
static REPLACE_START: AtomicBool = AtomicBool::new(true);
static REPLACE_SEARCH: AtomicBool = AtomicBool::new(true);
static REPLACE_NOTIFICATIONS: AtomicBool = AtomicBool::new(true);
static REPLACE_QUICK: AtomicBool = AtomicBool::new(true);
static REPLACE_PROJECT: AtomicBool = AtomicBool::new(true);
static REPLACE_POWER: AtomicBool = AtomicBool::new(true);
static REPLACE_CAST: AtomicBool = AtomicBool::new(true);
static REPLACE_CLIPBOARD: AtomicBool = AtomicBool::new(true);
static BAR_HEIGHT: AtomicU32 = AtomicU32::new(40);
static BAR_EDGE: AtomicU32 = AtomicU32::new(EDGE_TOP);
static BAR_ALL_MONITORS: AtomicBool = AtomicBool::new(false);
static BAR_AUTO_HIDE: AtomicBool = AtomicBool::new(false);

/// Screen edges, with the values of the shell's ABE_* constants.
pub const EDGE_LEFT: u32 = 0;
pub const EDGE_TOP: u32 = 1;
pub const EDGE_RIGHT: u32 = 2;
pub const EDGE_BOTTOM: u32 = 3;

fn edge_of(position: &str) -> u32 {
  match position {
    "left" => EDGE_LEFT,
    "right" => EDGE_RIGHT,
    "bottom" => EDGE_BOTTOM,
    _ => EDGE_TOP,
  }
}

fn publish_flags(s: &Settings) {
  REPLACE_START.store(s.replace_start_menu, Ordering::SeqCst);
  REPLACE_SEARCH.store(s.replace_search, Ordering::SeqCst);
  REPLACE_NOTIFICATIONS.store(s.replace_notifications, Ordering::SeqCst);
  REPLACE_QUICK.store(s.replace_quick_settings, Ordering::SeqCst);
  REPLACE_PROJECT.store(s.replace_project_menu, Ordering::SeqCst);
  REPLACE_POWER.store(s.replace_power_menu, Ordering::SeqCst);
  REPLACE_CAST.store(s.replace_cast_menu, Ordering::SeqCst);
  REPLACE_CLIPBOARD.store(s.replace_clipboard, Ordering::SeqCst);
  BAR_HEIGHT.store(s.bar_height as u32, Ordering::SeqCst);
  BAR_EDGE.store(edge_of(&s.bar_position), Ordering::SeqCst);
  BAR_ALL_MONITORS.store(s.bar_all_monitors, Ordering::SeqCst);
  BAR_AUTO_HIDE.store(s.bar_auto_hide, Ordering::SeqCst);
}

fn path() -> std::path::PathBuf {
  crate::config_dir().join("settings.json")
}

fn load() -> Settings {
  std::fs::read_to_string(path())
    .ok()
    .and_then(|text| serde_json::from_str::<Settings>(&text).ok())
    .unwrap_or_default()
    .sanitized()
}

fn save(s: &Settings) -> Result<(), String> {
  let text = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
  let tmp = path().with_extension("json.tmp");
  std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
  std::fs::rename(&tmp, path()).map_err(|e| e.to_string())
}

pub fn current() -> Settings {
  SETTINGS.read().unwrap().clone()
}

/// Forces the settings to load (and the atomics to be filled) at startup.
pub fn init() {
  LazyLock::force(&SETTINGS);
}

pub fn replace_start() -> bool {
  REPLACE_START.load(Ordering::SeqCst)
}
pub fn replace_search() -> bool {
  REPLACE_SEARCH.load(Ordering::SeqCst)
}
pub fn replace_notifications() -> bool {
  REPLACE_NOTIFICATIONS.load(Ordering::SeqCst)
}
pub fn replace_quick() -> bool {
  REPLACE_QUICK.load(Ordering::SeqCst)
}
pub fn replace_project() -> bool {
  REPLACE_PROJECT.load(Ordering::SeqCst)
}
pub fn replace_power() -> bool {
  REPLACE_POWER.load(Ordering::SeqCst)
}
pub fn replace_cast() -> bool {
  REPLACE_CAST.load(Ordering::SeqCst)
}
pub fn replace_clipboard() -> bool {
  REPLACE_CLIPBOARD.load(Ordering::SeqCst)
}
/// Logical bar height (32..56).
pub fn bar_height() -> f64 {
  BAR_HEIGHT.load(Ordering::SeqCst) as f64
}

/// Edge the bars dock to (`EDGE_*`, i.e. ABE_*).
pub fn bar_edge() -> u32 {
  BAR_EDGE.load(Ordering::SeqCst)
}
pub fn bar_all_monitors() -> bool {
  BAR_ALL_MONITORS.load(Ordering::SeqCst)
}
pub fn bar_auto_hide() -> bool {
  BAR_AUTO_HIDE.load(Ordering::SeqCst)
}

/// Every window whose material follows the setting: the fixed ones plus the secondary bars.
pub fn glass_windows(app: &AppHandle) -> Vec<tauri::WebviewWindow> {
  let mut list: Vec<tauri::WebviewWindow> =
    GLASS_WINDOWS.iter().filter_map(|label| app.get_webview_window(label)).collect();
  list.extend(app.webview_windows().into_iter().filter(|(l, _)| crate::appbar::is_secondary_label(l)).map(|(_, w)| w));
  list
}

/// The native effects for a material ('gel' and 'none' have none).
pub fn material_effects(material: &str) -> Option<tauri::utils::config::WindowEffectsConfig> {
  match material {
    "acrylic" => Some(EffectsBuilder::new().effect(Effect::Acrylic).build()),
    "mica" => Some(EffectsBuilder::new().effect(Effect::Mica).build()),
    "blur" => Some(EffectsBuilder::new().effect(Effect::Blur).build()),
    _ => None,
  }
}

static GEL_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sets a Choc window's capture affinity for the current material: excluded from capture while
/// the gel is on (so the backdrop capture sees what is behind it), normal otherwise. Call on
/// visible windows, or on a hidden one immediately before showing it.
pub fn sync_affinity(w: &tauri::WebviewWindow) {
  use windows::Win32::Foundation::HWND;
  use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE};
  let Ok(h) = w.hwnd() else { return };
  let affinity = if GEL_ACTIVE.load(Ordering::SeqCst) { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
  // WDA_EXCLUDEFROMCAPTURE needs Windows 10 2004+; without it the gel shows Choc itself.
  if let Err(e) = unsafe { SetWindowDisplayAffinity(HWND(h.0), affinity) } {
    log::warn!("SetWindowDisplayAffinity on {} failed: {e}", w.label());
  }
}

/// Applies the native material to every Choc window. 'gel' has no native material: the windows
/// are excluded from screen capture and the backdrop service streams what is behind them.
pub fn apply_material(app: &AppHandle, material: &str) {
  let gel = material == "gel";
  GEL_ACTIVE.store(gel, Ordering::SeqCst);
  let effects = material_effects(material);
  for w in glass_windows(app) {
    if let Err(e) = w.set_effects(effects.clone()) {
      log::warn!("set_effects({material}) on {} failed: {e}", w.label());
    }
    // Only visible windows get their capture affinity changed now. Changing it on a hidden
    // window leaves DWM drawing that window's last frame as a ghost on screen (seen live after
    // switching gel -> none). Hidden windows are synced right before they are shown.
    if w.is_visible().unwrap_or(false) {
      sync_affinity(&w);
    }
  }
  if gel {
    crate::backdrop::start(app);
  } else {
    crate::backdrop::stop();
  }
}

#[tauri::command]
pub fn get_settings() -> Settings {
  current()
}

#[tauri::command]
pub fn set_settings(app: AppHandle, settings: Settings) -> Result<Settings, String> {
  let new = settings.sanitized();
  let old = current();
  save(&new)?;
  *SETTINGS.write().unwrap() = new.clone();
  publish_flags(&new);
  if old.material != new.material {
    apply_material(&app, &new.material);
  }
  if old.bar_all_monitors != new.bar_all_monitors {
    crate::appbar::request_sync();
  }
  if old.bar_height != new.bar_height || old.bar_position != new.bar_position || old.bar_auto_hide != new.bar_auto_hide {
    crate::appbar::request_redock();
  }
  if old.bar_auto_hide != new.bar_auto_hide {
    crate::autohide::announce_all();
  }
  let _ = app.emit("settings-changed", new.clone());
  crate::backdrop::refresh_soon();
  Ok(new)
}

#[tauri::command]
pub fn open_settings(app: AppHandle) -> Result<(), String> {
  let Some(w) = crate::lazy::get_or_create(&app, crate::popups::SETTINGS, |app| {
    let _ = open_settings(app.clone());
  }) else {
    return Ok(());
  };
  crate::lazy::normal(&w);
  if w.is_minimized().unwrap_or(false) {
    let _ = w.unminimize();
  }
  sync_affinity(&w);
  w.show().map_err(|e| e.to_string())?;
  crate::backdrop::refresh_soon();
  let _ = w.set_focus();
  if let Ok(h) = w.hwnd() {
    crate::windows_list::force_foreground(windows::Win32::Foundation::HWND(h.0));
  }
  Ok(())
}
