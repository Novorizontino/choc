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
use slint::winit_030::WinitWindowAccessor;
use slint::{
  ComponentHandle, Image, Model, ModelRc, PhysicalPosition, PhysicalSize, Rgba8Pixel, SharedPixelBuffer, SharedString,
  Timer, TimerMode, VecModel,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_A, VK_D, VK_N, VK_S, VK_TAB};

use crate::groups::{self, AppGroup, ClickAction};
use crate::icon_cache::{self, IconPixels, Lru};
use crate::popups::{self, Anchor, PopupKind};
use crate::{AppItem, Bar, Theme, appbar, clock, dwm, status, theme};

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
  /// Device of the bar the action strip is open on.
  menu_bar: Option<String>,
  pinned_count: i32,
  taskbar_hidden: bool,
  /// Foreground window when the action strip opened (a change closes it).
  menu_fg: isize,
  volume: Option<VolumeInfo>,
  battery: Option<BatteryStatus>,
  net: Option<NetworkStatus>,
  last_wheel: Option<Instant>,
  clock_gen: u32,
}

/// One bar window (one per monitor).
struct Slot {
  /// Device name of its monitor.
  device: String,
  bar: Bar,
  /// 0 until the window exists.
  hwnd: Cell<isize>,
}

pub struct Controller {
  bars: RefCell<Vec<Rc<Slot>>>,
  /// Shared by every bar.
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

pub fn with_ctl(f: impl FnOnce(&Rc<Controller>)) {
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

/// Creates the controller (it has no bars yet: `layout::apply_layout` adds one per monitor),
/// loads the initial state in the background and starts draining the core's events. `rx` comes
/// from `choc_core::events::subscribe()`.
pub fn install(rx: std::sync::mpsc::Receiver<Event>) -> Rc<Controller> {
  let settings = settings::current();
  let (icon_tx, icon_rx) = channel::<(String, u32)>();
  let ctl = Rc::new(Controller {
    bars: RefCell::new(Vec::new()),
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
      menu_bar: None,
      pinned_count: 0,
      taskbar_hidden: false,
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
    icon_px: Cell::new(icon_pixels(settings::bar_height(), 1.0)),
    icon_tx,
    menu_timer: Timer::default(),
    clock_timer: Timer::default(),
  });
  CTL.with(|c| *c.borrow_mut() = Some(ctl.clone()));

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
  /// Runs `f` on every bar (a snapshot: `f` may call back into the controller).
  fn each(&self, f: impl Fn(&Bar)) {
    let bars: Vec<Bar> = self.bars.borrow().iter().map(|s| s.bar.clone_strong()).collect();
    for b in &bars {
      f(b);
    }
  }

  fn slot_by_hwnd(&self, h: isize) -> Option<Rc<Slot>> {
    self.bars.borrow().iter().find(|s| s.hwnd.get() == h).cloned()
  }

  // --- bars (one per monitor) -------------------------------------------------------------------

  /// Adds and removes bars so there is exactly one per monitor in `wanted`. UI thread.
  pub fn sync_bars(self: &Rc<Self>, wanted: &[appbar::Monitor]) {
    let gone: Vec<String> = self
      .bars
      .borrow()
      .iter()
      .filter(|s| !wanted.iter().any(|m| m.device == s.device))
      .map(|s| s.device.clone())
      .collect();
    for d in gone {
      self.remove_bar(&d);
    }
    for m in wanted {
      if !self.bars.borrow().iter().any(|s| s.device == m.device) {
        self.add_bar(&m.device);
      }
    }
  }

  fn add_bar(self: &Rc<Self>, device: &str) {
    let bar = match Bar::new() {
      Ok(b) => b,
      Err(e) => {
        eprintln!("[bar] could not create a bar for {device}: {e}");
        return;
      }
    };
    // Place it on its monitor before the first show, so it opens with that monitor's scale.
    if let Some(rc) = appbar::initial_rect(device) {
      bar.window().set_position(PhysicalPosition::new(rc.left, rc.top));
      bar.window().set_size(PhysicalSize::new((rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32));
    }
    bar.set_apps(ModelRc::from(self.model.clone()));
    self.wire(&bar, device);
    self.bars.borrow_mut().push(Rc::new(Slot { device: device.to_string(), bar: bar.clone_strong(), hwnd: Cell::new(0) }));
    self.apply_settings();
    self.push_state(&bar);
    if let Err(e) = bar.show() {
      eprintln!("[bar] show failed on {device}: {e}");
    }
    let device = device.to_string();
    Timer::single_shot(Duration::ZERO, move || with_ctl(|c| c.finish_bar(device, 0)));
  }

  /// Once the bar's window exists: material, AppBar registration and dock.
  fn finish_bar(self: &Rc<Self>, device: String, tries: u32) {
    let Some(slot) = self.bars.borrow().iter().find(|s| s.device == device).cloned() else { return };
    let Some(h) = crate::hwnd_of(slot.bar.window()) else {
      if tries < 200 {
        Timer::single_shot(Duration::from_millis(16), move || with_ctl(|c| c.finish_bar(device, tries + 1)));
      } else {
        eprintln!("[bar] no window for the bar on {device}");
      }
      return;
    };
    slot.hwnd.set(h.0 as isize);
    let s = settings::current();
    dwm::backdrop(h, false, &s.material, theme::is_dark(&s.theme, theme::system_prefers_dark()));
    if let Err(e) = appbar::attach(h, &device) {
      eprintln!("[appbar] {e}");
    }
    crate::gel::update_targets();
    self.rescale();
  }

  fn remove_bar(&self, device: &str) {
    let slot = {
      let mut bars = self.bars.borrow_mut();
      let Some(i) = bars.iter().position(|s| s.device == device) else { return };
      bars.remove(i)
    };
    if self.st.borrow().menu_bar.as_deref() == Some(device) {
      self.close_menu();
    }
    let h = slot.hwnd.get();
    if h != 0 {
      crate::autohide::forget(h);
      appbar::detach(HWND(h as *mut _));
    }
    let _ = slot.bar.hide();
    crate::gel::update_targets();
  }

  /// The bars' window handles (for the gel capture).
  pub fn hwnds(&self) -> Vec<isize> {
    self.bars.borrow().iter().map(|s| s.hwnd.get()).filter(|&h| h != 0).collect()
  }

  /// Puts a gel frame on the bar whose window is `hwnd`; false when none is.
  pub fn set_gel(&self, hwnd: isize, img: &slint::Image) -> bool {
    let bar = self.bars.borrow().iter().find(|s| s.hwnd.get() == hwnd).map(|s| s.bar.clone_strong());
    let Some(bar) = bar else { return false };
    bar.set_gel_backdrop(img.clone());
    true
  }

  /// Sets every bar's gel image to `img` (empty: material switched away).
  pub fn clear_gel(&self, img: &slint::Image) {
    self.each(|b| b.set_gel_backdrop(img.clone()));
  }

  /// Slides a bar out / in (auto-hide). The `slide-pos` read settles the closed state first:
  /// Slint bindings are lazy, and the animation would otherwise start from the target value.
  pub fn slide(&self, h: isize, hidden: bool) {
    let Some(slot) = self.slot_by_hwnd(h) else { return };
    if slot.bar.get_hidden() == hidden {
      return;
    }
    let _ = slot.bar.get_slide_pos();
    slot.bar.set_hidden(hidden);
    // The system backdrop is a fixed rectangle behind the window: it would stay behind the
    // empty strip, so it is off while the bar is out.
    let s = settings::current();
    dwm::set_material(HWND(h as *mut _), if hidden { "none" } else { &s.material });
  }

  /// Lets the mouse through a slid-out bar (auto-hide).
  pub fn set_click_through(&self, h: isize, on: bool) {
    if let Some(slot) = self.slot_by_hwnd(h) {
      slot.bar.window().with_winit_window(|w| {
        let _ = w.set_cursor_hittest(!on);
      });
    }
  }

  /// Sizes the icons for the sharpest bar: each icon is rendered once, at the largest scale of
  /// any bar (a lower-DPI monitor scales it down a little, which stays sharp). Called when a
  /// bar opens, moves between monitors or changes DPI.
  pub fn rescale(&self) {
    let scale = self.bars.borrow().iter().map(|s| s.bar.window().scale_factor()).fold(1.0f32, f32::max);
    let px = icon_pixels(settings::bar_height(), scale);
    if px != self.icon_px.get() {
      self.icon_px.set(px);
      self.icons.borrow_mut().clear();
      self.pending.borrow_mut().clear();
      self.failed.borrow_mut().clear();
      self.refresh_apps();
      self.refresh_menu();
    }
  }

  /// Everything a bar shows besides the settings: the state the controller already holds.
  fn push_state(&self, bar: &Bar) {
    let (pc, hidden) = {
      let st = self.st.borrow();
      (st.pinned_count, st.taskbar_hidden)
    };
    bar.set_pinned_count(pc);
    bar.set_taskbar_hidden(hidden);
    self.refresh_menu();
    self.refresh_status();
  }

  fn wire(self: &Rc<Self>, bar: &Bar, device: &str) {
    macro_rules! on {
      ($setter:ident, |$c:ident $(, $a:ident)*| $body:expr) => {{
        let $c = self.clone();
        bar.$setter(move |$($a),*| $body);
      }};
    }
    let dev = device.to_string();
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_start_clicked(move || c.start_clicked(&dev));
    }
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_search_clicked(move || c.search_clicked(&dev));
    }
    on!(on_task_view_clicked, |c| {
      c.close_menu();
      keyhook::win_combo(Some(VK_TAB));
    });
    on!(on_app_clicked, |c, i| c.app_clicked(i));
    on!(on_app_middle, |c, i| c.app_middle(i));
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_app_menu(move |i| c.open_menu(i, &dev));
    }
    on!(on_reorder, |c, from, to| c.reorder(from, to));
    bar.on_drag_target(|from, dx, slot, count| {
      groups::drag_target(from.max(0) as usize, dx, slot, count.max(0) as usize) as i32
    });
    on!(on_menu_pin, |c| c.menu_pin());
    on!(on_menu_new_window, |c| c.menu_new_window());
    on!(on_menu_close_windows, |c| c.menu_close_windows());
    on!(on_menu_cancel, |c| c.close_menu());
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_tray_clicked(move |x, y| c.tray_clicked(&dev, x, y));
    }
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_status_clicked(move |x, y| c.status_clicked(&dev, x, y));
    }
    on!(on_status_wheel, |c, d| c.status_wheel(d));
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_clock_clicked(move |x, y| c.clock_clicked(&dev, x, y));
    }
    on!(on_gear_clicked, |c| {
      c.close_menu();
      crate::settings_view::open();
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
    let dark = theme::is_dark(&s.theme, theme::system_prefers_dark());
    let colors = theme::derive(&s, dark);
    let edge = settings::bar_edge() as i32;
    self.each(|bar| {
      theme::apply_colors!(bar, Theme, &colors, s.bar_height as f32);
      bar.set_edge(edge);
      bar.set_show_search(s.show_search_button);
      bar.set_show_task_view(s.show_task_view_button);
      bar.set_show_taskbar_toggle(s.show_taskbar_toggle);
      bar.set_align_left(s.app_alignment == "left");
      bar.set_show_percent(s.show_battery_percent);
    });
    // A changed material applies to the windows that exist (hidden auto-hide bars keep none).
    let slots: Vec<Rc<Slot>> = self.bars.borrow().clone();
    for slot in slots.iter().filter(|s| s.hwnd.get() != 0 && !s.bar.get_hidden()) {
      dwm::backdrop(HWND(slot.hwnd.get() as *mut _), false, &s.material, dark);
    }
    self.st.borrow_mut().settings = s;
    self.update_clock();
    self.rescale();
  }

  // --- clock --------------------------------------------------------------------------------------

  fn update_clock(&self) {
    let (gen_now, s) = {
      let mut st = self.st.borrow_mut();
      st.clock_gen = st.clock_gen.wrapping_add(1);
      (st.clock_gen, st.settings.clone())
    };
    let t = clock::now();
    let time: SharedString = clock::format_time(&t, s.clock24h, s.clock_seconds).into();
    let date: SharedString = if s.show_date { clock::format_date(&t).into() } else { SharedString::new() };
    let hours: SharedString = clock::format_hour(&t, s.clock24h).into();
    let minutes: SharedString = format!("{:02}", t.minute).into();
    let short: SharedString = if s.show_date { clock::format_day_month(&t).into() } else { SharedString::new() };
    self.each(|bar| {
      bar.set_time(time.clone());
      bar.set_date(date.clone());
      bar.set_hours(hours.clone());
      bar.set_minutes(minutes.clone());
      bar.set_date_short(short.clone());
    });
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
    self.st.borrow_mut().taskbar_hidden = hidden;
    self.each(|bar| bar.set_taskbar_hidden(hidden));
    self.refresh_apps();
    self.refresh_status();
  }

  fn on_event(&self, ev: Event) {
    crate::quick_view::on_event(&ev);
    crate::center_view::on_event(&ev);
    crate::menus::on_event(&ev);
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
        self.st.borrow_mut().taskbar_hidden = h;
        self.each(|bar| bar.set_taskbar_hidden(h));
      }
      Event::TrayChanged(icons) => crate::tray_view::on_changed(icons),
      // Quick settings, notification center and the menus come in later phases.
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
      // A load requested before a scale change is stale: drop it.
      Some(p) if px == self.icon_px.get() && p.size == px && p.rgba.len() == (px * px * 4) as usize => {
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
    {
      let mut st = self.st.borrow_mut();
      st.groups = new_groups;
      st.pinned_count = pinned_count as i32;
    }
    self.each(|bar| bar.set_pinned_count(pinned_count as i32));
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

  fn open_menu(&self, i: i32, device: &str) {
    let Some(g) = self.group(i) else { return };
    // Opening on another bar closes the strip of the first one.
    self.each(|bar| bar.set_menu_open(false));
    let fg = {
      let mut st = self.st.borrow_mut();
      st.menu_key = Some(g.key.clone());
      st.menu_bar = Some(device.to_string());
      st.windows.iter().find(|w| w.is_active).map_or(0, |w| w.hwnd)
    };
    self.st.borrow_mut().menu_fg = fg;
    self.refresh_menu();
    let slot = self.bars.borrow().iter().find(|s| s.device == device).cloned();
    if let Some(slot) = slot {
      // Settle the closed state first so the enter animation plays (see Bar.menu-opacity).
      let _ = slot.bar.get_menu_opacity();
      slot.bar.set_menu_open(true);
    }
    self.menu_timer.start(TimerMode::SingleShot, MENU_IDLE, || with_ctl(|c| c.close_menu()));
  }

  fn refresh_menu(&self) {
    let g = {
      let st = self.st.borrow();
      st.menu_key.as_ref().and_then(|k| st.groups.iter().find(|g| &g.key == k).cloned())
    };
    let Some(g) = g else { return };
    let icon = self.icon(&g.icon_key);
    self.each(|bar| {
      bar.set_menu_name(g.name.as_str().into());
      bar.set_menu_has_icon(icon.is_some());
      bar.set_menu_icon(icon.clone().unwrap_or_default());
      bar.set_menu_pinned(g.pinned.is_some());
      bar.set_menu_windows(g.windows.len() as i32);
    });
  }

  fn close_menu(&self) {
    let was_open = {
      let mut st = self.st.borrow_mut();
      st.menu_bar = None;
      st.menu_key.take().is_some()
    };
    if was_open {
      self.menu_timer.stop();
      self.each(|bar| bar.set_menu_open(false));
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

  fn start_clicked(&self, device: &str) {
    self.close_menu();
    if settings::replace_start() {
      popups::toggle(PopupKind::Launcher, Anchor::Monitor(device.to_string()), "apps");
    } else {
      keyhook::win_combo(None);
    }
  }

  fn search_clicked(&self, device: &str) {
    self.close_menu();
    if settings::replace_search() {
      popups::toggle(PopupKind::Launcher, Anchor::Monitor(device.to_string()), "search");
    } else {
      keyhook::win_combo(Some(VK_S));
    }
  }

  /// The anchor of a button whose center is `(x, y)` logical px in the bar window of `device`.
  fn bar_anchor(&self, device: &str, x: f32, y: f32) -> Option<Anchor> {
    let slot = self.bars.borrow().iter().find(|s| s.device == device).cloned()?;
    let hwnd = slot.hwnd.get();
    let g = appbar::geom(HWND(hwnd as *mut _))?;
    let scale = slot.bar.window().scale_factor();
    let point = (g.bar.left + (x * scale).round() as i32, g.bar.top + (y * scale).round() as i32);
    Some(Anchor::Bar { device: device.to_string(), hwnd, point })
  }

  /// The tray button's center is `(x, y)` logical px in the bar window of `device`.
  fn tray_clicked(&self, device: &str, x: f32, y: f32) {
    self.close_menu();
    if let Some(anchor) = self.bar_anchor(device, x, y) {
      popups::toggle(PopupKind::Tray, anchor, "");
    }
  }

  /// Win+A / the quick-settings hotkey: next to the end of the primary monitor's bar (140 logical
  /// px from it, like the web), or the corner of the primary monitor when it has no bar.
  pub fn toggle_quick_hotkey(&self) {
    self.close_menu();
    popups::toggle(PopupKind::Quick, self.hotkey_anchor(140.0), "");
  }

  /// Win+N (when Choc replaces the notification center): at the very end of the primary bar.
  pub fn toggle_center_hotkey(&self) {
    self.close_menu();
    popups::toggle(PopupKind::Center, self.hotkey_anchor(0.0), "");
  }

  /// Win+P / Win+K / Win+V / Win+X. Project and cast open at the end of the primary bar (like
  /// quick settings), the power menu at its start (next to Start), the clipboard is centered and
  /// needs no bar.
  pub fn toggle_menu_hotkey(&self, kind: PopupKind) {
    self.close_menu();
    let anchor = match kind {
      PopupKind::PowerMenu => self.hotkey_anchor_at(None),
      PopupKind::Clipboard => Anchor::Primary,
      _ => self.hotkey_anchor_at(Some(0.0)),
    };
    popups::toggle(kind, anchor, "");
  }

  /// `off` logical px from the end of the primary monitor's bar, or the primary monitor's corner
  /// when it has no bar.
  fn hotkey_anchor(&self, off: f32) -> Anchor {
    self.hotkey_anchor_at(Some(off))
  }

  /// `Some(off)`: `off` logical px from the end of the primary bar; `None`: its start.
  fn hotkey_anchor_at(&self, off: Option<f32>) -> Anchor {
    let primary = appbar::monitors().into_iter().find(|m| m.primary).map(|m| m.device);
    let slot = primary.and_then(|d| self.bars.borrow().iter().find(|s| s.device == d).cloned());
    let anchor = slot.and_then(|slot| {
      let hwnd = slot.hwnd.get();
      let g = appbar::geom(HWND(hwnd as *mut _))?;
      let (cx, cy) = ((g.bar.left + g.bar.right) / 2, (g.bar.top + g.bar.bottom) / 2);
      let vertical = g.edge == settings::EDGE_LEFT || g.edge == settings::EDGE_RIGHT;
      let point = match off {
        Some(off) => {
          let off = (off * slot.bar.window().scale_factor()).round() as i32;
          if vertical { (cx, (g.bar.bottom - off).max(g.bar.top)) } else { ((g.bar.right - off).max(g.bar.left), cy) }
        }
        None if vertical => (cx, g.bar.top),
        None => (g.bar.left, cy),
      };
      Some(Anchor::Bar { device: slot.device.clone(), hwnd, point })
    });
    anchor.unwrap_or(Anchor::Primary)
  }

  /// The tray flyout is open on the monitor `device` (None: closed): that bar's button turns.
  pub fn set_tray_open(&self, device: Option<&str>) {
    let slots: Vec<Rc<Slot>> = self.bars.borrow().clone();
    for s in slots {
      s.bar.set_tray_open(device == Some(s.device.as_str()));
    }
  }

  /// The status button's center is `(x, y)` logical px in the bar window of `device`.
  fn status_clicked(&self, device: &str, x: f32, y: f32) {
    self.close_menu();
    if settings::replace_quick() {
      if let Some(anchor) = self.bar_anchor(device, x, y) {
        popups::toggle(PopupKind::Quick, anchor, "");
      }
    } else {
      keyhook::win_combo(Some(VK_A));
    }
  }

  /// The clock's center is `(x, y)` logical px in the bar window of `device`.
  fn clock_clicked(&self, device: &str, x: f32, y: f32) {
    self.close_menu();
    if settings::replace_notifications() {
      if let Some(anchor) = self.bar_anchor(device, x, y) {
        popups::toggle(PopupKind::Center, anchor, "");
      }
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
    let st = self.st.borrow();
    self.each(|bar| {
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
    });
  }
}

fn launch(target: String) {
  spawn("launch", move || {
    if let Err(e) = windows_list::launch(target) {
      eprintln!("[bar] launch failed: {e}");
    }
  });
}
