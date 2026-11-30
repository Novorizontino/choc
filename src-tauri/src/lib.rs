//! Choc: a Windows 11 taskbar replacement docked to a screen edge (one bar per monitor optionally).
//! The command and event surface matches `src/shell.ts`.

mod updater;
mod appbar;
mod audio;
mod autohide;
mod backdrop;
mod brightness;
mod cast;
mod clipboard;
mod display;
mod icons;
mod keyhook;
mod lazy;
mod launcher;
mod media;
mod network;
mod notifications;
mod pinned;
mod popups;
mod power;
mod powermenu;
mod radios;
mod settings;
mod shellexec;
mod shortcuts;
mod startguard;
mod taskbar;
mod tray;
mod windows_list;
mod winrt;

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{AppHandle, Emitter, Manager, RunEvent, WindowEvent};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

/// Must match `identifier` in tauri.conf.json (Tauri's app_config_dir is %APPDATA%\<identifier>).
const IDENTIFIER: &str = "dev.choc.bar";

static APP: OnceLock<AppHandle> = OnceLock::new();
static CLEANED_UP: AtomicBool = AtomicBool::new(false);

/// The app handle, once setup has run.
pub(crate) fn app() -> Option<&'static AppHandle> {
  APP.get()
}

/// Emits a global event if the app is running (no-op in CLI mode or before setup).
pub(crate) fn emit<S: serde::Serialize + Clone>(event: &str, payload: S) {
  if let Some(app) = APP.get() {
    let _ = app.emit(event, payload);
  }
}

/// %APPDATA%\dev.choc.bar, created on demand. Works without an AppHandle (CLI mode).
pub(crate) fn config_dir() -> PathBuf {
  let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
  let dir = base.join(IDENTIFIER);
  let _ = std::fs::create_dir_all(&dir);
  dir
}

/// Initializes COM (STA) once on the current thread. Never uninitialized: threads that call
/// this are either long-lived workers or pool threads.
pub(crate) fn com_init() {
  thread_local! { static INIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
  INIT.with(|i| {
    if !i.get() {
      // S_FALSE / RPC_E_CHANGED_MODE are fine: COM is usable either way.
      let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
      i.set(true);
    }
  });
}

pub(crate) fn wide(s: &str) -> Vec<u16> {
  s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn from_wide(buf: &[u16]) -> String {
  let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
  String::from_utf16_lossy(&buf[..end])
}

pub(crate) fn hwnd(h: isize) -> HWND {
  HWND(h as *mut core::ffi::c_void)
}

pub(crate) fn hwnd_val(h: HWND) -> isize {
  h.0 as isize
}

/// Restores everything Choc changed in the shell. Idempotent; called on exit and on panic.
pub(crate) fn cleanup() {
  if CLEANED_UP.swap(true, Ordering::SeqCst) {
    return;
  }
  appbar::remove();
  tray::shutdown();
  taskbar::restore_for_exit();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
  if std::env::args().any(|a| a == "--restore-taskbar") {
    taskbar::restore_from_cli();
    return;
  }

  let default_hook = std::panic::take_hook();
  std::panic::set_hook(Box::new(move |info| {
    // Never leave the user without a taskbar or with a reserved strip of screen.
    taskbar::restore_for_exit();
    appbar::remove();
    default_hook(info);
  }));

  let app = tauri::Builder::default()
    // By default Tao registers raw keyboard input whenever a Choc window is focused, and while
    // it is, Windows stops calling our WH_KEYBOARD_LL hook (tauri-apps/wry#1761): the next Win
    // press then reaches the system and opens Start. Choc doesn't use device events.
    .device_event_filter(tauri::DeviceEventFilter::Always)
    .plugin(tauri_plugin_single_instance::init(|_app, _args, _cwd| {}))
    .plugin(tauri_plugin_updater::Builder::new().build())
    .on_page_load(|webview, payload| {
      // A bar page (re)loaded: tell it whether it is slid in (auto-hide).
      if payload.event() == tauri::webview::PageLoadEvent::Finished {
        if appbar::is_bar_label(webview.label()) {
          autohide::announce(webview.label());
        }
        lazy::page_loaded(webview.label());
      }
    })
    .invoke_handler(tauri::generate_handler![
      updater::check_update,
      updater::install_update,
      windows_list::get_windows,
      windows_list::toggle_window,
      windows_list::focus_window,
      windows_list::minimize_window,
      windows_list::close_window,
      windows_list::launch,
      icons::get_icon,
      pinned::get_pinned,
      pinned::pin_window_app,
      pinned::unpin,
      pinned::reorder_pinned,
      tray::get_tray_icons,
      tray::tray_click,
      tray::toggle_tray_flyout,
      tray::resize_tray_flyout,
      tray::hide_tray_flyout,
      shortcuts::open_start,
      shortcuts::open_search,
      shortcuts::open_task_view,
      shortcuts::open_quick_settings,
      shortcuts::open_notifications,
      shortcuts::show_desktop,
      taskbar::get_windows_taskbar_hidden,
      taskbar::set_windows_taskbar_hidden,
      settings::get_settings,
      settings::set_settings,
      settings::open_settings,
      popups::toggle_launcher,
      popups::hide_launcher,
      popups::toggle_notification_center,
      popups::hide_notification_center,
      launcher::list_apps,
      launcher::search_files,
      launcher::reveal_path,
      launcher::power,
      notifications::get_notification_access,
      notifications::request_notification_access,
      notifications::get_notifications,
      notifications::dismiss_notification,
      notifications::clear_notifications,
      media::get_media,
      media::media_control,
      media::get_volume,
      media::set_volume,
      media::set_muted,
      popups::toggle_quick_settings,
      popups::hide_quick_settings,
      popups::resize_quick_settings,
      network::get_network_status,
      network::scan_wifi,
      network::connect_wifi,
      network::disconnect_wifi,
      network::set_wifi_enabled,
      power::get_battery,
      power::get_power_mode,
      power::set_power_mode,
      audio::get_audio_devices,
      audio::set_default_audio_device,
      brightness::get_brightness,
      brightness::set_brightness,
      radios::get_bluetooth,
      radios::set_bluetooth_enabled,
      display::get_display_mode,
      display::set_display_mode,
      display::get_display_count,
      cast::get_cast_devices,
      cast::connect_cast_device,
      cast::disconnect_cast_device,
      clipboard::get_clipboard_history,
      clipboard::paste_clipboard_item,
      clipboard::delete_clipboard_item,
      clipboard::clear_clipboard_history,
      powermenu::run_command,
      popups::hide_menu,
      quit,
    ])
    .setup(|app| {
      let _ = APP.set(app.handle().clone());
      settings::init();
      updater::check_on_start(app.handle());

      let bar = app.get_webview_window("bar").ok_or("missing `bar` window")?;
      bar.on_window_event(|e| {
        if let WindowEvent::CloseRequested { api, .. } = e {
          api.prevent_close();
        }
      });
      appbar::init(hwnd_val(HWND(bar.hwnd()?.0)))?;

      popups::setup(app.handle());
      lazy::start(app.handle());
      let material = settings::current().material;
      if material != "acrylic" {
        settings::apply_material(app.handle(), &material);
      }

      windows_list::start();
      tray::start();
      taskbar::init();
      keyhook::start();
      notifications::start();
      media::start();
      network::start();
      radios::start();
      power::start();
      audio::start();
      brightness::start();
      clipboard::start();
      autohide::start();
      Ok(())
    })
    .build(tauri::generate_context!())
    .expect("error while building tauri application");

  app.run(|_app, event| match event {
    RunEvent::ExitRequested { .. } | RunEvent::Exit => cleanup(),
    _ => {}
  });
}

#[tauri::command]
fn quit(app: AppHandle) {
  cleanup();
  app.exit(0);
}
