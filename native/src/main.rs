//! Choc native (phase 0 spike): a Slint bar registered as an AppBar, one animated popup and
//! the low-level keyboard hook, in one process.
//!
//! Flags: `--renderer <femtovg|skia|software>` (or env CHOC_RENDERER), `--quit` (asks a
//! running instance to exit cleanly), env CHOC_SPIN=1 (endless popup animation, to measure fps).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appbar;
mod diag;
mod dwm;
mod keyhook;

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::event::WindowEvent;
use slint::winit_030::winit::event_loop::{ActiveEventLoop, DeviceEvents};
use slint::winit_030::{CustomApplicationHandler, EventResult, winit};
use slint::{ComponentHandle, PhysicalPosition, Timer, TimerMode};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindow, SetForegroundWindow};
use windows::core::w;

slint::include_modules!();

const QUIT_EVENT: windows::core::PCWSTR = w!("Local\\ChocNativeQuit");

struct Ui {
  bar: Bar,
  popup: Popup,
  bar_hwnd: Cell<isize>,
  popup_hwnd: Cell<isize>,
  popup_open: Cell<bool>,
  /// Foreground window before the popup was shown, given back on hide.
  prev_fg: Cell<isize>,
  /// When the popup last hid on focus loss (a click on the bar's start button would reopen it).
  blur_hidden: Cell<Option<Instant>>,
  /// Key event time of the pending show, for the latency log.
  pending_latency: Cell<Option<Instant>>,
}

thread_local! {
  static UI: RefCell<Option<std::rc::Rc<Ui>>> = const { RefCell::new(None) };
}

fn ui() -> Option<std::rc::Rc<Ui>> {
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

/// Intercepts winit events before Slint: turns off raw input, counts frames, hides the popup on
/// focus loss.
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
    let is_popup = h != 0 && h == ui.popup_hwnd.get();
    match event {
      WindowEvent::RedrawRequested => {
        diag::frame(if is_popup { "popup-redraw" } else if h == ui.bar_hwnd.get() { "bar-redraw" } else { "other-redraw" });
        // Renderers without a rendering notifier (software): log when the first redraw starts.
        if is_popup && let Some(t0) = ui.pending_latency.take() {
          eprintln!("[latency] key -> first popup redraw event: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);
        }
      }
      WindowEvent::Focused(false) if is_popup => {
        Timer::single_shot(Duration::ZERO, || hide_popup(true));
      }
      _ => {}
    }
    EventResult::Propagate
  }
}

/// Primary monitor work area (physical).
fn work_area() -> windows::Win32::Foundation::RECT {
  unsafe {
    let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(mon, &mut mi);
    mi.rcWork
  }
}

fn show_popup(t0: Option<Instant>) {
  let Some(ui) = ui() else { return };
  if ui.popup_open.get() {
    return;
  }
  if ui.blur_hidden.take().is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
    return;
  }
  let h = HWND(ui.popup_hwnd.get() as *mut _);
  ui.prev_fg.set(unsafe { GetForegroundWindow() }.0 as isize);
  let size = ui.popup.window().size();
  let wa = work_area();
  let x = wa.left + (wa.right - wa.left - size.width as i32) / 2;
  let y = wa.top + (wa.bottom - wa.top - size.height as i32) / 2;
  ui.popup.window().set_position(PhysicalPosition::new(x, y));
  ui.popup_open.set(true);
  ui.pending_latency.set(t0);
  if let Err(e) = ui.popup.show() {
    eprintln!("[popup] show failed: {e}");
  }
  dwm::force_foreground(h);
  // Slint evaluates bindings lazily: the close (set while hiding) may never have been evaluated,
  // and the enter would then animate from the open values to themselves. Reading the opacity
  // settles the closed state first (closing has no animation).
  let _ = ui.popup.get_content_opacity();
  ui.popup.set_open(true);
  if let Some(t0) = t0 {
    eprintln!("[latency] key -> popup shown + focused: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);
  }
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
}

fn toggle_popup(t0: Option<Instant>) {
  let Some(ui) = ui() else { return };
  if ui.popup_open.get() {
    hide_popup(false);
  } else {
    show_popup(t0);
  }
}

/// Called on the hook thread: only posts to the UI thread.
fn on_hotkey(t0: Instant) {
  let _ = slint::invoke_from_event_loop(move || toggle_popup(Some(t0)));
}

fn clock_text() -> slint::SharedString {
  let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
  format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond).into()
}

/// Runs once the event loop is up and the bar window exists.
fn init_windows(timers: &'static TimersHolder) {
  let Some(ui) = ui() else { return };
  let Some(bar) = hwnd_of(ui.bar.window()) else {
    eprintln!("[init] bar has no HWND yet, retrying");
    Timer::single_shot(Duration::from_millis(16), move || init_windows(timers));
    return;
  };
  ui.bar_hwnd.set(bar.0 as isize);
  dwm::acrylic(bar, false);
  if let Err(e) = appbar::init(bar) {
    eprintln!("[appbar] {e}");
  }

  // Create the popup now (off screen) so showing it later is only a visibility change.
  if let Err(e) = ui.popup.show() {
    eprintln!("[popup] create failed: {e}");
  }
  if let Some(p) = hwnd_of(ui.popup.window()) {
    ui.popup_hwnd.set(p.0 as isize);
    dwm::acrylic(p, true);
    appbar::make_tool_window(p, false);
  }
  let _ = ui.popup.hide();

  // Latency: first frame rendered after a hotkey show.
  // Frames rendered per window (and latency: first frame rendered after a hotkey show).
  let r = ui.popup.window().set_rendering_notifier(move |state, _| {
    if let slint::RenderingState::AfterRendering = state {
      diag::frame("popup");
      if let Some(u) = crate::ui()
        && let Some(t0) = u.pending_latency.take()
      {
        eprintln!("[latency] key -> first popup frame rendered: {:.2} ms", t0.elapsed().as_secs_f64() * 1000.0);
      }
    }
  });
  if let Err(e) = r {
    eprintln!("[fps] popup rendering notifier unavailable: {e:?}");
  }
  let r = ui.bar.window().set_rendering_notifier(move |state, _| {
    if let slint::RenderingState::AfterRendering = state {
      diag::frame("bar");
    }
  });
  if let Err(e) = r {
    eprintln!("[fps] bar rendering notifier unavailable: {e:?}");
  }

  diag::log_raw_input("windows created");
  let (pb, ws) = diag::memory_mb();
  eprintln!("[mem] startup: private {pb:.1} MB, working set {ws:.1} MB");

  let started = Instant::now();
  timers.health.start(TimerMode::Repeated, Duration::from_secs(10), move || {
    let (pb, ws) = diag::memory_mb();
    eprintln!(
      "[health] t={:.0}s hook callbacks={} toggles={} combos={} | private {pb:.1} MB, ws {ws:.1} MB",
      started.elapsed().as_secs_f64(),
      keyhook::CALLBACKS.load(std::sync::atomic::Ordering::Relaxed),
      keyhook::TOGGLES.load(std::sync::atomic::Ordering::Relaxed),
      keyhook::COMBOS.load(std::sync::atomic::Ordering::Relaxed),
    );
    diag::log_raw_input("periodic");
  });
}

struct TimersHolder {
  clock: Timer,
  frames: Timer,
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
  std::thread::spawn(|| unsafe {
    let Ok(ev) = CreateEventW(None, true, false, QUIT_EVENT) else { return };
    WaitForSingleObject(ev, INFINITE);
    let _ = slint::invoke_from_event_loop(|| {
      let _ = slint::quit_event_loop();
    });
  });
}

unsafe extern "system" fn console_ctrl(_ctrl: u32) -> windows::core::BOOL {
  appbar::remove();
  windows::core::BOOL(0) // let the default handler end the process
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
  let args: Vec<String> = std::env::args().collect();
  if args.iter().any(|a| a == "--quit") {
    signal_quit();
    return Ok(());
  }
  let renderer = args
    .iter()
    .position(|a| a == "--renderer")
    .and_then(|i| args.get(i + 1).cloned())
    .or_else(|| std::env::var("CHOC_RENDERER").ok());

  let default_panic = std::panic::take_hook();
  std::panic::set_hook(Box::new(move |info| {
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
  eprintln!("[init] renderer requested: {}", renderer.as_deref().unwrap_or("(default)"));

  let bar = Bar::new()?;
  let popup = Popup::new()?;
  popup.window().set_position(PhysicalPosition::new(-32000, -32000));
  popup.set_spin(std::env::var_os("CHOC_SPIN").is_some());
  popup.on_dismiss(|| hide_popup(false));
  bar.on_start_clicked(|| toggle_popup(None));
  bar.on_gear_clicked(|| eprintln!("[bar] gear clicked"));
  bar.set_clock(clock_text());

  UI.with(|u| {
    *u.borrow_mut() = Some(std::rc::Rc::new(Ui {
      bar: bar.clone_strong(),
      popup: popup.clone_strong(),
      bar_hwnd: Cell::new(0),
      popup_hwnd: Cell::new(0),
      popup_open: Cell::new(false),
      prev_fg: Cell::new(0),
      blur_hidden: Cell::new(None),
      pending_latency: Cell::new(None),
    }))
  });

  let timers: &'static TimersHolder =
    Box::leak(Box::new(TimersHolder { clock: Timer::default(), frames: Timer::default(), health: Timer::default() }));
  let bar_weak = bar.as_weak();
  timers.clock.start(TimerMode::Repeated, Duration::from_secs(1), move || {
    if let Some(b) = bar_weak.upgrade() {
      b.set_clock(clock_text());
    }
  });
  timers.frames.start(TimerMode::Repeated, Duration::from_millis(250), diag::flush_frames);

  bar.show()?;
  Timer::single_shot(Duration::ZERO, move || init_windows(timers));
  keyhook::start(on_hotkey);
  watch_quit();

  slint::run_event_loop_until_quit()?;
  appbar::remove();
  UI.with(|u| u.borrow_mut().take());
  eprintln!("[exit] clean");
  Ok(())
}
