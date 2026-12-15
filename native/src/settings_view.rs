//! The Choc settings window (src/settings/SettingsView.tsx + Sections.tsx): a normal window (taskbar
//! button, activatable, minimize), custom title bar, created on the first open and only hidden
//! afterwards (its hwnd is registered with the core so the bar lists it like any app window).
//!
//! Edits go to a draft `Settings`; the view shows the draft at once and the draft is saved and
//! applied through `crate::apply_settings` right away (toggles, choices) or 150 ms after the last
//! change (sliders, the hex field). The mapping between the Slint controls (keys, indexes, 0..1
//! values) and the settings is pure and tested at the bottom.
//!
//! All of it runs on the UI thread.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::Duration;

use choc_core::notifications;
use choc_core::settings::{self, Settings};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, ModelRc, PhysicalPosition, PhysicalSize, SharedString, Timer, TimerMode, VecModel};

use crate::{Ctl, SView, SettingsWindow, dwm, theme};

/// Slider changes are saved this long after the last one.
const SLIDER_DELAY: u64 = 150;
/// The window's exit animation (theme.slint `window-exit-time`, keep them equal): the OS window
/// hides after it.
const EXIT_TIME: Duration = Duration::from_millis(140);
/// Extra time so the exit's last frame is painted before the window goes.
const EXIT_MARGIN: Duration = Duration::from_millis(20);

/// How long a closed window stays on screen for its exit; zero when Windows' animation effects
/// are off (`motion`): it hides at once.
fn hide_delay(motion: bool) -> Duration {
  if motion { EXIT_TIME + EXIT_MARGIN } else { Duration::ZERO }
}
/// Logical size of the window (the web: 760 x 560).
const SIZE: (f32, f32) = (760.0, 560.0);
/// The smallest logical size the layout supports (min-width/min-height in settings.slint).
const MIN_SIZE: (f32, f32) = (640.0, 420.0);

const MATERIALS: [&str; 5] = ["acrylic", "mica", "blur", "gel", "none"];
const THEMES: [&str; 3] = ["auto", "dark", "light"];
const POSITIONS: [&str; 4] = ["top", "bottom", "left", "right"];
const STYLES: [&str; 7] = choc_core::settings::BAR_STYLES;
const ALIGNS: [&str; 2] = ["left", "center"];
const ENGINES: [&str; 3] = ["google", "bing", "duckduckgo"];
const REVEALS: [&str; 3] = ["fast", "normal", "slow"];
/// The accent presets (src/settings/Sections.tsx SWATCHES; the names were tooltips).
const SWATCHES: [&str; 11] = [
  "#0f0f0f", "#3b82f6", "#8e8e93", "#8b5cf6", "#ec4899", "#ef4444", "#f97316", "#f59e0b", "#22c55e", "#14b8a6", "#64748b",
];

// --- Window hooks used by main.rs and the core ---------------------------------------------------------

static NORMAL_NEXT: AtomicBool = AtomicBool::new(false);
static HWND: AtomicIsize = AtomicIsize::new(0);

/// Read by the winit attributes hook in main.rs: the window being created is the settings window,
/// which keeps its taskbar button (every other Choc window skips the taskbar). Clears the flag.
pub fn take_normal_next() -> bool {
  NORMAL_NEXT.swap(false, Ordering::SeqCst)
}

/// HWND of the settings window, 0 until it was opened once (`Host::settings_hwnd`). Any thread.
pub fn hwnd() -> isize {
  HWND.load(Ordering::SeqCst)
}

// --- Pure mapping ---------------------------------------------------------------------------------------

/// Opens the log folder in Explorer.
fn open_logs() {
  use windows::Win32::UI::Shell::ShellExecuteW;
  use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
  use windows::core::{HSTRING, w};

  let dir = HSTRING::from(choc_core::logfile::log_dir().as_os_str());
  let r = unsafe { ShellExecuteW(None, w!("open"), &dir, None, None, SW_SHOWNORMAL) };
  if r.0 as isize <= 32 {
    log::warn!("[settings] could not open the log folder (code {})", r.0 as isize);
  }
}

fn index_of(list: &[&str], value: &str) -> i32 {
  list.iter().position(|v| *v == value).map_or(0, |i| i as i32)
}

fn swatch_index(accent: &str) -> i32 {
  SWATCHES.iter().position(|w| w.eq_ignore_ascii_case(accent)).map_or(-1, |i| i as i32)
}

/// `#rrggbb`, `rrggbb` or `#rgb` (any case) to a lowercase `#rrggbb`.
fn parse_accent(text: &str) -> Option<String> {
  let t = text.trim();
  let h = t.strip_prefix('#').unwrap_or(t);
  if !h.chars().all(|c| c.is_ascii_hexdigit()) {
    return None;
  }
  match h.len() {
    6 => Some(format!("#{}", h.to_ascii_lowercase())),
    3 => Some(format!("#{}", h.chars().flat_map(|c| [c, c]).collect::<String>().to_ascii_lowercase())),
    _ => None,
  }
}

/// Bar thickness for a slider position (32..56 px, whole pixels).
fn height_from_t(t: f32) -> f64 {
  (32.0 + (t.clamp(0.0, 1.0) as f64 * 24.0).round()).clamp(32.0, 56.0)
}

fn height_to_t(h: f64) -> f32 {
  (((h - 32.0) / 24.0).clamp(0.0, 1.0)) as f32
}

/// Sets a boolean setting by its settings.json name; false for an unknown key.
fn apply_bool(s: &mut Settings, key: &str, v: bool) -> bool {
  match key {
    "barAllMonitors" => s.bar_all_monitors = v,
    "barAutoHide" => s.bar_auto_hide = v,
    "menuBar" => s.menu_bar = v,
    "showSearchButton" => s.show_search_button = v,
    "showTaskViewButton" => s.show_task_view_button = v,
    "showTaskbarToggle" => s.show_taskbar_toggle = v,
    "showBatteryPercent" => s.show_battery_percent = v,
    "clock24h" => s.clock24h = v,
    "clockSeconds" => s.clock_seconds = v,
    "replaceStartMenu" => s.replace_start_menu = v,
    "replaceSearch" => s.replace_search = v,
    "replaceNotifications" => s.replace_notifications = v,
    "replaceQuickSettings" => s.replace_quick_settings = v,
    "replaceProjectMenu" => s.replace_project_menu = v,
    "replaceCastMenu" => s.replace_cast_menu = v,
    "replaceClipboard" => s.replace_clipboard = v,
    "replacePowerMenu" => s.replace_power_menu = v,
    _ => return false,
  }
  true
}

/// Sets a slider setting from its 0..1 position (percentages are whole numbers, like the web's
/// 0..100 sliders); false for an unknown key.
fn apply_unit(s: &mut Settings, key: &str, t: f32) -> bool {
  let t = t.clamp(0.0, 1.0) as f64;
  let pct = (t * 100.0).round() / 100.0;
  match key {
    "tintOpacity" => s.tint_opacity = pct,
    "accentTint" => s.accent_tint = pct,
    "gelRefraction" => s.gel_refraction = pct,
    "gelBlur" => s.gel_blur = pct,
    "barHeight" => s.bar_height = height_from_t(t as f32),
    _ => return false,
  }
  true
}

/// Sets a choice setting from the index of the option; false for an unknown key or index.
fn apply_index(s: &mut Settings, key: &str, i: i32) -> bool {
  fn pick(list: &[&str], i: i32) -> Option<String> {
    usize::try_from(i).ok().and_then(|i| list.get(i)).map(|v| v.to_string())
  }
  match key {
    "material" => pick(&MATERIALS, i).map(|v| s.material = v),
    "theme" => pick(&THEMES, i).map(|v| s.theme = v),
    "barPosition" => pick(&POSITIONS, i).map(|v| s.bar_position = v),
    "barStyle" => pick(&STYLES, i).map(|v| s.bar_style = v),
    "appAlignment" => pick(&ALIGNS, i).map(|v| s.app_alignment = v),
    "webSearch" => pick(&ENGINES, i).map(|v| s.web_search = v),
    "barRevealDelay" => pick(&REVEALS, i).map(|v| s.bar_reveal_delay = v),
    "accent" => pick(&SWATCHES, i).map(|v| s.accent = v),
    _ => None,
  }
  .is_some()
}

/// What the notifications page says for each access state (src/settings/Sections.tsx ACCESS_TEXT).
fn access_text(status: &str) -> &'static str {
  match status {
    "allowed" => "Acesso permitido. As notificações do Windows aparecem na central do ChocBar.",
    "denied" => "O acesso às notificações foi negado. Permita para ver as notificações na central do ChocBar.",
    "unspecified" => "O ChocBar ainda não tem permissão para ler suas notificações.",
    _ if register_script().is_some() => "O ChocBar ainda não está registrado no Windows para ler notificações. Registrar pede permissão de administrador uma vez e reinicia o ChocBar.",
    _ => "O pacote do ChocBar ainda não está registrado no Windows (veja o script de registro em packaging), então o acesso às notificações não está disponível.",
  }
}

fn access_can_request(status: &str) -> bool {
  matches!(status, "unspecified" | "denied") || (status == "unavailable" && register_script().is_some())
}

/// register-package.ps1 next to choc.exe (the installer puts it there with choc.msix).
fn register_script() -> Option<std::path::PathBuf> {
  // A full (Store) package already has identity: there is no sparse package to register.
  if cfg!(feature = "store") {
    return None;
  }
  let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
  let script = dir.join("register-package.ps1");
  (script.is_file() && dir.join("choc.msix").is_file()).then_some(script)
}

/// Runs register-package.ps1 (it may show the UAC prompt). On success the script quits this Choc
/// and starts it again, so the new process gets the package identity. Returns its exit code.
fn run_register_script(script: &std::path::Path) -> i32 {
  use std::os::windows::process::CommandExt;
  const CREATE_NO_WINDOW: u32 = 0x0800_0000;
  let ps = std::env::var_os("SystemRoot")
    .map(|r| std::path::PathBuf::from(r).join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"))
    .unwrap_or_else(|| "powershell.exe".into());
  std::process::Command::new(ps)
    .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
    .arg(script)
    .args(["-RestartPid", &std::process::id().to_string()])
    .creation_flags(CREATE_NO_WINDOW)
    .status()
    .ok()
    .and_then(|s| s.code())
    .unwrap_or(-1)
}

/// Top-left that centers a window of `size` (physical px) in `work` (left, top, right, bottom).
fn center_in(work: (i32, i32, i32, i32), size: (i32, i32)) -> (i32, i32) {
  (work.0 + ((work.2 - work.0 - size.0) / 2).max(0), work.1 + ((work.3 - work.1 - size.1) / 2).max(0))
}

fn color_of(hex: &str) -> slint::Color {
  let c = theme::parse_hex(hex).unwrap_or([142.0, 142.0, 147.0]);
  slint::Color::from_rgb_u8(c[0] as u8, c[1] as u8, c[2] as u8)
}

fn to_view(s: &Settings) -> SView {
  SView {
    accent: color_of(&s.accent),
    accent_idx: swatch_index(&s.accent),
    tint_opacity: s.tint_opacity as f32,
    accent_tint: s.accent_tint as f32,
    material: index_of(&MATERIALS, &s.material),
    gel_refraction: s.gel_refraction as f32,
    gel_blur: s.gel_blur as f32,
    theme: index_of(&THEMES, &s.theme),
    position: index_of(&POSITIONS, &s.bar_position),
    style: index_of(&STYLES, &s.bar_style),
    all_monitors: s.bar_all_monitors,
    auto_hide: s.bar_auto_hide,
    reveal: index_of(&REVEALS, &s.bar_reveal_delay),
    menu_bar: s.menu_bar,
    bar_height: s.bar_height.round() as i32,
    bar_height_t: height_to_t(s.bar_height),
    align: index_of(&ALIGNS, &s.app_alignment),
    search_btn: s.show_search_button,
    taskview_btn: s.show_task_view_button,
    taskbar_toggle: s.show_taskbar_toggle,
    battery_pct: s.show_battery_percent,
    clock24: s.clock24h,
    seconds: s.clock_seconds,
    r_start: s.replace_start_menu,
    r_search: s.replace_search,
    r_notif: s.replace_notifications,
    r_quick: s.replace_quick_settings,
    r_project: s.replace_project_menu,
    r_cast: s.replace_cast_menu,
    r_clip: s.replace_clipboard,
    r_power: s.replace_power_menu,
    engine: index_of(&ENGINES, &s.web_search),
  }
}

// --- The window -----------------------------------------------------------------------------------------

struct View {
  win: SettingsWindow,
  /// What the controls show; saved by `flush`.
  draft: RefCell<Settings>,
  /// The pending slider save.
  timer: Timer,
  placed: Cell<bool>,
  /// Hides the OS window once the exit has played.
  hide_timer: Timer,
  /// The exit is playing: the window is still on screen but already closed (a toggle reopens it).
  closing: Cell<bool>,
  /// The close of the tour is waiting for the exit to end to put the pages back (`settle`).
  reset_after_hide: Cell<bool>,
}

thread_local! {
  static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}

fn with_view(f: impl FnOnce(&Rc<View>)) {
  let v = VIEW.with(|v| v.borrow().clone());
  if let Some(v) = v {
    f(&v);
  }
}

fn on_ui(f: impl FnOnce(&Rc<View>) + Send + 'static) {
  let _ = slint::invoke_from_event_loop(move || with_view(f));
}

/// Opens the settings window, or brings the open one to the front. UI thread.
pub fn open() {
  let existing = VIEW.with(|v| v.borrow().clone());
  let view = match existing {
    Some(v) => v,
    None => match create() {
      Some(v) => v,
      None => return,
    },
  };
  view.settle();
  view.show();
}

/// Opens the settings window on page `page` (1 is Barra). UI thread.
pub fn open_page(page: i32) {
  open();
  with_view(|v| v.win.global::<Ctl>().set_page(page));
}

/// The bar's gear: closes the window when it is on screen (not minimized), else opens it. UI thread.
pub fn toggle() {
  let h = hwnd();
  // A window still playing its exit counts as closed: the gear reopens it.
  let closing = VIEW.with(|v| v.borrow().as_ref().is_some_and(|v| v.closing.get()));
  let shown = h != 0 && !closing && {
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    let w = windows::Win32::Foundation::HWND(h as *mut _);
    unsafe { IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool() }
  };
  if shown {
    with_view(|v| v.close());
  } else {
    open();
  }
}

/// Opens the settings window on the first-run tour (welcome.slint). UI thread.
pub fn open_welcome() {
  let existing = VIEW.with(|v| v.borrow().clone());
  let Some(view) = existing.or_else(create) else { return };
  view.settle();
  let ctl = view.win.global::<Ctl>();
  // A taskbar is expected at sign-in: the tour offers "start with Windows" switched on.
  ctl.set_wizard_autostart(true);
  ctl.set_wizard(0);
  view.show();
}

/// Hides the window if it was opened (quit path). UI thread.
pub fn hide() {
  with_view(|v| {
    v.hide_timer.stop();
    v.closing.set(false);
    let _ = v.win.hide();
  });
}

/// The updater's status changed (`updater::set_status`). A no-op before the first open: the
/// window reads the status when it is created. UI thread.
pub fn update_status(s: &crate::updater::Status) {
  with_view(|v| show_update(&v.win.global::<Ctl>(), s));
}

fn show_update(ctl: &Ctl, s: &crate::updater::Status) {
  use crate::updater::Status;
  ctl.set_update_text(crate::updater::status_text(s).into());
  ctl.set_update_enabled(!cfg!(feature = "store") && !matches!(s, Status::Checking | Status::Installing(_)));
  ctl.set_update_available(matches!(s, Status::Available { .. }));
  let notes = match s {
    Status::Available { notes: Some(n), .. } => n.as_str(),
    _ => "",
  };
  ctl.set_update_notes(notes.into());
}

/// Theme and material of the window (called by `crate::apply_settings`). A no-op before the
/// first open: the window takes the current settings when it is created.
pub fn apply_theme(colors: &theme::Colors, material: &str, dark: bool) {
  with_view(|v| {
    theme::apply_colors!(v.win, crate::Theme, colors, 40.0);
    let h = hwnd();
    if h != 0 {
      dwm::backdrop_window(windows::Win32::Foundation::HWND(h as *mut _), material, dark);
    }
  });
}

/// Only the theme tokens (the animation setting changed, `crate::apply_motion`). A no-op before
/// the first open.
pub fn apply_tokens(colors: &theme::Colors) {
  with_view(|v| theme::apply_colors!(v.win, crate::Theme, colors, 40.0));
}

/// Puts a gel frame on the settings window if `hwnd` is it; false otherwise.
pub fn set_gel(hwnd: isize, img: &slint::Image) -> bool {
  let mut done = false;
  if hwnd != 0 && hwnd == self::hwnd() {
    with_view(|v| {
      v.win.set_gel_backdrop(img.clone());
      done = true;
    });
  }
  done
}

/// Sets the settings window's gel image to `img` (empty: material switched away).
pub fn clear_gel(img: &slint::Image) {
  with_view(|v| v.win.set_gel_backdrop(img.clone()));
}

fn create() -> Option<Rc<View>> {
  let win = match SettingsWindow::new() {
    Ok(w) => w,
    Err(e) => {
      log::warn!("[settings] could not create the window: {e}");
      return None;
    }
  };
  let s = settings::current();
  let view = Rc::new(View { win, draft: RefCell::new(s.clone()), timer: Timer::default(),
    placed: Cell::new(false),
    hide_timer: Timer::default(),
    closing: Cell::new(false),
    reset_after_hide: Cell::new(false),
  });
  // Evaluate the exit binding once, closed: the first open must animate from 0 (settings.slint).
  let _ = view.win.get_content_opacity();
  view.wire();
  let ctl = view.win.global::<Ctl>();
  ctl.set_swatches(ModelRc::new(VecModel::from(SWATCHES.iter().map(|h| color_of(h)).collect::<Vec<_>>())));
  ctl.set_version(env!("CARGO_PKG_VERSION").into());
  show_update(&ctl, &crate::updater::status());
  let dark = theme::is_dark(&s.theme, theme::system_prefers_dark());
  theme::apply_colors!(view.win, crate::Theme, &theme::derive(&s, dark), 40.0);
  VIEW.with(|v| *v.borrow_mut() = Some(view.clone()));
  Some(view)
}

impl View {
  fn wire(self: &Rc<Self>) {
    let win = &self.win;
    let ctl = win.global::<Ctl>();
    ctl.on_bool_changed(|key, v| with_view(|view| view.edit(|s| apply_bool(s, &key, v), 0)));
    // Recording mode is not a saved setting: it lives in the gel module until Choc quits.
    ctl.set_recording(crate::gel::recording());
    ctl.on_recording_changed(|v| {
      crate::gel::set_recording(v);
      with_view(|view| view.win.global::<Ctl>().set_recording(crate::gel::recording()));
    });
    // Start with Windows: the registry Run entry, read again on every open (Task Manager can change it).
    ctl.on_autostart_changed(|v| {
      if let Err(e) = choc_core::autostart::set_enabled(v) {
        log::warn!("[settings] autostart: {e}");
      }
      with_view(|view| view.win.global::<Ctl>().set_autostart(choc_core::autostart::is_enabled()));
    });
    ctl.on_wizard_finish(|completed, autostart| with_view(|view| view.finish_wizard(completed, autostart)));
    ctl.on_unit_changed(|key, t| with_view(|view| view.edit(|s| apply_unit(s, &key, t), SLIDER_DELAY)));
    ctl.on_index_changed(|key, i| {
      with_view(|view| {
        view.edit(|s| apply_index(s, &key, i), 0);
        if key == "accent" {
          let ctl = view.win.global::<Ctl>();
          ctl.set_accent_text(view.draft.borrow().accent.clone().into());
          ctl.set_accent_text_ok(true);
        }
      })
    });
    ctl.on_accent_edited(|text| {
      with_view(|view| {
        let parsed = parse_accent(&text);
        view.win.global::<Ctl>().set_accent_text_ok(parsed.is_some() || text.trim().is_empty());
        if let Some(hex) = parsed {
          view.edit(
            |s| {
              let changed = s.accent != hex;
              s.accent = hex;
              changed
            },
            SLIDER_DELAY,
          );
        }
      })
    });
    ctl.on_request_access(|| {
      std::thread::spawn(|| {
        if notifications::get_notification_access() == "unavailable" {
          let Some(script) = register_script() else { return };
          on_ui(|v| {
            let ctl = v.win.global::<Ctl>();
            ctl.set_access_text("Registrando o ChocBar no Windows…".into());
            ctl.set_access_can_request(false);
          });
          let code = run_register_script(&script);
          // 0: the script is restarting Choc. Anything else: say so and offer the button again.
          if code != 0 {
            log::warn!("[settings] register-package.ps1 exited with {code}");
            on_ui(move |v| {
              let ctl = v.win.global::<Ctl>();
              let why = if code == 3 { "a permissão de administrador foi negada" } else { "o registro falhou" };
              ctl.set_access_text(format!("Não foi possível registrar: {why} (código {code}).").into());
              ctl.set_access_can_request(true);
            });
          }
          return;
        }
        let status = notifications::request_notification_access(|f| slint::invoke_from_event_loop(f).is_ok());
        on_ui(move |v| v.set_access(&status));
      });
    });
    ctl.on_check_update(crate::updater::check);
    ctl.on_install_update(crate::updater::install);
    ctl.on_open_logs(open_logs);
    // Legal links (About): only the fixed https addresses of the page, in the default browser.
    ctl.on_open_url(|url| {
      let url = url.to_string();
      if !url.starts_with("https://choc.fooyer.com/") {
        return;
      }
      // shellexec talks to Explorer over COM, so it runs off the UI thread.
      std::thread::spawn(move || {
        if let Err(e) = choc_core::shellexec::open(&url, None, None) {
          log::warn!("[settings] could not open {url}: {e}");
        }
      });
    });
    // "Refazer o tour" (About): the tour again, in the open window, with the settings as they
    // are. Its last step shows "start with Windows" as it is now.
    ctl.on_redo_tour(|| {
      with_view(|view| {
        let ctl = view.win.global::<Ctl>();
        ctl.set_wizard_autostart(choc_core::autostart::is_enabled());
        ctl.set_wizard(0);
      })
    });
    ctl.on_quit(crate::quit);
    win.on_drag(|| {
      with_view(|v| {
        v.win.window().with_winit_window(|w| {
          let _ = w.drag_window();
        });
      })
    });
    win.on_minimize(|| {
      with_view(|v| {
        v.win.window().with_winit_window(|w| w.set_minimized(true));
      })
    });
    win.on_close(|| with_view(|v| v.close()));
  }

  /// The title bar's close button and the bar's gear: hides the window.
  fn close(&self) {
    // Closing the tour counts as skipping it.
    if self.win.global::<Ctl>().get_wizard() >= 0 {
      self.finish_wizard(false, false);
    } else {
      self.hide_animated();
    }
  }

  /// Plays the exit and hides the OS window after it (at once when the animations are off). The
  /// DWM backdrop can't fade: only the glass tint and the content do.
  fn hide_animated(&self) {
    self.win.set_shown(false);
    let delay = hide_delay(crate::motion::enabled());
    if delay.is_zero() {
      self.finish_hide();
    } else {
      self.closing.set(true);
      self.hide_timer.start(TimerMode::SingleShot, delay, || with_view(|v| v.finish_hide()));
    }
  }

  /// The exit played: the window goes.
  fn finish_hide(&self) {
    self.closing.set(false);
    let _ = self.win.hide();
    self.settle();
  }

  /// Puts the pages back after a closed tour. Held until the window is gone (or about to open
  /// again), so the exit doesn't show the settings pages flashing in under the fading tour.
  fn settle(&self) {
    if !self.reset_after_hide.replace(false) {
      return;
    }
    let ctl = self.win.global::<Ctl>();
    ctl.set_wizard(-1);
    ctl.set_page(0);
  }

  /// Ends the first-run tour: applies the start-with-Windows choice when it was completed, saves
  /// settings.json (so the tour does not come back), and hides the window. A skipped tour leaves
  /// autostart as it is.
  fn finish_wizard(&self, completed: bool, autostart: bool) {
    if completed && let Err(e) = choc_core::autostart::set_enabled(autostart) {
      log::warn!("[settings] autostart: {e}");
    }
    if let Err(e) = settings::save_current() {
      log::warn!("[settings] save failed: {e}");
    }
    self.win.global::<Ctl>().set_autostart(choc_core::autostart::is_enabled());
    self.reset_after_hide.set(true);
    self.hide_animated();
  }

  /// Shows the window with the saved settings and brings it to the front.
  fn show(self: &Rc<Self>) {
    // Reopened during the exit: the window is still up, the animation turns back from where it is.
    self.hide_timer.stop();
    self.closing.set(false);
    let s = settings::current();
    *self.draft.borrow_mut() = s.clone();
    self.push(&s);
    let ctl = self.win.global::<Ctl>();
    ctl.set_accent_text(s.accent.clone().into());
    ctl.set_accent_text_ok(true);
    ctl.set_autostart(choc_core::autostart::is_enabled());

    let window = self.win.window();
    if !self.placed.get() {
      self.placed.set(true);
      if let Some((p, size)) = primary_placement() {
        window.set_size(size);
        window.set_position(p);
      }
    }
    // Only this window keeps its taskbar button: the winit attributes hook reads the flag when
    // the OS window is created, which can be a few turns of the event loop after `show`.
    NORMAL_NEXT.store(true, Ordering::SeqCst);
    let h = hwnd();
    if h != 0 {
      // Hidden until now: sync the capture affinity before it shows (gel/mod.rs).
      crate::gel::sync_affinity(windows::Win32::Foundation::HWND(h as *mut _));
    }
    if let Err(e) = self.win.show() {
      NORMAL_NEXT.store(false, Ordering::SeqCst);
      log::warn!("[settings] show failed: {e}");
      return;
    }
    // Read before the write: see `create`.
    let _ = self.win.get_content_opacity();
    self.win.set_shown(true);
    self.finish_show(0);
    self.refresh_access();
  }

  /// Once the OS window exists: material, front, hwnd for the core.
  fn finish_show(self: &Rc<Self>, tries: u32) {
    let window = self.win.window();
    let Some(h) = crate::hwnd_of(window) else {
      if tries < 200 {
        let this = self.clone();
        Timer::single_shot(Duration::from_millis(16), move || this.finish_show(tries + 1));
      } else {
        NORMAL_NEXT.store(false, Ordering::SeqCst);
        log::warn!("[settings] no window");
      }
      return;
    };
    NORMAL_NEXT.store(false, Ordering::SeqCst);
    HWND.store(h.0 as isize, Ordering::SeqCst);
    let s = settings::current();
    let dark = theme::is_dark(&s.theme, theme::system_prefers_dark());
    dwm::backdrop_window(h, &s.effective_material(), dark);
    // On the first open the OS window can exist before it is visible, and backdrop_window only
    // touches the affinity of visible windows: without this the capture saw the window itself.
    crate::gel::sync_affinity(h);
    crate::gel::update_targets();
    crate::gel::wake();
    window.with_winit_window(|w| {
      if w.is_minimized() == Some(true) {
        w.set_minimized(false);
      }
    });
    dwm::force_foreground(h);
  }

  /// Puts `s` on the controls.
  fn push(&self, s: &Settings) {
    self.win.global::<Ctl>().set_v(to_view(s));
  }

  /// Applies `change` to the draft; when it changed something, shows it and saves it `delay` ms
  /// after the last change (now when 0).
  fn edit(self: &Rc<Self>, change: impl FnOnce(&mut Settings) -> bool, delay: u64) {
    let changed = change(&mut self.draft.borrow_mut());
    if !changed {
      return;
    }
    let s = self.draft.borrow().clone();
    self.push(&s);
    if delay == 0 {
      self.timer.stop();
      self.flush();
    } else {
      self.timer.start(TimerMode::SingleShot, Duration::from_millis(delay), || with_view(|v| v.flush()));
    }
  }

  /// Saves the draft and applies it to the whole app.
  fn flush(&self) {
    let draft = self.draft.borrow().clone();
    match settings::apply(draft) {
      Ok((old, new)) => {
        if old != new {
          crate::apply_settings(Some(&old), &new, true);
        }
        // The saved values are clamped: show those.
        self.push(&new);
        *self.draft.borrow_mut() = new;
      }
      Err(e) => log::warn!("[settings] save failed: {e}"),
    }
  }

  fn set_access(&self, status: &str) {
    let ctl = self.win.global::<Ctl>();
    ctl.set_access_text(SharedString::from(access_text(status)));
    ctl.set_access_can_request(access_can_request(status));
    ctl.set_access_button(if status == "unavailable" { "Registrar no Windows" } else { "Permitir acesso" }.into());
  }

  fn refresh_access(&self) {
    self.win.global::<Ctl>().set_access_text("Verificando o acesso…".into());
    self.win.global::<Ctl>().set_access_can_request(false);
    std::thread::spawn(|| {
      let status = notifications::get_notification_access();
      on_ui(move |v| v.set_access(&status));
    });
  }
}

/// Physical size of the window: the design size, shrunk to fit `work` (left, top, right, bottom)
/// with a margin, never below the Slint minimum (the layout follows the window size).
fn fit_size(work: (i32, i32, i32, i32), scale: f32) -> (i32, i32) {
  let margin = (24.0 * scale).round() as i32;
  let fit = |want: f32, min: f32, avail: i32| -> i32 {
    let want = (want * scale).round() as i32;
    want.min((avail - margin).max((min * scale).round() as i32))
  };
  (fit(SIZE.0, MIN_SIZE.0, work.2 - work.0), fit(SIZE.1, MIN_SIZE.1, work.3 - work.1))
}

/// Top-left and size that center the window on the primary monitor's work area.
fn primary_placement() -> Option<(PhysicalPosition, PhysicalSize)> {
  use windows::Win32::Foundation::POINT;
  use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
  use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
  unsafe {
    let m = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(m, &mut mi).as_bool() {
      return None;
    }
    let (mut dx, mut dy) = (96u32, 96u32);
    if GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_err() {
      dx = 96;
    }
    let scale = dx as f32 / 96.0;
    let w = mi.rcWork;
    let work = (w.left, w.top, w.right, w.bottom);
    let size = fit_size(work, scale);
    let (x, y) = center_in(work, size);
    Some((PhysicalPosition::new(x, y), PhysicalSize::new(size.0 as u32, size.1 as u32)))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_window_waits_for_its_exit_only_with_motion() {
    assert_eq!(hide_delay(false), Duration::ZERO);
    assert!(hide_delay(true) > EXIT_TIME);
    assert!(hide_delay(true) < Duration::from_millis(250));
  }

  #[test]
  fn window_fits_the_work_area() {
    // 1080p at 100%: the design size.
    assert_eq!(fit_size((0, 0, 1920, 1040), 1.0), (760, 560));
    // 1080p at 200% (960 x 520 logical): shrinks to the work area minus the margin.
    assert_eq!(fit_size((0, 0, 1920, 1040), 2.0), (1520, 992));
    // Never below the layout minimum.
    assert_eq!(fit_size((0, 0, 500, 300), 1.0), (640, 420));
  }

  #[test]
  fn booleans_map_by_key() {
    let mut s = Settings::default();
    assert!(apply_bool(&mut s, "clockSeconds", true));
    assert!(s.clock_seconds);
    assert!(apply_bool(&mut s, "replacePowerMenu", false));
    assert!(!s.replace_power_menu);
    assert!(!apply_bool(&mut s, "nope", true));
  }

  #[test]
  fn every_bool_key_of_the_ui_is_known() {
    let mut s = Settings::default();
    for key in [
      "barAllMonitors", "barAutoHide", "menuBar", "showSearchButton", "showTaskViewButton", "showTaskbarToggle", "showBatteryPercent",
      "clock24h", "clockSeconds", "replaceStartMenu", "replaceSearch", "replaceNotifications",
      "replaceQuickSettings", "replaceProjectMenu", "replaceCastMenu", "replaceClipboard", "replacePowerMenu",
    ] {
      assert!(apply_bool(&mut s, key, true), "{key}");
    }
  }

  #[test]
  fn sliders_map_to_whole_percent_and_pixels() {
    let mut s = Settings::default();
    assert!(apply_unit(&mut s, "tintOpacity", 0.333));
    assert_eq!(s.tint_opacity, 0.33);
    assert!(apply_unit(&mut s, "gelBlur", 1.5));
    assert_eq!(s.gel_blur, 1.0);
    assert!(apply_unit(&mut s, "barHeight", 0.0));
    assert_eq!(s.bar_height, 32.0);
    assert!(apply_unit(&mut s, "barHeight", 1.0));
    assert_eq!(s.bar_height, 56.0);
    assert!(!apply_unit(&mut s, "x", 0.5));
  }

  #[test]
  fn bar_height_round_trips_through_the_slider() {
    for h in 32..=56 {
      assert_eq!(height_from_t(height_to_t(h as f64)), h as f64);
    }
    assert_eq!(height_from_t(f32::NAN.max(0.0)), 32.0);
  }

  #[test]
  fn choices_map_by_index() {
    let mut s = Settings::default();
    assert!(apply_index(&mut s, "material", 4));
    assert_eq!(s.material, "none");
    assert!(apply_index(&mut s, "barPosition", 3));
    assert_eq!(s.bar_position, "right");
    assert!(apply_index(&mut s, "accent", 1));
    assert_eq!(s.accent, "#3b82f6");
    assert!(!apply_index(&mut s, "material", 9));
    assert!(!apply_index(&mut s, "material", -1));
    assert!(!apply_index(&mut s, "bogus", 0));
    assert_eq!(s.material, "none");
  }

  #[test]
  fn option_lists_round_trip_and_stay_valid() {
    // Every option the UI offers is accepted by the core's validation.
    for (key, list) in [("material", &MATERIALS[..]), ("theme", &THEMES[..]), ("barPosition", &POSITIONS[..]), ("barStyle", &STYLES[..]), ("webSearch", &ENGINES[..]), ("barRevealDelay", &REVEALS[..])] {
      for (i, v) in list.iter().enumerate() {
        let mut s = Settings::default();
        assert!(apply_index(&mut s, key, i as i32));
        assert_eq!(index_of(list, v), i as i32);
      }
    }
    assert_eq!(index_of(&ALIGNS, "center"), 1);
    assert_eq!(index_of(&MATERIALS, "weird"), 0);
  }

  #[test]
  fn swatches_are_recognised_in_any_case() {
    assert_eq!(swatch_index("#3B82F6"), 1);
    assert_eq!(swatch_index("#123456"), -1);
    assert!(SWATCHES.iter().all(|h| theme::parse_hex(h).is_some()));
  }

  #[test]
  fn accent_text_is_validated() {
    assert_eq!(parse_accent("#3B82F6").as_deref(), Some("#3b82f6"));
    assert_eq!(parse_accent("3b82f6").as_deref(), Some("#3b82f6"));
    assert_eq!(parse_accent(" #abc ").as_deref(), Some("#aabbcc"));
    assert_eq!(parse_accent("#12345"), None);
    assert_eq!(parse_accent("#gggggg"), None);
    assert_eq!(parse_accent(""), None);
  }

  #[test]
  fn access_states_have_text_and_a_button_only_when_it_helps() {
    assert!(access_text("allowed").starts_with("Acesso permitido"));
    assert!(access_text("anything else").contains("não está disponível"));
    assert!(access_can_request("denied") && access_can_request("unspecified"));
    assert!(!access_can_request("allowed") && !access_can_request("unavailable"));
  }

  #[test]
  fn centers_inside_the_work_area() {
    assert_eq!(center_in((0, 0, 1920, 1040), (760, 560)), (580, 240));
    assert_eq!(center_in((100, 50, 500, 400), (760, 560)), (100, 50));
  }

  #[test]
  fn view_reflects_the_settings() {
    let s = Settings { bar_position: "left".into(), accent: "#EF4444".into(), bar_height: 44.0, ..Settings::default() };
    let v = to_view(&s);
    assert_eq!(v.position, 2);
    assert_eq!(v.accent_idx, 5);
    assert_eq!(v.bar_height, 44);
    assert!((v.bar_height_t - 0.5).abs() < 1e-6);
  }
}
