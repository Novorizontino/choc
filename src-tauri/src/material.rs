//! Applies the `material` setting to the native windows (acrylic / mica / blur / gel), and the
//! settings window. The settings model itself lives in `choc_core::settings`.

use std::sync::atomic::Ordering;

use tauri::window::{Effect, EffectsBuilder};
use tauri::{AppHandle, Manager};

/// Windows whose native material follows the `material` setting.
pub const GLASS_WINDOWS: [&str; 10] =
  ["bar", "tray", "launcher", "center", "settings", "quick", "project", "cast", "clipboard", "powermenu"];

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
