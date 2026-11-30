//! Choc native: the Slint bar registered as an AppBar, plus the launcher popup, on top of
//! choc-core (the same system modules as the Tauri app).
//!
//! Flags: `--restore-taskbar` (gives the Windows taskbar back after a crash), `--quit` (asks a
//! running instance to exit cleanly), `--diag` (logs raw-input registrations and memory every
//! 10 s), `--renderer <femtovg|skia|software>` (or env CHOC_RENDERER; software is the default).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appbar;
mod autohide;
mod bar;
mod clock;
mod diag;
mod dwm;
mod groups;
mod icon_cache;
mod launcher;
mod launcher_view;
mod layout;
mod status;
mod theme;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use choc_core::host::{self, Host};
use choc_core::{events, keyhook, media, network, power, settings, taskbar, tray, windows_list};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::event_loop::{ActiveEventLoop, DeviceEvents};
use slint::winit_030::{CustomApplicationHandler, EventResult, winit};
use slint::{ComponentHandle, PhysicalPosition, Timer, TimerMode};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindow, SetForegroundWindow};
use windows::core::w;

slint::include_modules!();

const QUIT_EVENT: windows::core::PCWSTR = w!("Local\\ChocNativeQuit");

struct Ui {
  popup: LauncherWindow,
  popup_hwnd: Cell<isize>,
  popup_open: Cell<bool>,
  /// Foreground window before the popup was shown, given back on hide.
  prev_fg: Cell<isize>,
  /// When the popup last hid on focus loss (a click on the bar's start button would reopen it).
  blur_hidden: Cell<Option<Instant>>,
}

thread_local! {
  static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

fn ui() -> Option<Rc<Ui>> {
  UI.with(|u| u.borrow().clone())
}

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
    let Some(ui) = ui() else { return EventResult::Propagate };
    let h = winit_window.map(winit_hwnd).unwrap_or(0);
    if matches!(event, WindowEvent::Focused(false)) && h != 0 && h == ui.popup_hwnd.get() {
      Timer::single_shot(Duration::ZERO, || hide_popup(true));
    }
    EventResult::Propagate
  }
}

/// The launcher is open on the monitor of the bar `device` (it opens on the primary one):
/// that bar stays revealed while auto-hide is on.
pub(crate) fn bar_has_open_popup(device: &str) -> bool {
  ui().is_some_and(|u| u.popup_open.get())
    && appbar::monitors().iter().any(|m| m.primary && m.device == device)
}

/// Primary monitor: (work area, effective DPI scale).
fn primary_monitor() -> (windows::Win32::Foundation::RECT, f32) {
  unsafe {
    let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(mon, &mut mi);
    let (mut dx, mut dy) = (96u32, 96u32);
    if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_err() {
      dy = 96;
    }
    (mi.rcWork, dy as f32 / 96.0)
  }
}

fn show_popup(mode: &str) {
  let Some(ui) = ui() else { return };
  if ui.popup_open.get() {
    return;
  }
  if ui.blur_hidden.take().is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
    return;
  }
  let h = HWND(ui.popup_hwnd.get() as *mut _);
  ui.prev_fg.set(unsafe { GetForegroundWindow() }.0 as isize);
  // Fresh state and model first, so the first painted frame is already the right one.
  launcher_view::prepare(mode);
  let size = ui.popup.window().size();
  let (wa, _) = primary_monitor();
  let x = wa.left + (wa.right - wa.left - size.width as i32) / 2;
  // Slightly above the middle, like Start.
  let y = wa.top + ((wa.bottom - wa.top - size.height as i32) as f64 * 0.4).round() as i32;
  ui.popup.window().set_position(PhysicalPosition::new(x, y));
  ui.popup_open.set(true);
  if let Err(e) = ui.popup.show() {
    eprintln!("[popup] show failed: {e}");
  }
  dwm::force_foreground(h);
  // Slint evaluates bindings lazily: the close (set while hiding) may never have been evaluated,
  // and the enter would then animate from the open values to themselves. Reading the opacity
  // settles the closed state first (closing has no animation).
  let _ = ui.popup.get_content_opacity();
  ui.popup.set_open(true);
  launcher_view::after_show();
}

fn hide_popup(blur: bool) {
  let Some(ui) = ui() else { return };
  if !ui.popup_open.replace(false) {
    return;
  }
  if blur {
    ui.blur_hidden.set(Some(Instant::now()));
  }
  unsafe {
    // Hand the foreground back first: if Windows picks the next window itself, it can pick the
    // cloaked Start menu host, which then opens.
    let me = HWND(ui.popup_hwnd.get() as *mut _);
    let prev = HWND(ui.prev_fg.get() as *mut _);
    if GetForegroundWindow() == me && !prev.is_invalid() && prev != me && IsWindow(Some(prev)).as_bool() {
      let _ = SetForegroundWindow(prev);
    }
  }
  ui.popup.set_open(false);
  let _ = ui.popup.hide();
  launcher_view::hidden();
}

/// Toggles the launcher (`mode` is "apps" or "search"). UI thread.
pub(crate) fn toggle_popup(mode: &str) {
  let Some(ui) = ui() else { return };
  if ui.popup_open.get() {
    hide_popup(false);
  } else {
    show_popup(mode);
  }
}

/// A hotkey from the core's keyboard hook (its worker thread): only posts to the UI thread.
/// The launcher toggles; the other popups come in later phases.
fn on_hotkey(action: keyhook::Action) -> Result<(), String> {
  match action {
    keyhook::Action::Launcher(mode) => {
      let _ = slint::invoke_from_event_loop(move || toggle_popup(mode));
    }
    other => eprintln!("[hotkey] {other:?}: not implemented yet"),
  }
  Ok(())
}

fn install_host() {
  host::install(Host {
    menu_shown: |_| false,
    settings_hwnd: || 0,
    request_reregister: appbar::request_reregister,
    request_redock: appbar::request_redock,
    request_sync: layout::request_sync,
    request_zorder: appbar::request_zorder,
  });
  keyhook::set_handler(on_hotkey);
}

static CLEANED_UP: AtomicBool = AtomicBool::new(false);

/// Restores everything Choc changed in the shell. Idempotent; called on exit, Ctrl+C and panic.
fn cleanup() {
  if CLEANED_UP.swap(true, Ordering::SeqCst) {
    return;
  }
  appbar::remove();
  tray::shutdown();
  taskbar::restore_for_exit();
}

/// Runs once the event loop is up: the bars (one per monitor, see layout.rs) and the popup.
fn init_windows(timers: &'static Timers) {
  let Some(ui) = ui() else { return };
  let s = settings::current();
  let dark = theme::is_dark(&s.theme, theme::system_prefers_dark());
  layout::apply_layout();

  // Create the launcher now (off screen) so showing it later is only a visibility change.
  if let Err(e) = ui.popup.show() {
    eprintln!("[popup] create failed: {e}");
  }
  if let Some(p) = hwnd_of(ui.popup.window()) {
    ui.popup_hwnd.set(p.0 as isize);
    dwm::backdrop(p, true, &s.material, dark);
    appbar::make_tool_window(p, false);
  }
  let _ = ui.popup.hide();

  if diag::enabled() {
    diag::log_raw_input("windows created");
    let (pb, ws) = diag::memory_mb();
    eprintln!("[mem] startup: private {pb:.1} MB, working set {ws:.1} MB");
    let started = Instant::now();
    timers.health.start(TimerMode::Repeated, Duration::from_secs(10), move || {
      let (pb, ws) = diag::memory_mb();
      eprintln!("[health] t={:.0}s | private {pb:.1} MB, ws {ws:.1} MB", started.elapsed().as_secs_f64());
      diag::log_raw_input("periodic");
    });
  }
}

struct Timers {
  health: Timer,
}

fn signal_quit() {
  use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
  unsafe {
    match OpenEventW(EVENT_MODIFY_STATE, false, QUIT_EVENT) {
      Ok(e) => {
        let _ = SetEvent(e);
        println!("quit signalled");
      }
      Err(_) => println!("not running"),
    }
  }
}

fn watch_quit() {
  use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
  let _ = std::thread::Builder::new().name("choc-quit".into()).spawn(|| unsafe {
    let Ok(ev) = CreateEventW(None, true, false, QUIT_EVENT) else { return };
    WaitForSingleObject(ev, INFINITE);
    let _ = slint::invoke_from_event_loop(|| {
      let _ = slint::quit_event_loop();
    });
  });
}

unsafe extern "system" fn console_ctrl(_ctrl: u32) -> windows::core::BOOL {
  cleanup();
  windows::core::BOOL(0) // let the default handler end the process
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
  let args: Vec<String> = std::env::args().collect();
  if args.iter().any(|a| a == "--restore-taskbar") {
    taskbar::restore_from_cli();
    return Ok(());
  }
  if args.iter().any(|a| a == "--quit") {
    signal_quit();
    return Ok(());
  }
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
    // Never leave the user without a taskbar or with a reserved strip of screen.
    taskbar::restore_for_exit();
    appbar::remove();
    default_panic(info);
  }));
  unsafe {
    let _ = windows::Win32::System::Console::SetConsoleCtrlHandler(Some(console_ctrl), true);
  }

  let mut selector = slint::BackendSelector::new()
    .backend_name("winit".into())
    .with_winit_custom_application_handler(Handler { raw_input_off: false })
    .with_winit_window_attributes_hook(|a| {
      use winit::platform::windows::WindowAttributesExtWindows;
      a.with_skip_taskbar(true)
    });
  if let Some(r) = &renderer {
    selector = selector.renderer_name(r.clone());
  }
  selector.select()?;

  // Core first (same order as the Tauri app): events, host callbacks, settings, then the modules.
  let event_rx = events::subscribe();
  install_host();
  settings::init();

  let popup = LauncherWindow::new()?;
  popup.window().set_position(PhysicalPosition::new(-32000, -32000));
  launcher_view::install(&popup);

  let _controller = bar::install(event_rx);
  // The popup is a separate component with its own copy of the `Theme` global.
  {
    let s = settings::current();
    let dark = theme::is_dark(&s.theme, theme::system_prefers_dark());
    theme::apply_colors!(popup, Theme, &theme::derive(&s, dark), s.bar_height as f32);
  }

  UI.with(|u| {
    *u.borrow_mut() = Some(Rc::new(Ui {
      popup: popup.clone_strong(),
      popup_hwnd: Cell::new(0),
      popup_open: Cell::new(false),
      prev_fg: Cell::new(0),
      blur_hidden: Cell::new(None),
    }))
  });

  let timers: &'static Timers = Box::leak(Box::new(Timers { health: Timer::default() }));
  Timer::single_shot(Duration::ZERO, move || init_windows(timers));

  // Modules the bar uses. The rest (audio devices, radios, brightness, notifications, clipboard)
  // start with the popups that show them; the tray host starts with the tray flyout (phase 4):
  // it takes the notification-area icons over from Explorer, which is pointless without UI.
  windows_list::start();
  taskbar::init();
  keyhook::start();
  media::start();
  network::start();
  power::start();
  watch_quit();

  slint::run_event_loop_until_quit()?;
  cleanup();
  UI.with(|u| u.borrow_mut().take());
  eprintln!("[exit] clean");
  Ok(())
}
