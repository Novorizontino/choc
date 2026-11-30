//! Choc: a Windows 11 taskbar replacement docked to a screen edge (one bar per monitor optionally).
//! The command and event surface matches `src/shell.ts`.

mod appbar;
mod autohide;
mod backdrop;
mod commands;
mod lazy;
mod material;
mod popups;
mod shortcuts;
mod tray_flyout;
mod updater;

// The system modules live in choc-core; keep their short paths for the window code.
pub(crate) use choc_core::{
  audio, brightness, cast, clipboard, from_wide, hwnd, hwnd_val, keyhook, media, network, notifications, power, radios,
  settings, taskbar, tray, windows_list,
};

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use choc_core::host::{self, Host, Menu};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WindowEvent};
use windows::Win32::Foundation::HWND;

static APP: OnceLock<AppHandle> = OnceLock::new();
static CLEANED_UP: AtomicBool = AtomicBool::new(false);

/// The app handle, once setup has run.
pub(crate) fn app() -> Option<&'static AppHandle> {
  APP.get()
}

/// Forwards the core's events to the webviews (`app.emit`, or `emit_to` for targeted ones).
fn forward_core_events(app: AppHandle) {
  let rx = choc_core::events::subscribe();
  let spawned = std::thread::Builder::new().name("choc-events".into()).spawn(move || {
    for ev in rx {
      let _ = match ev.target() {
        Some(label) => app.emit_to(label, ev.name(), ev.payload()),
        None => app.emit(ev.name(), ev.payload()),
      };
    }
  });
  if let Err(e) = spawned {
    log::error!("could not start the event forwarder: {e}");
  }
}

fn menu_label(m: Menu) -> &'static str {
  match m {
    Menu::Project => popups::PROJECT,
    Menu::Cast => popups::CAST,
    Menu::Clipboard => popups::CLIPBOARD,
    Menu::PowerMenu => popups::POWERMENU,
  }
}

/// A hotkey from the core's keyboard hook: open the popup on the monitor under the pointer.
fn hotkey(action: keyhook::Action) -> Result<(), String> {
  use keyhook::Action;
  let Some(app) = app() else { return Ok(()) };
  let bar = appbar::bar_at_cursor();
  match action {
    Action::Launcher(mode) => popups::toggle_launcher_impl(app, &bar, mode),
    Action::Center => popups::toggle_center_impl(app, &bar),
    Action::Quick => popups::toggle_quick_impl(app, &bar, None),
    Action::Menu(m) => popups::toggle_menu_impl(app, &bar, menu_label(m)),
    Action::Lock => Ok(()),
  }
}

fn install_host() {
  host::install(Host {
    menu_shown: |m| popups::is_shown(menu_label(m)),
    settings_hwnd: popups::settings_hwnd,
    request_reregister: appbar::request_reregister,
    request_redock: appbar::request_redock,
    request_sync: appbar::request_sync,
    request_zorder: appbar::request_zorder,
  });
  keyhook::set_handler(hotkey);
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
      commands::get_windows,
      commands::toggle_window,
      commands::focus_window,
      commands::minimize_window,
      commands::close_window,
      commands::launch,
      commands::get_icon,
      commands::get_pinned,
      commands::pin_window_app,
      commands::unpin,
      commands::reorder_pinned,
      commands::get_tray_icons,
      commands::tray_click,
      tray_flyout::toggle_tray_flyout,
      tray_flyout::resize_tray_flyout,
      tray_flyout::hide_tray_flyout,
      shortcuts::open_start,
      shortcuts::open_search,
      shortcuts::open_task_view,
      shortcuts::open_quick_settings,
      shortcuts::open_notifications,
      shortcuts::show_desktop,
      commands::get_windows_taskbar_hidden,
      commands::set_windows_taskbar_hidden,
      commands::get_settings,
      commands::set_settings,
      material::open_settings,
      popups::toggle_launcher,
      popups::hide_launcher,
      popups::toggle_notification_center,
      popups::hide_notification_center,
      commands::list_apps,
      commands::search_files,
      commands::reveal_path,
      commands::power,
      commands::get_notification_access,
      commands::request_notification_access,
      commands::get_notifications,
      commands::dismiss_notification,
      commands::clear_notifications,
      commands::get_media,
      commands::media_control,
      commands::get_volume,
      commands::set_volume,
      commands::set_muted,
      popups::toggle_quick_settings,
      popups::hide_quick_settings,
      popups::resize_quick_settings,
      commands::get_network_status,
      commands::scan_wifi,
      commands::connect_wifi,
      commands::disconnect_wifi,
      commands::set_wifi_enabled,
      commands::get_battery,
      commands::get_power_mode,
      commands::set_power_mode,
      commands::get_audio_devices,
      commands::set_default_audio_device,
      commands::get_brightness,
      commands::set_brightness,
      commands::get_bluetooth,
      commands::set_bluetooth_enabled,
      commands::get_display_mode,
      commands::set_display_mode,
      commands::get_display_count,
      commands::get_cast_devices,
      commands::connect_cast_device,
      commands::disconnect_cast_device,
      commands::get_clipboard_history,
      commands::paste_clipboard_item,
      commands::delete_clipboard_item,
      commands::clear_clipboard_history,
      commands::run_command,
      popups::hide_menu,
      quit,
    ])
    .setup(|app| {
      let _ = APP.set(app.handle().clone());
      forward_core_events(app.handle().clone());
      install_host();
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
        material::apply_material(app.handle(), &material);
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
