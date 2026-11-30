//! The bar controller: loads state from choc-core, applies the core's events to the Slint
//! models and properties, and turns the bar's callbacks into core calls. Everything here runs
//! on the UI thread; threads only post closures with `slint::invoke_from_event_loop`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use choc_core::media::{self, VolumeInfo};
use choc_core::network::NetworkStatus;
use choc_core::pinned::{self, PinnedApp};
use choc_core::power::{self, BatteryStatus};
use choc_core::settings::{self, Settings};
use choc_core::windows_list::{self, AppWindow};
use choc_core::{Event, keyhook, network, taskbar};
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel, Weak};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_A, VK_D, VK_N, VK_S, VK_TAB};

use crate::groups::{self, AppGroup, ClickAction};
use crate::icon_cache::{self, IconPixels, Lru};
use crate::{AppItem, Bar, Theme, clock, status, theme};

const ICON_CACHE_CAP: usize = 160;
const ICON_RETRY: Duration = Duration::from_secs(15);
const MENU_IDLE: Duration = Duration::from_secs(8);
const WHEEL_MIN_GAP: Duration = Duration::from_millis(40);

struct State {
  settings: Settings,
  pinned: Vec<PinnedApp>,
  windows: Vec<AppWindow>,
  windows_seen: bool,
  pinned_seen: bool,
  groups: Vec<AppGroup>,
  cycle: HashMap<String, usize>,
  menu_key: Option<String>,
  /// Foreground window when the action strip opened (a change closes it).
  menu_fg: isize,
  volume: Option<VolumeInfo>,
  battery: Option<BatteryStatus>,
  net: Option<NetworkStatus>,
  last_wheel: Option<Instant>,
  clock_gen: u32,
}

pub struct Controller {
  bar: Weak<Bar>,
  model: Rc<VecModel<AppItem>>,
  st: RefCell<State>,
  icons: RefCell<Lru<Image>>,
  pending: RefCell<HashSet<String>>,
  failed: RefCell<HashMap<String, Instant>>,
  icon_px: Cell<u32>,
  icon_tx: Sender<(String, u32)>,
  menu_timer: Timer,
  clock_timer: Timer,
}

thread_local! {
  static CTL: RefCell<Option<Rc<Controller>>> = const { RefCell::new(None) };
}

fn with_ctl(f: impl FnOnce(&Controller)) {
  if let Some(c) = CTL.with(|c| c.borrow().clone()) {
    f(&c);
  }
}

/// Runs blocking core work off the UI thread.
fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
  if let Err(e) = std::thread::Builder::new().name(format!("choc-{name}")).spawn(f) {
    eprintln!("[bar] could not start {name}: {e}");
  }
}

/// Physical pixels of an icon: the logical icon size times the display scale.
pub fn icon_pixels(bar_h: f64, scale: f32) -> u32 {
  ((bar_h * 0.6 * scale as f64).round() as u32).clamp(16, 64)
}

/// Creates the controller, wires the bar's callbacks, loads the initial state in the background
/// and starts draining the core's events. `rx` comes from `choc_core::events::subscribe()`.
pub fn install(bar: &Bar, rx: std::sync::mpsc::Receiver<Event>, scale: f32) -> Rc<Controller> {
  let settings = settings::current();
  let (icon_tx, icon_rx) = channel::<(String, u32)>();
  let ctl = Rc::new(Controller {
    bar: bar.as_weak(),
    model: Rc::new(VecModel::default()),
    st: RefCell::new(State {
      settings,
      pinned: Vec::new(),
      windows: Vec::new(),
      windows_seen: false,
      pinned_seen: false,
      groups: Vec::new(),
      cycle: HashMap::new(),
      menu_key: None,
      menu_fg: 0,
      volume: None,
      battery: None,
      net: None,
      last_wheel: None,
      clock_gen: 0,
    }),
    icons: RefCell::new(Lru::new(ICON_CACHE_CAP)),
    pending: RefCell::new(HashSet::new()),
    failed: RefCell::new(HashMap::new()),
    icon_px: Cell::new(icon_pixels(settings::bar_height(), scale)),
    icon_tx,
    menu_timer: Timer::default(),
    clock_timer: Timer::default(),
  });
  CTL.with(|c| *c.borrow_mut() = Some(ctl.clone()));
  bar.set_apps(slint::ModelRc::from(ctl.model.clone()));

  // Icon worker: Shell icon extraction is slow, so it runs on one background thread. The decoded
  // pixels (Send) come back to the UI thread, which builds the `slint::Image`.
  spawn("icons", move || {
    for (key, px) in icon_rx {
      let loaded = icon_cache::load(&key, px);
      let _ = slint::invoke_from_event_loop(move || with_ctl(|c| c.icon_loaded(key, px, loaded)));
    }
  });

  // Event pump.
  spawn("events", move || {
    for ev in rx {
      if slint::invoke_from_event_loop(move || with_ctl(|c| c.on_event(ev))).is_err() {
        break; // the event loop is gone
      }
    }
  });

  ctl.wire(bar);
  ctl.apply_settings();

  // Initial state: the same getters the Tauri commands use. Events that arrive first win.
  spawn("initial", || {
    let pinned = pinned::get_pinned();
    let windows = windows_list::get_windows();
    let volume = media::get_volume();
    let battery = power::get_battery();
    let net = network::get_network_status();
    let hidden = taskbar::get_windows_taskbar_hidden();
    let _ = slint::invoke_from_event_loop(move || {
      with_ctl(|c| c.initial(pinned, windows, volume, battery, net, hidden));
    });
  });
  ctl
}

impl Controller {
  fn bar(&self) -> Option<Bar> {
    self.bar.upgrade()
  }

  fn wire(self: &Rc<Self>, bar: &Bar) {
    macro_rules! on {
      ($setter:ident, |$c:ident $(, $a:ident)*| $body:expr) => {{
        let $c = self.clone();
        bar.$setter(move |$($a),*| $body);
      }};
    }
    on!(on_start_clicked, |c| c.start_clicked());
    on!(on_search_clicked, |c| c.search_clicked());
    on!(on_task_view_clicked, |c| {
      c.close_menu();
      keyhook::win_combo(Some(VK_TAB));
    });
    on!(on_app_clicked, |c, i| c.app_clicked(i));
    on!(on_app_middle, |c, i| c.app_middle(i));
    on!(on_app_menu, |c, i| c.open_menu(i));
    on!(on_reorder, |c, from, to| c.reorder(from, to));
    bar.on_drag_target(|from, dx, slot, count| {
      groups::drag_target(from.max(0) as usize, dx, slot, count.max(0) as usize) as i32
    });
    on!(on_menu_pin, |c| c.menu_pin());
    on!(on_menu_new_window, |c| c.menu_new_window());
    on!(on_menu_close_windows, |c| c.menu_close_windows());
    on!(on_menu_cancel, |c| c.close_menu());
    on!(on_tray_clicked, |c| {
      c.close_menu();
      eprintln!("[bar] tray flyout clicked (phase 4)");
    });
    on!(on_status_clicked, |c| c.status_clicked());
    on!(on_status_wheel, |c, d| c.status_wheel(d));
    on!(on_clock_clicked, |c| c.clock_clicked());
    on!(on_gear_clicked, |c| {
      c.close_menu();
      eprintln!("[bar] settings clicked (phase 6)");
    });
    on!(on_taskbar_toggle_clicked, |c| c.taskbar_toggle());
    on!(on_sliver_clicked, |c| {
      c.close_menu();
      keyhook::win_combo(Some(VK_D));
    });
  }

  // --- settings / theme -------------------------------------------------------------------------

  /// Applies the current settings to the bar (startup; call again when settings change).
  pub fn apply_settings(&self) {
    let s = settings::current();
    let Some(bar) = self.bar() else { return };
    let dark = theme::is_dark(&s.theme, theme::system_prefers_dark());
    let colors = theme::derive(&s, dark);
    theme::apply_colors!(bar, Theme, &colors, s.bar_height as f32);
    bar.set_show_search(s.show_search_button);
    bar.set_show_task_view(s.show_task_view_button);
    bar.set_show_taskbar_toggle(s.show_taskbar_toggle);
    bar.set_align_left(s.app_alignment == "left");
    bar.set_show_percent(s.show_battery_percent);
    self.st.borrow_mut().settings = s;
    self.update_clock();
  }

  // --- clock --------------------------------------------------------------------------------------

  fn update_clock(&self) {
    let Some(bar) = self.bar() else { return };
    let (gen_now, s) = {
      let mut st = self.st.borrow_mut();
      st.clock_gen = st.clock_gen.wrapping_add(1);
      (st.clock_gen, st.settings.clone())
    };
    let t = clock::now();
    bar.set_time(clock::format_time(&t, s.clock24h, s.clock_seconds).into());
    bar.set_date(if s.show_date { clock::format_date(&t).into() } else { SharedString::new() });
    let wait = Duration::from_millis(clock::next_tick_ms(s.clock_seconds, &t));
    self.clock_timer.start(TimerMode::SingleShot, wait, move || {
      with_ctl(|c| {
        // A newer update (settings changed) re-armed the timer already.
        if c.st.borrow().clock_gen == gen_now {
          c.update_clock();
        }
      });
    });
  }

  // --- state in ------------------------------------------------------------------------------------

  fn initial(
    &self,
    pinned: Vec<PinnedApp>,
    windows: Vec<AppWindow>,
    volume: VolumeInfo,
    battery: BatteryStatus,
    net: NetworkStatus,
    hidden: bool,
  ) {
    {
      let mut st = self.st.borrow_mut();
      if !st.pinned_seen {
        st.pinned = pinned;
      }
      if !st.windows_seen {
        st.windows = windows;
      }
      st.volume.get_or_insert(volume);
      st.battery.get_or_insert(battery);
      st.net.get_or_insert(net);
    }
    if let Some(bar) = self.bar() {
      bar.set_taskbar_hidden(hidden);
    }
    self.refresh_apps();
    self.refresh_status();
  }

  fn on_event(&self, ev: Event) {
    match ev {
      Event::WindowsChanged(ws) => {
        let changed = {
          let mut st = self.st.borrow_mut();
          st.windows_seen = true;
          let changed = st.windows != ws;
          st.windows = ws;
          changed
        };
        if changed {
          self.close_menu_if_foreground_changed();
          self.refresh_apps();
        }
      }
      Event::PinnedChanged(p) => {
        let changed = {
          let mut st = self.st.borrow_mut();
          st.pinned_seen = true;
          let changed = st.pinned != p;
          st.pinned = p;
          changed
        };
        if changed {
          self.refresh_apps();
        }
      }
      Event::VolumeChanged(v) => {
        self.st.borrow_mut().volume = Some(v);
        self.refresh_status();
      }
      Event::BatteryChanged(b) => {
        self.st.borrow_mut().battery = Some(b);
        self.refresh_status();
      }
      Event::NetworkChanged(n) => {
        self.st.borrow_mut().net = Some(n);
        self.refresh_status();
      }
      Event::TaskbarHiddenChanged(h) => {
        if let Some(bar) = self.bar() {
          bar.set_taskbar_hidden(h);
        }
      }
      // Quick settings, notification center, menus and the tray flyout come in later phases.
      _ => {}
    }
  }

  // --- apps ------------------------------------------------------------------------------------------

  fn icon(&self, key: &str) -> Option<Image> {
    if key.is_empty() {
      return None;
    }
    if let Some(img) = self.icons.borrow_mut().get(key) {
      return Some(img.clone());
    }
    let retry_later = self.failed.borrow().get(key).is_some_and(|t| t.elapsed() < ICON_RETRY);
    if !retry_later && self.pending.borrow_mut().insert(key.to_string()) {
      let _ = self.icon_tx.send((key.to_string(), self.icon_px.get()));
    }
    None
  }

  fn icon_loaded(&self, key: String, px: u32, loaded: Option<IconPixels>) {
    self.pending.borrow_mut().remove(&key);
    match loaded {
      Some(p) if p.size == px && p.rgba.len() == (px * px * 4) as usize => {
        let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&p.rgba, px, px);
        self.icons.borrow_mut().insert(key, Image::from_rgba8(buf));
        self.refresh_apps();
        self.refresh_menu();
      }
      _ => {
        self.failed.borrow_mut().insert(key, Instant::now());
      }
    }
  }

  fn item_for(&self, g: &AppGroup) -> AppItem {
    let icon = self.icon(&g.icon_key);
    AppItem {
      name: g.name.as_str().into(),
      tip: groups::tooltip(g).into(),
      has_icon: icon.is_some(),
      icon: icon.unwrap_or_default(),
      running: g.running,
      active: g.active,
      multi: g.windows.len() > 1,
      pinned: g.pinned.is_some(),
    }
  }

  fn refresh_apps(&self) {
    let new_groups = {
      let st = self.st.borrow();
      groups::build_groups(&st.pinned, &st.windows)
    };
    let items: Vec<AppItem> = new_groups.iter().map(|g| self.item_for(g)).collect();
    let same_keys = {
      let st = self.st.borrow();
      st.groups.len() == new_groups.len() && st.groups.iter().zip(&new_groups).all(|(a, b)| a.key == b.key)
    };
    // Same buttons: update rows in place (no re-created buttons, hover and animations survive).
    if same_keys && self.model.row_count() == items.len() {
      for (i, item) in items.into_iter().enumerate() {
        if self.model.row_data(i).as_ref() != Some(&item) {
          self.model.set_row_data(i, item);
        }
      }
    } else {
      self.model.set_vec(items);
    }
    let pinned_count = new_groups.iter().filter(|g| g.pinned.is_some()).count();
    self.st.borrow_mut().groups = new_groups;
    if let Some(bar) = self.bar() {
      bar.set_pinned_count(pinned_count as i32);
    }
    // The group of an open action strip may be gone (window closed, unpinned).
    let menu_gone = {
      let st = self.st.borrow();
      st.menu_key.as_ref().is_some_and(|k| !st.groups.iter().any(|g| &g.key == k))
    };
    if menu_gone {
      self.close_menu();
    } else {
      self.refresh_menu();
    }
  }

  fn group(&self, i: i32) -> Option<AppGroup> {
    usize::try_from(i).ok().and_then(|i| self.st.borrow().groups.get(i).cloned())
  }

  fn app_clicked(&self, i: i32) {
    self.close_menu();
    let Some(g) = self.group(i) else { return };
    let action = {
      let mut st = self.st.borrow_mut();
      groups::click_action(&g, &mut st.cycle)
    };
    match action {
      ClickAction::Nothing => {}
      ClickAction::Launch(target) => launch(target),
      ClickAction::Toggle(h) => spawn("toggle", move || {
        let _ = windows_list::toggle_window(h);
      }),
      ClickAction::Minimize(h) => spawn("minimize", move || windows_list::minimize_window(h)),
      ClickAction::Focus(h) => spawn("focus", move || windows_list::focus_window(h)),
    }
  }

  fn app_middle(&self, i: i32) {
    self.close_menu();
    if let Some(target) = self.group(i).as_ref().and_then(groups::launch_target) {
      launch(target);
    }
  }

  /// Drop of a dragged pinned button: apply the new order now (the core's event confirms it).
  fn reorder(&self, from: i32, to: i32) {
    let (from, to) = (from.max(0) as usize, to.max(0) as usize);
    let ids = {
      let mut st = self.st.borrow_mut();
      let ids: Vec<String> = st.pinned.iter().map(|p| p.id.clone()).collect();
      let new = groups::reordered_ids(ids, from, to);
      st.pinned.sort_by_key(|p| new.iter().position(|id| *id == p.id));
      new
    };
    self.refresh_apps();
    spawn("reorder", move || {
      pinned::reorder_pinned(ids);
    });
  }

  // --- action strip -----------------------------------------------------------------------------------

  fn open_menu(&self, i: i32) {
    let Some(g) = self.group(i) else { return };
    let fg = {
      let mut st = self.st.borrow_mut();
      st.menu_key = Some(g.key.clone());
      st.windows.iter().find(|w| w.is_active).map_or(0, |w| w.hwnd)
    };
    self.st.borrow_mut().menu_fg = fg;
    self.refresh_menu();
    if let Some(bar) = self.bar() {
      // Settle the closed state first so the enter animation plays (see Bar.menu-opacity).
      let _ = bar.get_menu_opacity();
      bar.set_menu_open(true);
    }
    self.menu_timer.start(TimerMode::SingleShot, MENU_IDLE, || with_ctl(|c| c.close_menu()));
  }

  fn refresh_menu(&self) {
    let Some(bar) = self.bar() else { return };
    let g = {
      let st = self.st.borrow();
      st.menu_key.as_ref().and_then(|k| st.groups.iter().find(|g| &g.key == k).cloned())
    };
    let Some(g) = g else { return };
    let icon = self.icon(&g.icon_key);
    bar.set_menu_name(g.name.as_str().into());
    bar.set_menu_has_icon(icon.is_some());
    bar.set_menu_icon(icon.unwrap_or_default());
    bar.set_menu_pinned(g.pinned.is_some());
    bar.set_menu_windows(g.windows.len() as i32);
  }

  fn close_menu(&self) {
    let was_open = self.st.borrow_mut().menu_key.take().is_some();
    if was_open {
      self.menu_timer.stop();
      if let Some(bar) = self.bar() {
        bar.set_menu_open(false);
      }
    }
  }

  /// The action strip closes when another app comes to the foreground (not on title changes).
  fn close_menu_if_foreground_changed(&self) {
    let changed = {
      let st = self.st.borrow();
      let now = st.windows.iter().find(|w| w.is_active).map_or(0, |w| w.hwnd);
      st.menu_key.is_some() && now != st.menu_fg
    };
    if changed {
      self.close_menu();
    }
  }

  fn menu_group(&self) -> Option<AppGroup> {
    let st = self.st.borrow();
    st.menu_key.as_ref().and_then(|k| st.groups.iter().find(|g| &g.key == k).cloned())
  }

  fn menu_pin(&self) {
    if let Some(g) = self.menu_group() {
      match (&g.pinned, g.windows.first()) {
        (Some(p), _) => {
          let id = p.id.clone();
          spawn("unpin", move || {
            pinned::unpin(id);
          });
        }
        (None, Some(w)) => {
          let h = w.hwnd;
          spawn("pin", move || {
            if let Err(e) = pinned::pin_window_app(h) {
              eprintln!("[bar] pin failed: {e}");
            }
          });
        }
        (None, None) => {}
      }
    }
    self.close_menu();
  }

  fn menu_new_window(&self) {
    if let Some(target) = self.menu_group().as_ref().and_then(groups::launch_target) {
      launch(target);
    }
    self.close_menu();
  }

  fn menu_close_windows(&self) {
    if let Some(g) = self.menu_group() {
      for w in &g.windows {
        windows_list::close_window(w.hwnd);
      }
    }
    self.close_menu();
  }

  // --- start / search / status / clock -----------------------------------------------------------------

  fn start_clicked(&self) {
    self.close_menu();
    if settings::replace_start() {
      crate::toggle_popup();
    } else {
      keyhook::win_combo(None);
    }
  }

  fn search_clicked(&self) {
    self.close_menu();
    if settings::replace_search() {
      crate::toggle_popup(); // the launcher in search mode comes in phase 3
    } else {
      keyhook::win_combo(Some(VK_S));
    }
  }

  fn status_clicked(&self) {
    self.close_menu();
    if settings::replace_quick() {
      eprintln!("[bar] quick settings clicked (phase 4)");
    } else {
      keyhook::win_combo(Some(VK_A));
    }
  }

  fn clock_clicked(&self) {
    self.close_menu();
    if settings::replace_notifications() {
      eprintln!("[bar] notification center clicked (phase 4)");
    } else {
      keyhook::win_combo(Some(VK_N));
    }
  }

  fn taskbar_toggle(&self) {
    self.close_menu();
    let hidden = taskbar::get_windows_taskbar_hidden();
    // The core emits TaskbarHiddenChanged when it is done.
    spawn("taskbar", move || {
      taskbar::set_windows_taskbar_hidden(!hidden);
    });
  }

  fn status_wheel(&self, delta_y: f32) {
    let level = {
      let mut st = self.st.borrow_mut();
      if st.last_wheel.is_some_and(|t| t.elapsed() < WHEEL_MIN_GAP) {
        return;
      }
      st.last_wheel = Some(Instant::now());
      let Some(v) = st.volume.as_mut() else { return };
      v.level = status::wheel_volume(v.level, delta_y);
      v.level
    };
    self.refresh_status();
    spawn("volume", move || {
      let _ = media::set_volume(level);
    });
  }

  fn refresh_status(&self) {
    let Some(bar) = self.bar() else { return };
    let st = self.st.borrow();
    if let Some(net) = &st.net {
      let (kind, bars, warn) = status::net_icon(net);
      bar.set_net_kind(kind.into());
      bar.set_net_bars(bars);
      bar.set_net_warn(warn);
    }
    if let Some(v) = &st.volume {
      let pct = (v.level * 100.0).round() as u32;
      bar.set_vol_silent(v.muted || pct == 0);
      bar.set_vol_waves(status::volume_waves(pct));
    }
    if let Some(b) = &st.battery {
      bar.set_battery_present(b.present);
      bar.set_battery_percent(b.percent as i32);
      bar.set_battery_charging(b.charging);
    }
    if let (Some(n), Some(v), Some(b)) = (&st.net, &st.volume, &st.battery) {
      bar.set_status_tip(status::tooltip(n, v, b).into());
    }
  }
}

fn launch(target: String) {
  spawn("launch", move || {
    if let Err(e) = windows_list::launch(target) {
      eprintln!("[bar] launch failed: {e}");
    }
  });
}
