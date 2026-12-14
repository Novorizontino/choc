//! Choc native: the Slint bar registered as an AppBar, plus the popups (launcher, tray flyout), on top of
//! choc-core (the same system modules as the Tauri app).
//!
//! One instance per user session (named mutex): a second launch without flags exits at once,
//! like the Tauri app's single-instance plugin (whose handler does nothing).
//!
//! Flags: `--restore-taskbar` (gives the Windows taskbar back after a crash), `--quit` (asks a
//! running instance to exit cleanly), `--diag` (logs raw-input registrations and memory every
//! 10 s), `--renderer <femtovg|skia|software>` (or env CHOC_RENDERER; software is the default).
//! Internal flags of the crash watchdog (watchdog.rs): `--watchdog <pid>` (runs as the watchdog of
//! that process), `--after-crash`, `--restarts <n>`, `--since <unix_secs>` (set by the watchdog
//! when it restarts Choc). Env `CHOC_WATCHDOG=0|1` turns the watchdog off/on.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_menus;
mod appbar;
mod autohide;
mod bar;
mod caret;
mod center_view;
mod clock;
mod context_menu;
mod diag;
mod dwm;
mod gel;
mod groups;
mod icon_cache;
mod launcher;
mod launcher_view;
mod layout;
mod menu_bar;
mod menus;
mod motion;
mod popups;
mod previews;
mod quick_view;
mod settings_view;
mod status;
mod theme;
mod thumbs;
mod tooltip;
mod taskbar_menu;
mod tray_menu_fix;
mod tray_view;
mod updater;
mod watchdog;
#[cfg(test)]
mod gear_render_test;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use choc_core::host::{self, Host};
use choc_core::{
  audio, brightness, clipboard, events, keyhook, media, network, notifications, power, radios, settings, taskbar, tray, windows_list,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::event_loop::{ActiveEventLoop, DeviceEvents};
use slint::winit_030::{CustomApplicationHandler, EventResult, winit};
use slint::{Timer, TimerMode};
use windows::Win32::Foundation::HWND;
use windows::core::w;

slint::include_modules!();

const QUIT_EVENT: windows::core::PCWSTR = w!("Local\\ChocNativeQuit");
/// Held for the life of the process: one Choc per user session.
pub(crate) const INSTANCE_MUTEX: windows::core::PCWSTR = w!("Local\\ChocNativeInstance");
/// Set by a second launch: the running instance opens its settings window.
const SHOW_EVENT: windows::core::PCWSTR = w!("Local\\ChocNativeShowSettings");

fn hwnd_of(w: &slint::Window) -> Option<HWND> {
  match w.window_handle().window_handle().ok()?.as_raw() {
    RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
    _ => None,
  }
}

fn winit_hwnd(w: &winit::window::Window) -> isize {
  match w.window_handle().map(|h| h.as_raw()) {
    Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
    _ => 0,
  }
}

/// Intercepts winit events before Slint: turns off raw input, hides the popup on focus loss.
struct Handler {
  raw_input_off: bool,
}

impl CustomApplicationHandler for Handler {
  fn new_events(&mut self, event_loop: &ActiveEventLoop, _cause: winit::event::StartCause) -> EventResult {
    if !self.raw_input_off {
      self.raw_input_off = true;
      // winit registers mouse + keyboard raw input (RIDEV_DEVNOTIFY) when the event loop is
      // created; that kills the WH_KEYBOARD_LL hook. DeviceEvents::Never sends RIDEV_REMOVE.
      diag::log_raw_input("event loop created");
      event_loop.listen_device_events(DeviceEvents::Never);
      diag::log_raw_input("after DeviceEvents::Never");
    }
    EventResult::Propagate
  }

  fn window_event(
    &mut self,
    _event_loop: &ActiveEventLoop,
    _window_id: winit::window::WindowId,
    winit_window: Option<&winit::window::Window>,
    _slint_window: Option<&slint::Window>,
    event: &WindowEvent,
  ) -> EventResult {
    if matches!(event, WindowEvent::Focused(false)) {
      popups::focus_lost(winit_window.map(winit_hwnd).unwrap_or(0));
    }
    EventResult::Propagate
  }
}

/// A popup is open on the monitor of the bar `device`: that bar stays revealed while auto-hide
/// is on.
pub(crate) fn bar_has_open_popup(device: &str) -> bool {
  popups::has_open_on(device)
}

/// Toggles the launcher on the primary monitor (`mode` is "apps" or "search"). UI thread.
pub(crate) fn toggle_popup(mode: &str) {
  popups::toggle(popups::PopupKind::Launcher, popups::Anchor::Primary, mode);
}

/// A hotkey from the core's keyboard hook (its worker thread): only posts to the UI thread.
/// The launcher, quick settings, the notification center and the four menus toggle.
fn on_hotkey(action: keyhook::Action) -> Result<(), String> {
  match action {
    keyhook::Action::Launcher(mode) => {
      let _ = slint::invoke_from_event_loop(move || toggle_popup(mode));
    }
    keyhook::Action::Quick => {
      let _ = slint::invoke_from_event_loop(|| bar::with_ctl(|c| c.toggle_quick_hotkey()));
    }
    keyhook::Action::Center => {
      let _ = slint::invoke_from_event_loop(|| bar::with_ctl(|c| c.toggle_center_hotkey()));
    }
    keyhook::Action::Menu(menu) => {
      let kind = match menu {
        host::Menu::Project => popups::PopupKind::Project,
        host::Menu::Cast => popups::PopupKind::Cast,
        host::Menu::Clipboard => popups::PopupKind::Clipboard,
        host::Menu::PowerMenu => popups::PopupKind::PowerMenu,
      };
      let _ = slint::invoke_from_event_loop(move || bar::with_ctl(|c| c.toggle_menu_hotkey(kind)));
    }
    other => log::warn!("[hotkey] {other:?}: not implemented yet"),
  }
  Ok(())
}

fn install_host() {
  host::install(Host {
    menu_shown: menus::shown,
    settings_hwnd: settings_view::hwnd,
    request_reregister: appbar::request_reregister,
    request_redock: appbar::request_redock,
    request_sync: layout::request_sync,
    request_zorder: appbar::request_zorder,
  });
  keyhook::set_handler(on_hotkey);
  // One filter at a time is on: the clipboard history's or the pinned window previews'.
  keyhook::set_key_filter(|vk, repeat| menus::clipboard_menu::key_filter(vk, repeat) || previews::key_filter(vk, repeat));
}

static CLEANED_UP: AtomicBool = AtomicBool::new(false);
static SHUT_DOWN: AtomicBool = AtomicBool::new(false);

/// Restores everything Choc changed in the shell: the AppBar strips, the tray icons (handed back
/// to Explorer), the Windows taskbar, the keyboard hook. Idempotent, any thread; called by the
/// quit path, after the event loop and on Ctrl+C (the panic hook restores the taskbar and the
/// appbars itself).
fn cleanup() {
  if CLEANED_UP.swap(true, Ordering::SeqCst) {
    return;
  }
  appbar::remove();
  tray::shutdown();
  taskbar::restore_for_exit();
  keyhook::stop();
}

/// The first half of quitting: hides every window, then `cleanup`. Runs once. UI thread. The
/// updater calls it before starting the installer.
pub(crate) fn shutdown() {
  if SHUT_DOWN.swap(true, Ordering::SeqCst) {
    return;
  }
  popups::hide_all(false);
  settings_view::hide();
  gel::stop();
  cleanup();
}

/// The one quit path ("Sair do Choc", `--quit` from another process, the updater): shutdown,
/// then end the event loop (main returns). UI thread.
pub(crate) fn quit() {
  shutdown();
  let _ = slint::quit_event_loop();
}

/// Applies `s` to every window: the theme tokens of the popups and the settings window, and (with
/// `windows_ready`, i.e. once the event loop runs and the windows exist) the system material of
/// the popups and the settings window plus the bars' layout. `prev` is the settings before the
/// change (None at startup): it decides whether the bars must re-dock or only refresh what they
/// show (clock, buttons, theme). The bars apply the theme and material themselves. UI thread.
/// Called at startup and by the settings window after every saved change.
pub(crate) fn apply_settings(prev: Option<&settings::Settings>, s: &settings::Settings, windows_ready: bool) {
  let dark = theme::is_dark(&s.theme, theme::system_prefers_dark());
  let colors = theme::derive(s, dark);
  // First: applying the material to a window reads it for the capture affinity.
  gel::set_material(&s.effective_material(), s.gel_refraction, s.gel_blur);
  popups::apply_theme(&colors, s.bar_height as f32);
  settings_view::apply_theme(&colors, &s.effective_material(), dark);
  if !windows_ready {
    return;
  }
  popups::apply_material(&s.effective_material(), dark);
  gel::apply();
  let relayout = prev.is_none_or(|p| {
    p.bar_height != s.bar_height
      || p.bar_position != s.bar_position
      || p.bar_all_monitors != s.bar_all_monitors
      || p.effective_auto_hide() != s.effective_auto_hide()
      || p.bar_style != s.bar_style
      || p.menu_bar != s.menu_bar
  });
  if relayout {
    layout::apply_layout();
  } else {
    bar::with_ctl(|c| c.apply_settings());
  }
}

/// Windows' "Animation effects" changed (motion.rs): writes `Theme.motion` to every window again,
/// through the same token path as a settings change (only the tokens: no material, no layout).
/// UI thread.
pub(crate) fn apply_motion() {
  let s = settings::current();
  let dark = theme::is_dark(&s.theme, theme::system_prefers_dark());
  let colors = theme::derive(&s, dark);
  popups::apply_theme(&colors, s.bar_height as f32);
  settings_view::apply_tokens(&colors);
  bar::with_ctl(|c| c.apply_tokens(&colors));
}

/// Runs once the event loop is up: the bars (one per monitor, see layout.rs) and the popups.
fn init_windows(timers: &'static Timers) {
  layout::apply_layout();
  // Create the popups now (off screen) so showing one later is only a visibility change. Their
  // corners, material and gel capture are set once the OS windows exist (popups.rs).
  popups::init_windows();
  tooltip::init();
  gel::apply();

  if diag::enabled() {
    diag::log_raw_input("windows created");
    let (pb, ws) = diag::memory_mb();
    log::info!("[mem] startup: private {pb:.1} MB, working set {ws:.1} MB");
    let started = Instant::now();
    timers.health.start(TimerMode::Repeated, Duration::from_secs(10), move || {
      let (pb, ws) = diag::memory_mb();
      log::info!("[health] t={:.0}s | private {pb:.1} MB, ws {ws:.1} MB", started.elapsed().as_secs_f64());
      diag::log_raw_input("periodic");
    });
  }
}

struct Timers {
  health: Timer,
}

/// Sets a named event of the running instance. False when it isn't running.
fn signal(name: windows::core::PCWSTR) -> bool {
  use windows::Win32::Foundation::CloseHandle;
  use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
  unsafe {
    match OpenEventW(EVENT_MODIFY_STATE, false, name) {
      Ok(e) => {
        let _ = SetEvent(e);
        let _ = CloseHandle(e);
        true
      }
      Err(_) => false,
    }
  }
}

fn signal_quit() {
  println!("{}", if signal(QUIT_EVENT) { "quit signalled" } else { "not running" });
}

/// A second launch sets SHOW_EVENT (auto-reset): open the settings window each time.
fn watch_show() {
  use windows::Win32::Foundation::WAIT_OBJECT_0;
  use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
  let _ = std::thread::Builder::new().name("choc-show".into()).spawn(|| unsafe {
    let Ok(ev) = CreateEventW(None, false, false, SHOW_EVENT) else { return };
    while WaitForSingleObject(ev, INFINITE) == WAIT_OBJECT_0 {
      let _ = slint::invoke_from_event_loop(settings_view::open);
    }
  });
}

fn watch_quit() {
  use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
  let _ = std::thread::Builder::new().name("choc-quit".into()).spawn(|| unsafe {
    let Ok(ev) = CreateEventW(None, true, false, QUIT_EVENT) else { return };
    // Manual-reset: if whoever quit the previous Choc still holds the event, it is still set
    // (CreateEventW ignores the initial state of an existing event) and this Choc would quit
    // at once. Only the instance that holds the mutex gets here, so the signal was not for it.
    let _ = windows::Win32::System::Threading::ResetEvent(ev);
    WaitForSingleObject(ev, INFINITE);
    let _ = slint::invoke_from_event_loop(quit);
  });
}

/// Takes the per-session instance mutex. False when another Choc already holds it.
fn claim_instance() -> bool {
  use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
  use windows::Win32::System::Threading::CreateMutexW;
  unsafe {
    match CreateMutexW(None, false, INSTANCE_MUTEX) {
      // The handle stays open until the process ends.
      Ok(_handle) => GetLastError() != ERROR_ALREADY_EXISTS,
      Err(e) => {
        log::error!("[instance] CreateMutex failed: {e}");
        true
      }
    }
  }
}

unsafe extern "system" fn console_ctrl(_ctrl: u32) -> windows::core::BOOL {
  cleanup();
  windows::core::BOOL(0) // let the default handler end the process
}

/// When main started: the base of the `[startup]` log lines.
static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
/// How long Choc runs at above-normal priority after it starts.
const STARTUP_BOOST: Duration = Duration::from_secs(10);
/// How long a Choc started by the logon task waits for Explorer's taskbar.
const EXPLORER_WAIT: Duration = Duration::from_secs(60);

/// Logs a startup milestone with the ms since main started.
pub(crate) fn startup_mark(what: &str) {
  if let Some(t) = STARTED.get() {
    log::info!("[startup] {what} after {} ms", t.elapsed().as_millis());
  }
}

/// The first seconds after a logon are crowded (Explorer, services, every startup app): run at
/// above-normal priority until the bars are up, then back to normal. Children started meanwhile
/// (the watchdog, apps from the launcher) still get normal priority (CreateProcess does not pass
/// ABOVE_NORMAL on).
fn boost_startup_priority() {
  use windows::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, NORMAL_PRIORITY_CLASS, SetPriorityClass,
  };
  unsafe {
    let _ = SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS);
  }
  let _ = std::thread::Builder::new().name("choc-priority".into()).spawn(|| {
    std::thread::sleep(STARTUP_BOOST);
    unsafe {
      let _ = SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS);
    }
  });
}

/// Started by the logon task, Choc can run before Explorer has created its taskbar. Choc's tray
/// host registers a window of the class Shell_TrayWnd, and Explorer takes such a window for a
/// running shell (it would then not start its desktop): wait until Explorer's own exists. Gives
/// up after EXPLORER_WAIT (another shell, or Explorer failed), as a Run-key start would.
fn wait_for_explorer() {
  let t = Instant::now();
  while taskbar::explorer_tray().is_none() {
    if t.elapsed() >= EXPLORER_WAIT {
      log::warn!("[startup] no Explorer taskbar after {} s, starting anyway", EXPLORER_WAIT.as_secs());
      return;
    }
    std::thread::sleep(Duration::from_millis(50));
  }
  startup_mark("Explorer's taskbar found");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
  STARTED.get_or_init(Instant::now);
  let args: Vec<String> = std::env::args().collect();
  if args.iter().any(|a| a == "--restore-taskbar") {
    taskbar::restore_from_cli();
    return Ok(());
  }
  // The uninstaller: remove the logon task and the Run entry.
  if args.iter().any(|a| a == "--remove-autostart") {
    if let Err(e) = choc_core::autostart::set_enabled(false) {
      eprintln!("{e}");
    }
    return Ok(());
  }
  if args.iter().any(|a| a == "--quit") {
    signal_quit();
    return Ok(());
  }
  let cli = watchdog::parse_args(&args);
  if let Some(pid) = cli.watch_pid {
    watchdog::run(pid, &cli);
    return Ok(());
  }
  if !claim_instance() {
    // Like opening an app that is already open: bring up its settings.
    println!("already running{}", if signal(SHOW_EVENT) { ": settings shown" } else { "" });
    return Ok(());
  }
  choc_core::logfile::init(env!("CARGO_PKG_VERSION"));
  boost_startup_priority();
  let at_logon = args.iter().any(|a| a == choc_core::autostart::AT_LOGON_ARG);
  let uptime = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() } / 1000;
  log::info!("[startup] {uptime} s after boot{}", if at_logon { ", started by the logon task" } else { "" });
  if at_logon {
    wait_for_explorer();
  }
  if cli.after_crash {
    log::info!("restarted after a crash ({})", cli.restarts.unwrap_or(1));
  }
  watchdog::spawn_for_self(&cli);
  if args.iter().any(|a| a == "--diag") {
    diag::enable();
  }
  let renderer = args
    .iter()
    .position(|a| a == "--renderer")
    .and_then(|i| args.get(i + 1).cloned())
    .or_else(|| std::env::var("CHOC_RENDERER").ok());

  let default_panic = std::panic::take_hook();
  std::panic::set_hook(Box::new(move |info| {
    let thread = std::thread::current();
    let location = info.location().map(|l| l.to_string()).unwrap_or_else(|| "unknown location".into());
    let message = match info.payload().downcast_ref::<&str>() {
      Some(s) => (*s).to_string(),
      None => info.payload().downcast_ref::<String>().cloned().unwrap_or_else(|| "(non-string payload)".into()),
    };
    log::error!(
      "panic in thread '{}' at {location}: {message}
{}",
      thread.name().unwrap_or("<unnamed>"),
      std::backtrace::Backtrace::force_capture()
    );
    // Never leave the user without a taskbar or with a reserved strip of screen.
    taskbar::restore_for_exit();
    appbar::remove();
    default_panic(info);
    // With panic = "unwind" a panic in a worker thread would only end that thread: Choc would
    // keep running with no AppBar and the Windows taskbar back. End the process instead, so the
    // watchdog starts a healthy Choc.
    std::process::abort();
  }));
  unsafe {
    let _ = windows::Win32::System::Console::SetConsoleCtrlHandler(Some(console_ctrl), true);
  }

  // A Store update or the Restart Manager closes Choc (WM_ENDSESSION, see appbar.rs): ask Windows
  // to start it again afterwards. Not after a crash or a hang: that is the watchdog's job.
  unsafe {
    use windows::Win32::System::Recovery::{RESTART_NO_CRASH, RESTART_NO_HANG, RegisterApplicationRestart};
    let _ = RegisterApplicationRestart(windows::core::PCWSTR::null(), RESTART_NO_CRASH | RESTART_NO_HANG);
  }

  let mut selector = slint::BackendSelector::new()
    .backend_name("winit".into())
    .with_winit_custom_application_handler(Handler { raw_input_off: false })
    .with_winit_window_attributes_hook(|a| {
      use winit::platform::windows::WindowAttributesExtWindows;
      // Every Choc window is a tool window; only the settings window keeps its taskbar button.
      let a = a.with_skip_taskbar(!settings_view::take_normal_next());
      // A non-activating popup (the clipboard history): winit shows it with SW_SHOWNOACTIVATE.
      if popups::take_no_activate_next() { a.with_active(false) } else { a }
    });
  if let Some(r) = &renderer {
    selector = selector.renderer_name(r.clone());
  }
  selector.select()?;

  // Core first (same order as the Tauri app): events, host callbacks, settings, then the modules.
  let event_rx = events::subscribe();
  install_host();
  settings::init();
  motion::init();
  // Off the UI thread: it may ask the Task Scheduler.
  let _ = std::thread::Builder::new().name("choc-autostart".into()).spawn(choc_core::autostart::repair);
  let first_run = settings::is_first_run();
  // Hide the Windows taskbar before building the windows, so it is gone as early as possible
  // (before the tray host's own Shell_TrayWnd exists, so the AppBar calls go to Explorer's).
  taskbar::init(first_run);
  startup_mark("Windows taskbar handled");

  let launcher = LauncherWindow::new()?;
  launcher_view::install(&launcher);
  popups::register(
    &launcher,
    popups::PopupKind::Launcher,
    popups::Placement::Centered { y_frac: 0.4 },
    popups::Hooks {
      prepare: |ctx| launcher_view::prepare(ctx.arg),
      after_show: launcher_view::after_show,
      hidden: launcher_view::hidden,
      ..popups::Hooks::NONE
    },
  );
  let tray_win = TrayWindow::new()?;
  tray_view::install(&tray_win);
  popups::register(
    &tray_win,
    popups::PopupKind::Tray,
    popups::Placement::Flyout,
    popups::Hooks {
      prepare: tray_view::prepare,
      after_show: tray_view::after_show,
      hidden: tray_view::hidden,
      keep_on_blur: tray_view::keep_on_blur,
      ..popups::Hooks::NONE
    },
  );

  let quick_win = QuickWindow::new()?;
  quick_view::install(&quick_win);
  popups::register(
    &quick_win,
    popups::PopupKind::Quick,
    popups::Placement::Flyout,
    popups::Hooks {
      prepare: quick_view::prepare,
      after_show: quick_view::after_show,
      hidden: quick_view::hidden,
      ..popups::Hooks::NONE
    },
  );

  let center_win = CenterWindow::new()?;
  center_view::install(&center_win);
  popups::register(
    &center_win,
    popups::PopupKind::Center,
    popups::Placement::Flyout,
    popups::Hooks {
      prepare: center_view::prepare,
      after_show: center_view::after_show,
      hidden: center_view::hidden,
      ..popups::Hooks::NONE
    },
  );

  let project_win = ProjectWindow::new()?;
  menus::project_menu::install(&project_win);
  popups::register(
    &project_win,
    popups::PopupKind::Project,
    popups::Placement::Flyout,
    popups::Hooks {
      prepare: menus::project_menu::prepare,
      after_show: menus::project_menu::after_show,
      hidden: menus::project_menu::hidden,
      ..popups::Hooks::NONE
    },
  );

  let cast_win = CastWindow::new()?;
  menus::cast_menu::install(&cast_win);
  popups::register(
    &cast_win,
    popups::PopupKind::Cast,
    popups::Placement::Flyout,
    popups::Hooks {
      prepare: menus::cast_menu::prepare,
      after_show: menus::cast_menu::after_show,
      hidden: menus::cast_menu::hidden,
      ..popups::Hooks::NONE
    },
  );

  // Clipboard history: next to the text caret of the window in front; centered in the upper third
  // of the free area of its monitor when no caret is found. It never takes the foreground (the
  // field keeps its focus); its keys come from the keyboard hook (`key_filter`).
  popups::set_no_activate_next();
  let clipboard_win = ClipboardWindow::new()?;
  menus::clipboard_menu::install(&clipboard_win);
  popups::register(
    &clipboard_win,
    popups::PopupKind::Clipboard,
    popups::Placement::NearCaret { y_frac: 1.0 / 3.0 },
    popups::Hooks {
      prepare: menus::clipboard_menu::prepare,
      after_show: menus::clipboard_menu::after_show,
      hidden: menus::clipboard_menu::hidden,
      no_activate: true,
      ..popups::Hooks::NONE
    },
  );

  let power_win = PowerWindow::new()?;
  menus::power_menu::install(&power_win);
  popups::register(
    &power_win,
    popups::PopupKind::PowerMenu,
    popups::Placement::Flyout,
    popups::Hooks {
      prepare: menus::power_menu::prepare,
      after_show: menus::power_menu::after_show,
      hidden: menus::power_menu::hidden,
      ..popups::Hooks::NONE
    },
  );

  // Generic context menu (an app button's right-click menu), next to the button that opened it.
  let context_win = ContextMenuWindow::new()?;
  context_menu::install(&context_win);
  popups::register(
    &context_win,
    popups::PopupKind::ContextMenu,
    popups::Placement::Flyout,
    popups::Hooks {
      prepare: context_menu::prepare,
      after_show: context_menu::after_show,
      hidden: context_menu::hidden,
      ..popups::Hooks::NONE
    },
  );

  // Window previews of an app button (hover or click): next to the button, never taking the
  // foreground (the app in front keeps its focus); a press on its bar is not "outside".
  popups::set_no_activate_next();
  let previews_win = PreviewsWindow::new()?;
  previews::install(&previews_win);
  popups::register(
    &previews_win,
    popups::PopupKind::Previews,
    popups::Placement::Flyout,
    popups::Hooks {
      prepare: previews::prepare,
      hidden: previews::hidden,
      no_activate: true,
      inside: previews::inside,
      ..popups::Hooks::NONE
    },
  );

  let _controller = bar::install(event_rx);
  // Before the event loop only the theme tokens: init_windows (below) docks the bars and creates
  // the popups' windows with the material.
  apply_settings(None, &settings::current(), false);

  let timers: &'static Timers = Box::leak(Box::new(Timers { health: Timer::default() }));
  Timer::single_shot(Duration::ZERO, move || init_windows(timers));

  // Modules the bar and the popups use. The clipboard thread records the history from now on;
  // cast discovery starts when its popup opens.
  clipboard::start();
  audio::start();
  brightness::start();
  radios::start();
  tray::start();
  windows_list::start();
  keyhook::start();
  media::start();
  notifications::start();
  network::start();
  power::start();
  watch_quit();
  watch_show();
  updater::start_auto_check();

  if first_run {
    // After the bars are up, so the tour's changes show on them right away.
    slint::Timer::single_shot(std::time::Duration::from_millis(600), settings_view::open_welcome);
  }
  slint::run_event_loop_until_quit()?;
  cleanup();
  log::info!("[exit] clean");
  Ok(())
}
