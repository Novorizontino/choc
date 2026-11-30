//! `#[tauri::command]` wrappers around the plain functions of `choc_core`. Command names,
//! argument names and return types are the contract with `src/shell.ts`. Anything that blocks
//! runs on Tauri's blocking pool (`blocking`), like the old async commands did.

use choc_core::audio::{self, AudioDevice};
use choc_core::cast::{self, CastDevice};
use choc_core::clipboard::{self, ClipboardHistory};
use choc_core::launcher::{self, FileItem, LaunchItem};
use choc_core::media::{self, MediaInfo, VolumeInfo};
use choc_core::network::{self, NetworkStatus, WifiNetwork};
use choc_core::notifications::{self, Notification};
use choc_core::pinned::{self, PinnedApp};
use choc_core::power::{self, BatteryStatus};
use choc_core::radios::{self, BluetoothStatus};
use choc_core::settings::{self, Settings};
use choc_core::tray::{self, TrayIcon};
use choc_core::windows_list::{self, AppWindow};
use choc_core::{brightness, display, icons, powermenu, taskbar};
use tauri::{AppHandle, Emitter};

/// Runs blocking work on Tauri's blocking pool; `None` if the worker panicked.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
  tauri::async_runtime::spawn_blocking(f).await.ok()
}

// --- windows / pinned / tray / icons -----------------------------------------------------------

#[tauri::command]
pub async fn get_windows() -> Vec<AppWindow> {
  blocking(windows_list::get_windows).await.unwrap_or_default()
}

#[tauri::command]
pub fn toggle_window(hwnd: isize) -> Result<(), String> {
  windows_list::toggle_window(hwnd)
}

#[tauri::command]
pub fn focus_window(hwnd: isize) {
  windows_list::focus_window(hwnd)
}

#[tauri::command]
pub fn minimize_window(hwnd: isize) {
  windows_list::minimize_window(hwnd)
}

#[tauri::command]
pub fn close_window(hwnd: isize) {
  windows_list::close_window(hwnd)
}

#[tauri::command]
pub async fn launch(target: String) -> Result<(), String> {
  blocking(move || windows_list::launch(target)).await.unwrap_or_else(|| Err("launch worker failed".into()))
}

#[tauri::command]
pub async fn get_icon(icon_key: String) -> Option<String> {
  blocking(move || icons::get_icon(icon_key)).await.flatten()
}

#[tauri::command]
pub async fn get_pinned() -> Vec<PinnedApp> {
  blocking(pinned::get_pinned).await.unwrap_or_default()
}

#[tauri::command]
pub async fn pin_window_app(hwnd: isize) -> Result<Vec<PinnedApp>, String> {
  blocking(move || pinned::pin_window_app(hwnd)).await.unwrap_or_else(|| Err("pin worker failed".into()))
}

#[tauri::command]
pub async fn unpin(id: String) -> Vec<PinnedApp> {
  blocking(move || pinned::unpin(id)).await.unwrap_or_default()
}

#[tauri::command]
pub async fn reorder_pinned(ids: Vec<String>) -> Vec<PinnedApp> {
  blocking(move || pinned::reorder_pinned(ids)).await.unwrap_or_default()
}

#[tauri::command]
pub fn get_tray_icons() -> Vec<TrayIcon> {
  tray::get_tray_icons()
}

#[tauri::command]
pub fn tray_click(id: String, button: String, x: i32, y: i32) -> Result<(), String> {
  tray::tray_click(id, button, x, y)
}

// --- taskbar / settings --------------------------------------------------------------------------

#[tauri::command]
pub fn get_windows_taskbar_hidden() -> bool {
  taskbar::get_windows_taskbar_hidden()
}

#[tauri::command]
pub async fn set_windows_taskbar_hidden(hidden: bool) -> bool {
  blocking(move || taskbar::set_windows_taskbar_hidden(hidden))
    .await
    .unwrap_or_else(taskbar::get_windows_taskbar_hidden)
}

#[tauri::command]
pub fn get_settings() -> Settings {
  settings::get_settings()
}

#[tauri::command]
pub fn set_settings(app: AppHandle, settings: Settings) -> Result<Settings, String> {
  let (old, new) = settings::apply(settings)?;
  if old.material != new.material {
    crate::material::apply_material(&app, &new.material);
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

// --- launcher / power menu ---------------------------------------------------------------------

#[tauri::command]
pub async fn list_apps() -> Vec<LaunchItem> {
  blocking(launcher::list_apps).await.unwrap_or_default()
}

#[tauri::command]
pub async fn search_files(query: String, limit: u32) -> Vec<FileItem> {
  blocking(move || launcher::search_files(query, limit)).await.unwrap_or_default()
}

#[tauri::command]
pub fn reveal_path(path: String) -> Result<(), String> {
  launcher::reveal_path(path)
}

#[tauri::command]
pub fn power(action: String) -> Result<(), String> {
  launcher::power(action)
}

#[tauri::command]
pub async fn run_command(file: String, args: Option<String>, elevated: bool) -> Result<(), String> {
  blocking(move || powermenu::run_command(file, args, elevated))
    .await
    .unwrap_or_else(|| Err("command worker failed".into()))
}

// --- notifications -----------------------------------------------------------------------------

#[tauri::command]
pub async fn get_notification_access() -> String {
  blocking(notifications::get_notification_access).await.unwrap_or_else(|| "unavailable".into())
}

#[tauri::command]
pub async fn request_notification_access(app: AppHandle) -> String {
  blocking(move || notifications::request_notification_access(|f| app.run_on_main_thread(f).is_ok()))
    .await
    .unwrap_or_else(|| "unavailable".into())
}

#[tauri::command]
pub async fn get_notifications() -> Vec<Notification> {
  blocking(notifications::get_notifications).await.unwrap_or_default()
}

#[tauri::command]
pub async fn dismiss_notification(id: u32) -> Result<(), String> {
  blocking(move || notifications::dismiss_notification(id))
    .await
    .unwrap_or_else(|| Err("worker thread panicked".into()))
}

#[tauri::command]
pub async fn clear_notifications() -> Result<(), String> {
  blocking(notifications::clear_notifications).await.unwrap_or_else(|| Err("worker thread panicked".into()))
}

// --- media / volume ------------------------------------------------------------------------------

#[tauri::command]
pub fn get_media() -> Option<MediaInfo> {
  media::get_media()
}

#[tauri::command]
pub fn media_control(action: String) -> Result<(), String> {
  media::media_control(action)
}

#[tauri::command]
pub async fn get_volume() -> VolumeInfo {
  blocking(media::get_volume).await.unwrap_or_default()
}

#[tauri::command]
pub async fn set_volume(level: f32) -> Result<(), String> {
  blocking(move || media::set_volume(level)).await.unwrap_or_else(|| Err(String::new()))
}

#[tauri::command]
pub async fn set_muted(muted: bool) -> Result<(), String> {
  blocking(move || media::set_muted(muted)).await.unwrap_or_else(|| Err(String::new()))
}

// --- network / radios ----------------------------------------------------------------------------

#[tauri::command]
pub async fn get_network_status() -> NetworkStatus {
  blocking(network::get_network_status).await.unwrap_or_default()
}

#[tauri::command]
pub async fn scan_wifi() -> Vec<WifiNetwork> {
  blocking(network::scan_wifi).await.unwrap_or_default()
}

#[tauri::command]
pub async fn connect_wifi(ssid: String, password: Option<String>) -> Result<(), String> {
  blocking(move || network::connect_wifi(ssid, password)).await.unwrap_or_else(|| Err("wifi worker failed".into()))
}

#[tauri::command]
pub async fn disconnect_wifi() -> Result<(), String> {
  blocking(network::disconnect_wifi).await.unwrap_or_else(|| Err("wifi worker failed".into()))
}

#[tauri::command]
pub async fn set_wifi_enabled(enabled: bool) -> Result<(), String> {
  blocking(move || network::set_wifi_enabled(enabled)).await.unwrap_or_else(|| Err("radio worker failed".into()))
}

#[tauri::command]
pub async fn get_bluetooth() -> BluetoothStatus {
  blocking(radios::get_bluetooth).await.unwrap_or_default()
}

#[tauri::command]
pub async fn set_bluetooth_enabled(enabled: bool) -> Result<(), String> {
  blocking(move || radios::set_bluetooth_enabled(enabled)).await.unwrap_or_else(|| Err("radio worker failed".into()))
}

// --- power / audio / brightness / display --------------------------------------------------------

#[tauri::command]
pub fn get_battery() -> BatteryStatus {
  power::get_battery()
}

#[tauri::command]
pub fn get_power_mode() -> &'static str {
  power::get_power_mode()
}

#[tauri::command]
pub fn set_power_mode(mode: String) -> Result<(), String> {
  power::set_power_mode(mode)
}

#[tauri::command]
pub async fn get_audio_devices() -> Vec<AudioDevice> {
  blocking(audio::get_audio_devices).await.unwrap_or_default()
}

#[tauri::command]
pub async fn set_default_audio_device(id: String) -> Result<(), String> {
  blocking(move || audio::set_default_audio_device(id)).await.unwrap_or_else(|| Err("audio worker failed".into()))
}

#[tauri::command]
pub async fn get_brightness() -> Option<f64> {
  blocking(brightness::get_brightness).await.flatten()
}

#[tauri::command]
pub async fn set_brightness(level: f64) -> Result<(), String> {
  blocking(move || brightness::set_brightness(level)).await.unwrap_or_else(|| Err("brightness worker failed".into()))
}

#[tauri::command]
pub fn get_display_mode() -> &'static str {
  display::get_display_mode()
}

#[tauri::command]
pub async fn set_display_mode(mode: String) -> Result<(), String> {
  // SetDisplayConfig blocks while the displays switch (up to a few seconds).
  blocking(move || display::set_display_mode(mode)).await.unwrap_or_else(|| Err("display worker failed".into()))
}

#[tauri::command]
pub fn get_display_count() -> u32 {
  display::get_display_count()
}

// --- cast / clipboard ----------------------------------------------------------------------------

#[tauri::command]
pub fn get_cast_devices() -> Vec<CastDevice> {
  cast::get_cast_devices()
}

#[tauri::command]
pub async fn connect_cast_device(app: AppHandle, id: String) -> Result<(), String> {
  let _ = crate::popups::hide(&app, crate::popups::CAST);
  cast::open_system_flow(&id)
}

#[tauri::command]
pub async fn disconnect_cast_device(app: AppHandle, id: String) -> Result<(), String> {
  let _ = crate::popups::hide(&app, crate::popups::CAST);
  cast::open_system_flow(&id)
}

#[tauri::command]
pub async fn get_clipboard_history() -> ClipboardHistory {
  blocking(clipboard::get_clipboard_history).await.unwrap_or_else(clipboard::empty_history)
}

#[tauri::command]
pub async fn paste_clipboard_item(app: AppHandle, id: String) -> Result<(), String> {
  blocking(move || clipboard::paste_clipboard_item(id)).await.unwrap_or_else(|| Err("clipboard worker failed".into()))?;
  crate::popups::hide(&app, crate::popups::CLIPBOARD)?;
  blocking(clipboard::send_paste_keys).await.ok_or_else(|| "paste worker failed".to_string())
}

#[tauri::command]
pub async fn delete_clipboard_item(id: String) -> Result<(), String> {
  blocking(move || clipboard::delete_clipboard_item(id)).await.unwrap_or_else(|| Err("clipboard worker failed".into()))
}

#[tauri::command]
pub async fn clear_clipboard_history() -> Result<(), String> {
  blocking(clipboard::clear_clipboard_history).await.unwrap_or_else(|| Err("clipboard worker failed".into()))
}
