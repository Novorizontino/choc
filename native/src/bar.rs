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
use choc_core::settings::{self, Role, Settings};
use choc_core::windows_list::{self, AppWindow};
use choc_core::{Event, keyhook, network, taskbar};
use slint::winit_030::WinitWindowAccessor;
use slint::{
  ComponentHandle, Image, Model, ModelRc, PhysicalPosition, PhysicalSize, Rgba8Pixel, SharedPixelBuffer, SharedString,
  Timer, TimerMode, VecModel,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_A, VK_D, VK_ESCAPE, VK_N, VK_S, VK_TAB, VK_X};

use crate::groups::{self, AppGroup, ClickAction};
use crate::icon_cache::{self, IconPixels, Lru};
use crate::popups::{self, Anchor, PopupKind};
use crate::{AppItem, Bar, Theme, app_menus, appbar, clock, dwm, menu_bar, status, theme};

/// Entries (one per icon and size): a dock keeps a ladder of sizes for each app, longer when the
/// bars are on monitors with different scales (about 30 sizes an app at 100 % and 150 %).
const ICON_CACHE_CAP: usize = 1600;
/// Largest bitmap ever rendered, in physical px.
const ICON_MAX_PX: u32 = 160;
/// Step of the dock's size ladder in physical px (BarLook.ico-step in look.slint).
const LADDER_STEP: u32 = 2;
/// Magnification of the dock's icon under the pointer (BarLook.dock-max in look.slint).
const DOCK_MAX: f32 = 1.4;
const ICON_RETRY: Duration = Duration::from_secs(15);
// Right-click menus of the status group, the clock and the taskbar (Windows' own entries).
const MENU_MIXER: &str = "mixer";
const MENU_SOUND: &str = "sound";
const MENU_TROUBLE_SOUND: &str = "trouble-sound";
const MENU_TROUBLE_NET: &str = "trouble-net";
const MENU_NETWORK: &str = "network";
const MENU_POWER: &str = "power";
const MENU_DATETIME: &str = "datetime";
const MENU_NOTIFS: &str = "notifs";
const MENU_TASKMGR: &str = "taskmgr";
const MENU_BAR_SETTINGS: &str = "bar-settings";

/// The Settings page an entry of the status / clock menus opens.
fn settings_uri(id: &str) -> Option<&'static str> {
  Some(match id {
    MENU_MIXER => "ms-settings:apps-volume",
    MENU_SOUND => "ms-settings:sound",
    MENU_TROUBLE_SOUND | MENU_TROUBLE_NET => "ms-settings:troubleshoot",
    MENU_NETWORK => "ms-settings:network",
    MENU_POWER => "ms-settings:powersleep",
    MENU_DATETIME => "ms-settings:dateandtime",
    MENU_NOTIFS => "ms-settings:notifications",
    _ => return None,
  })
}
/// How long a closed app's button fades out before it leaves the model: the Slint exit
/// (`Theme.exit-time`, 110 ms) plus a margin.
const LEAVE_MS: u64 = 130;

/// The model's row keys after a refresh: `new` in order, plus the old keys that are gone (and
/// not `dropped`) kept where they were: right after the nearest earlier old key that is kept.
fn merge_keys(old: &[String], new: &[String], dropped: &HashSet<String>) -> Vec<String> {
  let mut out = new.to_vec();
  for (p, k) in old.iter().enumerate() {
    if new.contains(k) || dropped.contains(k) {
      continue;
    }
    let after = old[..p].iter().rev().find_map(|q| out.iter().position(|o| o == q));
    out.insert(after.map_or(0, |i| i + 1), k.clone());
  }
  out
}

#[derive(Debug, PartialEq)]
enum EditPlan {
  /// Same rows in the same order.
  InPlace,
  /// Rows added and / or removed, the rest in the same order.
  Incremental,
  /// A reorder: recreate the rows.
  Rebuild,
}

fn edit_plan(old: &[String], target: &[String]) -> EditPlan {
  if old == target {
    return EditPlan::InPlace;
  }
  let kept_old = old.iter().filter(|k| target.contains(k));
  let kept_new = target.iter().filter(|k| old.contains(k));
  if kept_old.eq(kept_new) { EditPlan::Incremental } else { EditPlan::Rebuild }
}

/// The group index of model row `i`, given which rows are leaving; `None` for a leaving row.
fn group_index(leaving: &[bool], i: usize) -> Option<usize> {
  if *leaving.get(i)? {
    return None;
  }
  Some(leaving[..i].iter().filter(|l| !**l).count())
}

const WHEEL_MIN_GAP: Duration = Duration::from_millis(40);

struct State {
  settings: Settings,
  pinned: Vec<PinnedApp>,
  windows: Vec<AppWindow>,
  windows_seen: bool,
  pinned_seen: bool,
  groups: Vec<AppGroup>,
  /// Keys of the rows of the shared app model, in order. Longer than `groups` while a closed
  /// app's button is still fading out (`leaving`).
  row_keys: Vec<String>,
  /// Keys of the buttons fading out: still in the model, no longer in `groups`.
  leaving: HashSet<String>,
  /// Group key of the open app context menu.
  menu_key: Option<String>,
  /// The bar (monitor device, role) the app context menu was opened from.
  menu_bar: Option<(String, Role)>,
  /// The menu-bar menu open (monitor device, bar role, title index): its title is lit.
  bar_menu: Option<(String, Role, usize)>,
  /// What the rows of the open menu-bar menu do (their `Item::key`s index it).
  app_actions: Vec<app_menus::Action>,
  /// The user's order of the app buttons (app keys, see `groups::order_key`), shared by every bar.
  order: Vec<String>,
  /// Group key of the button being dragged (indices may shift if apps open or close meanwhile).
  drag_key: Option<String>,
  taskbar_hidden: bool,
  volume: Option<VolumeInfo>,
  battery: Option<BatteryStatus>,
  net: Option<NetworkStatus>,
  last_wheel: Option<Instant>,
  clock_gen: u32,
}

/// One bar window: one per monitor, or two (menu bar and dock) in the mac style.
struct Slot {
  /// Device name of its monitor.
  device: String,
  role: Role,
  bar: Bar,
  /// 0 until the window exists.
  hwnd: Cell<isize>,
  /// The menus of the window in front on its monitor (the menu bar's titles).
  front: RefCell<Option<app_menus::Front>>,
}

pub struct Controller {
  bars: RefCell<Vec<Rc<Slot>>>,
  /// Shared by every bar.
  model: Rc<VecModel<AppItem>>,
  st: RefCell<State>,
  icons: RefCell<Lru<Image>>,
  pending: RefCell<HashSet<String>>,
  failed: RefCell<HashMap<String, Instant>>,
  /// Resting size of the icons at the largest display scale, physical px (one of `icon_sizes`).
  icon_px: Cell<u32>,
  /// Every size rendered for an icon: just the resting one, or the dock's ladder up to its
  /// fully magnified size.
  icon_sizes: RefCell<Vec<u32>>,
  icon_tx: Sender<(String, Vec<u32>)>,
  clock_timer: Timer,
  /// Ends the fade-out of the closed apps' buttons (runs only while some are leaving).
  leave_timer: Timer,
  /// Ends the fade-out of the update button.
  update_timer: Timer,
  /// Whether the bar windows keep a full-size window region (every style but classic).
  region: Cell<bool>,
  /// Polls the pointer while a menu-bar menu is open (`menu_watch`); stopped otherwise.
  menu_watch: Timer,
  /// The leave rule's state and the clock it counts in (None while no menu-bar menu is open).
  menu_leave: RefCell<Option<(Instant, menu_bar::Leave)>>,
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
    log::warn!("[bar] could not start {name}: {e}");
  }
}

/// The pointer in physical screen px.
fn cursor_pos() -> (i32, i32) {
  let mut p = windows::Win32::Foundation::POINT::default();
  let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) };
  (p.x, p.y)
}

/// Whether Esc is held (the bar never has keyboard focus, so a drag polls it).
fn escape_down() -> bool {
  (unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } as u16) & 0x8000 != 0
}

/// Physical pixels of an icon: the logical size the bar style draws it at (app-button.slint:
/// Theme.ico, BarLook.f-ico) times the display scale. The bar draws the bitmap 1:1 when it
/// matches, as the software renderer scales images by nearest neighbour. The dock renders its
/// resting size (BarLook.dock-ico) plus a ladder up to the magnified one (`dock_ladder`). The mac
/// style's only icons are the dock's, which has a fixed height (`MAC_DOCK_HEIGHT`).
fn icon_pixels_for(style: usize, bar_h: f64, scale: f32) -> u32 {
  let (h, factor) = match style {
    DOCK_STYLE => (bar_h, 0.7),
    settings::MAC_STYLE => (settings::MAC_DOCK_HEIGHT, 0.7),
    FLOATING_STYLE => (bar_h, 0.56),
    _ => (bar_h, 0.6),
  };
  ((h * factor * scale as f64).round() as u32).clamp(16, ICON_MAX_PX)
}

/// Bitmap sizes of an icon, in `step` physical px: from `rest_lo`, its resting size on the bar
/// with the smallest display scale, to its largest size on the one with the largest scale
/// (`rest_hi` times the dock's magnification `max`; the last one may overshoot by less than a
/// step). Capped at `ICON_MAX_PX`. Every bar finds a bitmap within a pixel of each size it draws:
/// the software renderer scales by nearest neighbour, so a bitmap made for another monitor's
/// scale looked jagged at rest on the lower-scale monitor.
fn dock_ladder(rest_lo: u32, rest_hi: u32, max: f32, step: u32) -> Vec<u32> {
  let top = ((rest_hi as f32 * max).round() as u32).min(ICON_MAX_PX).max(rest_lo);
  (0..=(top - rest_lo).div_ceil(step.max(1))).map(|i| rest_lo + i * step.max(1)).collect()
}

/// Every bitmap size to render for the current style, for bars whose display scales run from
/// `lo` to `hi`: one size when all the bars share a scale and the style does not magnify.
fn icon_sizes(lo: f32, hi: f32) -> Vec<u32> {
  let style = settings::bar_style();
  let rest = |scale: f32| icon_pixels_for(style, settings::bar_height(), scale);
  let max = match style {
    DOCK_STYLE => DOCK_MAX,
    settings::MAC_STYLE => settings::MAC_DOCK_MAG as f32,
    _ => 1.0,
  };
  dock_ladder(rest(lo), rest(hi), max, LADDER_STEP)
}

/// The size in `sizes` closest to the resting size at the largest scale `hi`: what the menus
/// draw (`Controller::icon`).
fn rest_size(sizes: &[u32], hi: f32) -> u32 {
  let want = icon_pixels_for(settings::bar_style(), settings::bar_height(), hi);
  sizes.iter().copied().min_by_key(|s| s.abs_diff(want)).unwrap_or(want)
}

/// Key of one size of an icon in the cache.
fn size_key(key: &str, px: u32) -> String {
  format!("{px}|{key}")
}

/// Indexes of the floating bar and the dock in `settings::BAR_STYLES`.
const FLOATING_STYLE: usize = 1;
const DOCK_STYLE: usize = settings::DOCK_STYLE;

/// Creates the controller (it has no bars yet: `layout::apply_layout` adds one per monitor),
/// loads the initial state in the background and starts draining the core's events. `rx` comes
/// from `choc_core::events::subscribe()`.
pub fn install(rx: std::sync::mpsc::Receiver<Event>) -> Rc<Controller> {
  let settings = settings::current();
  let sizes = icon_sizes(1.0, 1.0);
  let (icon_tx, icon_rx) = channel::<(String, Vec<u32>)>();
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
      row_keys: Vec::new(),
      leaving: HashSet::new(),
      menu_key: None,
      menu_bar: None,
      bar_menu: None,
      app_actions: Vec::new(),
      order: Vec::new(),
      drag_key: None,
      taskbar_hidden: false,
      volume: None,
      battery: None,
      net: None,
      last_wheel: None,
      clock_gen: 0,
    }),
    icons: RefCell::new(Lru::new(ICON_CACHE_CAP)),
    pending: RefCell::new(HashSet::new()),
    failed: RefCell::new(HashMap::new()),
    icon_px: Cell::new(sizes[0]),
    icon_sizes: RefCell::new(sizes),
    icon_tx,
    clock_timer: Timer::default(),
    leave_timer: Timer::default(),
    update_timer: Timer::default(),
    region: Cell::new(false),
    menu_watch: Timer::default(),
    menu_leave: RefCell::new(None),
  });
  CTL.with(|c| *c.borrow_mut() = Some(ctl.clone()));
  // The lit menu-bar title follows the menu, however it closes.
  crate::context_menu::on_closed(|| with_ctl(|c| c.sync_menu_titles()));

  // Icon worker: Shell icon extraction is slow, so it runs on one background thread. The decoded
  // pixels (Send) come back to the UI thread, which builds the `slint::Image`.
  spawn("icons", move || {
    for (key, sizes) in icon_rx {
      let loaded = icon_cache::load_many(&key, &sizes);
      let _ = slint::invoke_from_event_loop(move || with_ctl(|c| c.icon_loaded(key, sizes, loaded)));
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
    let order = pinned::get_order();
    let _ = slint::invoke_from_event_loop(move || with_ctl(|c| c.set_order(order)));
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

  fn slot_of(&self, device: &str, role: Role) -> Option<Rc<Slot>> {
    self.bars.borrow().iter().find(|s| s.device == device && s.role == role).cloned()
  }

  fn slot_by_hwnd(&self, h: isize) -> Option<Rc<Slot>> {
    self.bars.borrow().iter().find(|s| s.hwnd.get() == h).cloned()
  }

  // --- bars (one per monitor) -------------------------------------------------------------------

  /// Adds and removes bars so there is exactly one per (monitor in `wanted`, role of the style).
  /// UI thread.
  pub fn sync_bars(self: &Rc<Self>, wanted: &[appbar::Monitor]) {
    let roles = settings::current_roles();
    let wanted_here = |device: &str, role: Role| roles.contains(&role) && wanted.iter().any(|m| m.device == device);
    let gone: Vec<(String, Role)> = self
      .bars
      .borrow()
      .iter()
      .filter(|s| !wanted_here(&s.device, s.role))
      .map(|s| (s.device.clone(), s.role))
      .collect();
    for (d, role) in gone {
      self.remove_bar(&d, role);
    }
    for m in wanted {
      for &role in roles {
        if self.slot_of(&m.device, role).is_none() {
          self.add_bar(&m.device, role);
        }
      }
    }
  }

  fn add_bar(self: &Rc<Self>, device: &str, role: Role) {
    let bar = match Bar::new() {
      Ok(b) => b,
      Err(e) => {
        log::warn!("[bar] could not create a {role:?} bar for {device}: {e}");
        return;
      }
    };
    // Place it on its monitor before the first show, so it opens with that monitor's scale.
    if let Some(rc) = appbar::initial_rect(device, role) {
      bar.window().set_position(PhysicalPosition::new(rc.left, rc.top));
      bar.window().set_size(PhysicalSize::new((rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32));
    }
    // A WM_CLOSE from outside (Task Manager's "End task", a script) must not hide the bar: it
    // would stay registered, an empty strip with no taskbar in it.
    bar.window().on_close_requested(|| slint::CloseRequestResponse::KeepWindowShown);
    bar.set_apps(ModelRc::from(self.model.clone()));
    self.wire(&bar, device, role);
    self.bars.borrow_mut().push(Rc::new(Slot {
      device: device.to_string(),
      role,
      bar: bar.clone_strong(),
      hwnd: Cell::new(0),
      front: RefCell::new(None),
    }));
    self.apply_settings();
    self.push_state(&bar);
    if let Err(e) = bar.show() {
      log::warn!("[bar] show failed on {device}: {e}");
    }
    let device = device.to_string();
    Timer::single_shot(Duration::ZERO, move || with_ctl(|c| c.finish_bar(device, role, 0)));
  }

  /// Once the bar's window exists: material, AppBar registration and dock.
  fn finish_bar(self: &Rc<Self>, device: String, role: Role, tries: u32) {
    let Some(slot) = self.slot_of(&device, role) else { return };
    let Some(h) = crate::hwnd_of(slot.bar.window()) else {
      if tries < 200 {
        Timer::single_shot(Duration::from_millis(16), move || with_ctl(|c| c.finish_bar(device, role, tries + 1)));
      } else {
        log::warn!("[bar] no window for the {role:?} bar on {device}");
      }
      return;
    };
    slot.hwnd.set(h.0 as isize);
    static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    if FIRST.swap(false, std::sync::atomic::Ordering::Relaxed) {
      crate::startup_mark("first bar shown");
    }
    let s = settings::current();
    dwm::backdrop(h, false, &s.bar_material(), theme::is_dark(&s.theme, theme::system_prefers_dark()));
    dwm::no_border(h);
    if let Err(e) = appbar::attach(h, &device, role) {
      log::warn!("[appbar] {e}");
    }
    crate::gel::update_targets();
    self.rescale();
    self.refresh_front_apps();
  }

  fn remove_bar(&self, device: &str, role: Role) {
    let slot = {
      let mut bars = self.bars.borrow_mut();
      let Some(i) = bars.iter().position(|s| s.device == device && s.role == role) else { return };
      bars.remove(i)
    };
    if self.st.borrow().menu_bar.as_ref().is_some_and(|(d, r)| d == device && *r == role) {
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

  /// The window handles of the bars that are not slid out (auto-hide).
  pub fn shown_hwnds(&self) -> Vec<isize> {
    self.bars.borrow().iter().filter(|s| !s.bar.get_hidden()).map(|s| s.hwnd.get()).filter(|&h| h != 0).collect()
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
    // The system backdrop is a fixed rectangle behind the window: it would show behind the
    // empty part of the strip, so it is off while the bar moves or is out (`settle` brings it
    // back once the bar is in).
    dwm::set_material(HWND(h as *mut _), "none");
    self.shadowless(h);
  }

  /// While a bar slides or is out: its window region (`appbar::apply_region`: the capsules'
  /// stretch of the strip, or the whole window). Across the bar it clips nothing (the content
  /// keeps its whole slide) but a window with a region gets no DWM shadow or frame, which would
  /// outline the empty part of the strip. Following the content with the region instead lags the
  /// software renderer's frames and cut the slide out short.
  fn shadowless(&self, h: isize) {
    appbar::apply_region(HWND(h as *mut _));
  }

  /// A bar finished sliding in: no region, and its system backdrop back.
  pub fn settle(&self, h: isize) {
    let Some(slot) = self.slot_by_hwnd(h) else { return };
    if slot.bar.get_hidden() {
      return;
    }
    // Every style but classic keeps its full-size region and has no system backdrop (the gel is
    // drawn by Slint): nothing to restore.
    if settings::bar_style() != 0 {
      return;
    }
    let hw = HWND(h as *mut _);
    dwm::clip(hw, None);
    dwm::set_material(hw, &settings::current().bar_material());
  }

  /// Parks a slid-out bar (auto-hide): click-through and cloaked. Cloaking hides what the empty
  /// strip could still show: DWM's frame border and shadow (stronger while the bar is the active
  /// window) and pixels the partial repaint of the slide may leave behind.
  pub fn park(&self, h: isize, on: bool) {
    if let Some(slot) = self.slot_by_hwnd(h) {
      slot.bar.window().with_winit_window(|w| {
        let _ = w.set_cursor_hittest(!on);
      });
      // Recording mode may have changed while the bar was out: its capture affinity follows
      // before it shows again.
      if !on {
        crate::gel::sync_affinity(HWND(h as *mut _));
      }
      dwm::cloak(HWND(h as *mut _), on);
    }
  }

  /// Sizes the icons for every bar: each icon is rendered at the sizes the bars draw it, from
  /// the smallest display scale to the largest (`icon_sizes`), so each monitor gets a bitmap
  /// made for it. Called when a bar opens, moves between monitors or changes DPI.
  pub fn rescale(&self) {
    let scales: Vec<f32> = self.bars.borrow().iter().map(|s| s.bar.window().scale_factor()).collect();
    let lo = scales.iter().copied().fold(f32::INFINITY, f32::min);
    let hi = scales.iter().copied().fold(1.0f32, f32::max);
    let lo = if lo.is_finite() { lo } else { hi };
    let sizes = icon_sizes(lo, hi);
    if sizes != *self.icon_sizes.borrow() {
      self.icon_px.set(rest_size(&sizes, hi));
      *self.icon_sizes.borrow_mut() = sizes;
      self.icons.borrow_mut().clear();
      self.pending.borrow_mut().clear();
      self.failed.borrow_mut().clear();
      self.refresh_apps();
    }
  }

  /// Everything a bar shows besides the settings: the state the controller already holds.
  fn push_state(&self, bar: &Bar) {
    let hidden = self.st.borrow().taskbar_hidden;
    bar.set_taskbar_hidden(hidden);
    let update = crate::updater::status();
    bar.set_update_shown(crate::updater::tip_text(&update).is_some());
    bar.set_update_busy(matches!(update, crate::updater::Status::Installing(_)));
    self.refresh_status();
  }

  /// The updater's status changed: the update button shows on every bar while an update is
  /// ready or downloading, and the tooltip on screen follows (the download's progress).
  pub fn update_status(&self, s: &crate::updater::Status) {
    let tip = crate::updater::tip_text(s);
    let busy = matches!(s, crate::updater::Status::Installing(_));
    // The button fades out before it goes (kept alive as `update-leaving`); at once without motion.
    let leaving = Cell::new(false);
    self.each(|b| {
      b.set_update_busy(busy);
      if tip.is_some() {
        b.set_update_leaving(false);
        b.set_update_shown(true);
      } else if b.get_update_shown() && crate::motion::enabled() {
        b.set_update_leaving(true);
        leaving.set(true);
      } else {
        b.set_update_leaving(false);
        b.set_update_shown(false);
      }
    });
    if leaving.get() {
      self.update_timer.start(TimerMode::SingleShot, Duration::from_millis(LEAVE_MS), || {
        with_ctl(|c| {
          c.each(|b| {
            if b.get_update_leaving() {
              b.set_update_shown(false);
              b.set_update_leaving(false);
            }
          });
        });
      });
    }
    crate::tooltip::update(tip.as_deref());
  }

  /// The pointer came over (`over`) or left the update button, centred at `(x, y)` logical px
  /// in the bar window of `device`.
  fn update_hover(&self, device: &str, role: Role, over: bool, x: f32, y: f32) {
    let tip = if over { crate::updater::tip_text(&crate::updater::status()) } else { None };
    match (tip, self.bar_anchor(device, role, x, y)) {
      (Some(text), Some(Anchor::Bar { hwnd, point, .. })) => crate::tooltip::show(&text, HWND(hwnd as *mut _), point),
      _ => crate::tooltip::hide(),
    }
  }

  /// Each menu bar names the app in front on its own monitor (and its menus act on that app's
  /// window there). A bar without a window yet is set once `finish_bar` attaches it.
  fn refresh_front_apps(&self) {
    let slots: Vec<Rc<Slot>> = self.bars.borrow().clone();
    for slot in slots {
      let h = slot.hwnd.get();
      if h == 0 {
        continue;
      }
      let monitor = windows_list::monitor_of(h);
      let (name, front): (SharedString, Option<(isize, String, String)>) = {
        let st = self.st.borrow();
        let front = menu_bar::front(&st.groups, monitor).map(|(_, w)| (w.hwnd, w.exe.clone(), w.app_id.clone()));
        (menu_bar::front_name(&st.groups, monitor).into(), front)
      };
      if slot.bar.get_app_name() != name {
        slot.bar.set_app_name(name);
      }
      slot.bar.set_has_app(front.is_some());
      self.sync_front_menus(&slot, front);
    }
  }

  /// The menu bar's titles follow the window in front (`app_menus::detect`, only when it changed:
  /// the items are read when a menu opens). A menu of this bar open for the old window closes.
  fn sync_front_menus(&self, slot: &Slot, front: Option<(isize, String, String)>) {
    let Some((hwnd, exe, app_id)) = front else { return };
    if slot.role != Role::MenuBar {
      return;
    }
    if slot.front.borrow().as_ref().is_some_and(|f| app_menus::still(f, hwnd)) {
      return;
    }
    let f = app_menus::detect(hwnd, &exe, &app_id);
    let same_titles = slot.front.borrow().as_ref().is_some_and(|o| o.titles == f.titles && o.app_menu == f.app_menu);
    if self.bar_menu_on(&slot.device, slot.role).is_some() {
      self.close_menu();
    }
    if !same_titles {
      let titles: Vec<SharedString> = f.titles.iter().map(|t| SharedString::from(t.as_str())).collect();
      slot.bar.set_menu_titles(ModelRc::new(VecModel::from(titles)));
      slot.bar.set_app_menu_first(f.app_menu);
    }
    *slot.front.borrow_mut() = Some(f);
  }

  fn wire(self: &Rc<Self>, bar: &Bar, device: &str, role: Role) {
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
      bar.on_start_menu(move || c.start_menu(&dev));
    }
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_search_clicked(move || c.search_clicked(&dev));
    }
    on!(on_task_view_clicked, |c| {
      c.close_menu();
      keyhook::win_combo(Some(VK_TAB));
    });
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_app_clicked(move |i, x, y| c.app_clicked(i, &dev, role, x, y));
    }
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_app_hover(move |i, over, x, y| c.app_hover(i, over, &dev, role, x, y));
    }
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_menu_pressed(move |i, x, y, w, h| c.menu_bar_pressed(i, &dev, role, (x, y), (w, h)));
    }
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_menu_hovered(move |i, x, y| c.menu_bar_hovered(i, &dev, role, x, y));
    }
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_menu_placed(move |i, x, y| c.menu_bar_placed(i, &dev, role, x, y));
    }
    let titles: Vec<SharedString> = menu_bar::titles().into_iter().map(SharedString::from).collect();
    bar.set_menu_titles(ModelRc::new(VecModel::from(titles)));
    on!(on_app_middle, |c, i| c.app_middle(i));
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_app_menu(move |i, x, y| c.open_menu(i, &dev, role, x, y));
    }
    on!(on_reorder, |c, from, to| c.reorder(from, to));
    on!(on_drag_begin, |c, i, along, across| c.drag_begin(i, along, across));
    bar.on_drag_cancel(|across| groups::cancels_drag(across) || escape_down());
    bar.on_drag_offset(|from, dx, slot, count| {
      groups::drag_offset(from.max(0) as usize, dx, slot, count.max(0) as usize)
    });
    bar.on_drag_target(|from, dx, slot, count| {
      groups::drag_target(from.max(0) as usize, dx, slot, count.max(0) as usize) as i32
    });
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_tray_clicked(move |x, y| c.tray_clicked(&dev, role, x, y));
    }
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_status_clicked(move |x, y| c.status_clicked(&dev, role, x, y));
    }
    on!(on_status_wheel, |c, d| c.status_wheel(d));
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_clock_clicked(move |x, y| c.clock_clicked(&dev, role, x, y));
    }
    on!(on_gear_clicked, |c| {
      c.close_menu();
      crate::settings_view::toggle();
    });
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_status_menu(move |part, x, y| c.status_menu(part, &dev, role, x, y));
    }
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_clock_menu(move |x, y| c.clock_menu(&dev, role, x, y));
    }
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_bar_menu(move |x, y| c.taskbar_menu(&dev, role, x, y));
    }
    {
      let dev = dev.clone();
      bar.on_spans(move |a0, l0, a1, l1, a2, l2| appbar::set_spans(&dev, role, Some([a0, l0, a1, l1, a2, l2])));
    }
    on!(on_update_clicked, |c| {
      c.close_menu();
      crate::tooltip::hide();
      crate::updater::install();
    });
    {
      let (c, dev) = (self.clone(), dev.clone());
      bar.on_update_hover(move |over, x, y| c.update_hover(&dev, role, over, x, y));
    }
    on!(on_taskbar_toggle_clicked, |c| c.taskbar_toggle());
    on!(on_sliver_clicked, |c| {
      c.close_menu();
      keyhook::win_combo(Some(VK_D));
    });
  }

  // --- settings / theme -------------------------------------------------------------------------

  /// Only the theme tokens of every bar (the animation setting changed, `crate::apply_motion`).
  pub fn apply_tokens(&self, colors: &theme::Colors) {
    for slot in self.bars.borrow().iter() {
      theme::apply_colors!(slot.bar, Theme, colors, settings::bar_spec(slot.role).height as f32);
    }
  }

  /// Applies the current settings to the bar (startup; call again when settings change).
  pub fn apply_settings(&self) {
    let s = settings::current();
    let dark = theme::is_dark(&s.theme, theme::system_prefers_dark());
    let colors = theme::derive(&s, dark);
    let slots: Vec<Rc<Slot>> = self.bars.borrow().clone();
    // Each bar takes the edge, look and gaps its role resolves.
    for slot in &slots {
      let spec = settings::bar_spec(slot.role);
      let bar = &slot.bar;
      theme::apply_colors!(bar, Theme, &colors, spec.height as f32);
      bar.set_edge(spec.edge as i32);
      bar.set_bar_style(spec.style as i32);
      bar.set_gap_out(spec.gaps.0 as f32);
      bar.set_gap_in(spec.gaps.1 as f32);
      bar.set_apps_only(spec.apps_only);
      // Only the mac dock spaces and magnifies its icons its own way; the main bar of the menu
      // bar option keeps its style's look.
      let mac_dock = slot.role == Role::Dock;
      bar.set_mac_dock(mac_dock);
      bar.set_dock_max(if mac_dock { settings::MAC_DOCK_MAG as f32 } else { DOCK_MAX });
      // The menu bar has no app buttons (they are the other bar's).
      bar.set_hide_apps(slot.role == Role::MenuBar);
      bar.set_menu_bar(slot.role == Role::MenuBar);
      // A bar without capsules has no spans to clip its window to (the capsule styles tell
      // theirs through `on_spans`).
      if !(1..=4).contains(&spec.style) {
        appbar::set_spans(&slot.device, slot.role, None);
      }
      bar.set_show_search(s.show_search_button);
      bar.set_show_task_view(s.show_task_view_button);
      bar.set_show_taskbar_toggle(s.show_taskbar_toggle);
      bar.set_align_left(s.app_alignment == "left" && !mac_dock);
      bar.set_show_percent(s.show_battery_percent);
    }
    // A changed material applies to the windows that exist (hidden auto-hide bars keep none).
    let material = s.bar_material();
    let region = s.keeps_region();
    let region_changed = self.region.replace(region) != region;
    for slot in slots.iter().filter(|s| s.hwnd.get() != 0 && !s.bar.get_hidden()) {
      let hw = HWND(slot.hwnd.get() as *mut _);
      dwm::backdrop(hw, false, &material, dark);
      // The region of the capsule styles follows every dock (appbar.rs); classic has none.
      if region {
        appbar::apply_region(hw);
      } else if region_changed {
        dwm::clip(hw, None);
      }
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
    let hours: SharedString = clock::format_hour(&t, s.clock24h).into();
    let minutes: SharedString = format!("{:02}", t.minute).into();
    let date: SharedString = if s.show_date { clock::format_date(&t).into() } else { SharedString::new() };
    self.each(|bar| {
      bar.set_date(date.clone());
      bar.set_time(time.clone());
      bar.set_hours(hours.clone());
      bar.set_minutes(minutes.clone());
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
        appbar::taskbar_hidden_changed(h);
      }
      Event::TrayChanged(icons) => crate::tray_view::on_changed(icons),
      // Quick settings, notification center and the menus come in later phases.
      _ => {}
    }
  }

  // --- apps ------------------------------------------------------------------------------------------

  /// The resting-size bitmap of an icon (what menus and the classic styles draw).
  fn icon(&self, key: &str) -> Option<Image> {
    if key.is_empty() {
      return None;
    }
    let img = self.icons.borrow_mut().get(&size_key(key, self.icon_px.get())).cloned();
    if img.is_none() {
      self.request(key);
    }
    img
  }

  /// The dock's ladder of one icon, smallest first; empty unless the style has a ladder. A size
  /// missing from the cache is filled with the resting bitmap (and the whole icon is requested).
  fn ladder(&self, key: &str, rest: Option<&Image>) -> Vec<Image> {
    let sizes = self.icon_sizes.borrow().clone();
    let Some(rest) = rest.filter(|_| sizes.len() > 1) else { return Vec::new() };
    let mut missing = false;
    let ladder = sizes
      .iter()
      .map(|&px| {
        self.icons.borrow_mut().get(&size_key(key, px)).cloned().unwrap_or_else(|| {
          missing = true;
          rest.clone()
        })
      })
      .collect();
    if missing {
      self.request(key);
    }
    ladder
  }

  /// Asks the worker for every size of an icon, once.
  fn request(&self, key: &str) {
    let retry_later = self.failed.borrow().get(key).is_some_and(|t| t.elapsed() < ICON_RETRY);
    if !retry_later && self.pending.borrow_mut().insert(key.to_string()) {
      let _ = self.icon_tx.send((key.to_string(), self.icon_sizes.borrow().clone()));
    }
  }

  fn icon_loaded(&self, key: String, sizes: Vec<u32>, loaded: Option<Vec<IconPixels>>) {
    self.pending.borrow_mut().remove(&key);
    // A load requested before a scale or style change is stale: drop it.
    let valid = *self.icon_sizes.borrow() == sizes;
    match loaded {
      Some(all) if valid && all.len() == sizes.len() && all.iter().zip(&sizes).all(|(p, &px)| p.size == px && p.rgba.len() == (px * px * 4) as usize) => {
        for p in all {
          let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&p.rgba, p.size, p.size);
          self.icons.borrow_mut().insert(size_key(&key, p.size), Image::from_rgba8(buf));
        }
        self.refresh_apps();
      }
      Some(_) if !valid => {}
      _ => {
        self.failed.borrow_mut().insert(key, Instant::now());
      }
    }
  }

  fn item_for(&self, g: &AppGroup) -> AppItem {
    let icon = self.icon(&g.icon_key);
    let icons = ModelRc::new(VecModel::from(self.ladder(&g.icon_key, icon.as_ref())));
    AppItem {
      icons,
      name: g.name.as_str().into(),
      tip: groups::tooltip(g).into(),
      has_icon: icon.is_some(),
      icon: icon.unwrap_or_default(),
      running: g.running,
      active: g.active,
      multi: g.windows.len() > 1,
      pinned: g.pinned.is_some(),
      enter: false,
      leaving: false,
    }
  }

  fn refresh_apps(&self) {
    self.refresh_apps_inner(false);
  }

  /// The fade-out of the closed apps' buttons is over: take them out of the model.
  fn finish_leaving(&self) {
    self.refresh_apps_inner(true);
  }

  /// Rebuilds the app buttons. A new app's button is inserted (it fades in); a closed one stays as
  /// a `leaving` row for the exit and is dropped by `finish_leaving` (at once when motion is off).
  /// Rows are updated in place when they can be, so hover and running animations survive; a pure
  /// reorder recreates them (they are already where the drag dropped them).
  fn refresh_apps_inner(&self, drop_leaving: bool) {
    let new_groups = {
      let st = self.st.borrow();
      let mut g = groups::build_groups(&st.pinned, &st.windows);
      groups::apply_order(&mut g, &st.order);
      g
    };
    let new_keys: Vec<String> = new_groups.iter().map(|g| g.key.clone()).collect();
    let old_keys = self.st.borrow().row_keys.clone();
    // Without motion nothing lingers: whatever is gone is dropped now.
    let dropped: HashSet<String> = if drop_leaving || !crate::motion::enabled() {
      old_keys.iter().filter(|k| !new_keys.contains(k)).cloned().collect()
    } else {
      HashSet::new()
    };
    let target = merge_keys(&old_keys, &new_keys, &dropped);
    let items: Vec<AppItem> = target
      .iter()
      .map(|k| match new_groups.iter().find(|g| &g.key == k) {
        Some(g) => self.item_for(g),
        None => {
          // A closed app: its row as it was, now leaving.
          let mut it = old_keys.iter().position(|o| o == k).and_then(|i| self.model.row_data(i)).unwrap_or_default();
          it.leaving = true;
          it.enter = false;
          it
        }
      })
      .collect();
    // Every old row is still in the model here, so the old index of a key is its model index.
    let apply_in_place = |i: usize, mut item: AppItem| {
      let old = self.model.row_data(i);
      // A fresh ladder model never equals the old one (ModelRc compares by pointer): keep the
      // old model when it holds the same images, so a foreground change doesn't rewrite every row.
      if let Some(old) = &old {
        if same_images(&old.icons, &item.icons) {
          item.icons = old.icons.clone();
        }
        item.enter = old.enter;
      }
      if old.as_ref() != Some(&item) {
        self.model.set_row_data(i, item);
      }
    };
    match edit_plan(&old_keys, &target) {
      EditPlan::InPlace => {
        for (i, item) in items.into_iter().enumerate() {
          apply_in_place(i, item);
        }
      }
      EditPlan::Incremental => {
        // Drop the rows that are gone (from the end, so indices hold), then walk the target:
        // existing rows update in place, new ones are inserted and play their entry.
        for i in (0..old_keys.len()).rev() {
          if !target.contains(&old_keys[i]) {
            self.model.remove(i);
          }
        }
        let mut cur: Vec<&String> = old_keys.iter().filter(|k| target.contains(k)).collect();
        // `cur` are the survivors in model order; row indices of the survivors are their position in it.
        for (t, item) in items.into_iter().enumerate() {
          if cur.get(t).is_some_and(|k| **k == target[t]) {
            apply_in_place(t, item);
          } else {
            let mut item = item;
            item.enter = true;
            self.model.insert(t, item);
            cur.insert(t, &target[t]);
          }
        }
      }
      EditPlan::Rebuild => self.model.set_vec(items),
    }
    let leaving: HashSet<String> = target.iter().filter(|k| !new_keys.contains(k)).cloned().collect();
    let started = leaving.iter().any(|k| !self.st.borrow().leaving.contains(k));
    {
      let mut st = self.st.borrow_mut();
      st.groups = new_groups;
      st.row_keys = target;
      st.leaving = leaving;
    }
    if started {
      self.leave_timer.start(TimerMode::SingleShot, Duration::from_millis(LEAVE_MS), || {
        with_ctl(|c| c.finish_leaving());
      });
    }
    // The windows' z-order and monitors change with every foreground event and move.
    self.refresh_front_apps();
    // The group of an open context menu may be gone (window closed, unpinned).
    let menu_gone = {
      let st = self.st.borrow();
      st.menu_key.as_ref().is_some_and(|k| !st.groups.iter().any(|g| &g.key == k))
    };
    if menu_gone {
      self.close_menu();
    }
    // The windows of the group whose previews are open changed (or the group is gone).
    if let Some(k) = crate::previews::open_key() {
      let g = self.st.borrow().groups.iter().find(|g| g.key == k).cloned();
      crate::previews::refresh(g.filter(|g| !g.windows.is_empty()).map(|g| self.preview_data(&g)));
    }
  }

  /// The group of the button at model row `i` (leaving rows have none, and shift the rest).
  fn group(&self, i: i32) -> Option<AppGroup> {
    let gi = {
      let st = self.st.borrow();
      let flags: Vec<bool> = st.row_keys.iter().map(|k| st.leaving.contains(k)).collect();
      group_index(&flags, usize::try_from(i).ok()?)?
    };
    self.st.borrow().groups.get(gi).cloned()
  }

  /// Number of non-leaving rows before model row `i`: where a drop at row `i` lands in `groups`.
  fn slot_for_row(&self, i: i32) -> usize {
    let st = self.st.borrow();
    let flags: Vec<bool> = st.row_keys.iter().map(|k| st.leaving.contains(k)).collect();
    let i = usize::try_from(i).unwrap_or(0).min(flags.len());
    flags[..i].iter().filter(|l| !**l).count()
  }

  /// Left click on app button `i` of the bar on `device`, whose centre is `(x, y)` logical px in
  /// that bar's window.
  fn app_clicked(&self, i: i32, device: &str, role: Role, x: f32, y: f32) {
    let Some(g) = self.group(i) else { return };
    let action = groups::click_action(&g);
    if action == ClickAction::Pick {
      self.open_previews(&g, device, role, x, y);
      return;
    }
    self.close_menu();
    match action {
      ClickAction::Nothing | ClickAction::Pick => {}
      ClickAction::Launch(target) => launch(target),
      ClickAction::Toggle(h) => spawn("toggle", move || {
        let _ = windows_list::toggle_window(h);
      }),
    }
  }

  /// A group with several windows: its window previews (crate::previews), pinned, next to the
  /// button. A second click on the same button closes them.
  fn open_previews(&self, g: &AppGroup, device: &str, role: Role, x: f32, y: f32) {
    let Some(anchor) = self.bar_anchor(device, role, x, y) else { return };
    // The previews replace an app menu that is open (the popup manager hides it).
    {
      let mut st = self.st.borrow_mut();
      st.menu_bar = None;
      st.menu_key = None;
    }
    crate::previews::click(self.preview_data(g), anchor);
  }

  /// What the previews of group `g` show.
  fn preview_data(&self, g: &AppGroup) -> crate::previews::Data {
    let windows = g
      .windows
      .iter()
      .map(|w| crate::previews::Win {
        hwnd: w.hwnd,
        title: if w.title.trim().is_empty() { g.name.clone() } else { w.title.clone() },
        minimized: w.is_minimized,
        active: w.is_active,
      })
      .collect();
    crate::previews::Data { key: g.key.clone(), icon: self.icon(&g.icon_key), windows }
  }

  /// The pointer entered (`over`) or left app button `i` of the bar on `device` (centre `(x, y)`
  /// logical px in its window): the hover previews (crate::previews) decide what to show.
  fn app_hover(&self, i: i32, over: bool, device: &str, role: Role, x: f32, y: f32) {
    let g = self.group(i);
    if !over {
      crate::previews::button_leave(g.as_ref().map(|g| g.key.as_str()));
      return;
    }
    let Some(g) = g else { return };
    let target = if g.windows.is_empty() {
      None
    } else {
      self.bar_anchor(device, role, x, y).map(|a| (self.preview_data(&g), a))
    };
    let dragging = self.st.borrow().drag_key.is_some();
    crate::previews::button_enter(&g.key, target, dragging);
  }

  fn app_middle(&self, i: i32) {
    self.close_menu();
    if let Some(target) = self.group(i).as_ref().and_then(groups::launch_target) {
      launch(target);
    }
  }

  /// The saved order, read at startup.
  fn set_order(&self, order: Vec<String>) {
    self.st.borrow_mut().order = order;
    self.refresh_apps();
  }

  /// A press on button `i` moved: whether it becomes a drag (past the threshold along the bar).
  /// Remembers the dragged group so the drop moves the right one.
  fn drag_begin(&self, i: i32, along: f32, across: f32) -> bool {
    if !groups::starts_drag(along, across) {
      return false;
    }
    let Some(g) = self.group(i) else { return false };
    self.close_menu();
    self.st.borrow_mut().drag_key = Some(g.key);
    true
  }

  /// Merges `shown` (the keys of the buttons in on-screen order; every bar shows the same groups)
  /// into the order list and returns the new list, to be written with `pinned::save_order`.
  fn merge_order(&self, shown: &[String]) -> Vec<String> {
    let mut st = self.st.borrow_mut();
    st.order = pinned::merge_order(&st.order, shown, pinned::ORDER_CAP);
    st.order.clone()
  }

  /// The order keys of the buttons as shown.
  fn shown_keys(&self) -> Vec<String> {
    self.st.borrow().groups.iter().map(groups::order_key).collect()
  }

  /// Drop of a dragged button at slot `to`: any group can go anywhere (pinned and open apps
  /// interleaved). Every bar shares the model, so all of them update at once.
  fn reorder(&self, from: i32, to: i32) {
    // Model rows to group slots: a button still fading out holds a row but no group.
    let to_slot = self.slot_for_row(to);
    let from = self.slot_for_row(from) as i32;
    let keys = {
      let mut st = self.st.borrow_mut();
      let key = st.drag_key.take();
      let n = st.groups.len();
      // The group may have shifted (an app opened or closed during the drag): find it by key.
      let from = key
        .and_then(|k| st.groups.iter().position(|g| g.key == k))
        .unwrap_or(from.max(0) as usize);
      let to = to_slot.min(n.saturating_sub(1));
      if from >= n || from == to {
        return;
      }
      groups::reordered_ids(st.groups.iter().map(groups::order_key).collect(), from, to)
    };
    // New keys order: refresh_apps re-creates the buttons in place (no slide from old slots).
    let list = self.merge_order(&keys);
    self.refresh_apps();
    spawn("order", move || pinned::save_order(list));
  }

  // --- app context menu ---------------------------------------------------------------------------

  /// Right-click on app button `i` of the bar on `device`, whose centre is `(x, y)` logical px in
  /// that bar's window: the app's menu (crate::taskbar_menu: its jump list, then Choc's entries)
  /// opens next to the button. With Shift held, the window's system menu instead, like the
  /// Windows taskbar. The jump list comes from the last read at once and is read again off the
  /// UI thread; when it changed and the menu is still fresh, its rows are replaced in place.
  fn open_menu(&self, i: i32, device: &str, role: Role, x: f32, y: f32) {
    let Some(g) = self.group(i) else { return };
    let Some(anchor) = self.bar_anchor(device, role, x, y) else { return };
    {
      let mut st = self.st.borrow_mut();
      st.menu_key = Some(g.key.clone());
      st.menu_bar = Some((device.to_string(), role));
    }
    let hwnds: Vec<isize> = g.windows.iter().map(|w| w.hwnd).collect();
    let all_blocked = !hwnds.is_empty() && hwnds.iter().all(|h| app_menus::blocked(*h));
    let app_id = groups::menu_app_id(&g);
    let exe = groups::menu_exe(&g);
    let facts = crate::taskbar_menu::Facts {
      running: g.running,
      pinned: g.pinned.is_some(),
      windows: hwnds.len(),
      desktop: exe.as_deref().is_some_and(|e| groups::is_desktop_app(&app_id, e)),
      exe: exe.clone(),
      can_end: !hwnds.is_empty() && !all_blocked && windows_list::can_end_task(&hwnds, &app_id),
      all_blocked,
    };
    let system = shift_down() && !hwnds.is_empty();
    let jl_exe = exe.clone().unwrap_or_default();
    let shown = if system { None } else { choc_core::jumplist::cached(&app_id, &jl_exe) };
    let (items, acts) = match system.then(|| system_rows(&g, all_blocked)).filter(|(items, _)| !items.is_empty()) {
      Some(rows) => rows,
      None => crate::taskbar_menu::rows(&facts, shown.as_ref()),
    };
    let owner = format!("app:{}", g.key);
    APP_MENU.with(|m| {
      *m.borrow_mut() = Some(OpenAppMenu {
        owner: owner.clone(),
        key: g.key.clone(),
        acts,
        hwnds: hwnds.clone(),
        app_id: app_id.clone(),
        facts,
        shown: shown.clone(),
        system,
        opened: Instant::now(),
      })
    });
    let key = g.key.clone();
    let menu = crate::context_menu::Menu {
      heading: g.name.clone(),
      icon: self.icon(&g.icon_key),
      items,
      on_choose: Box::new(move |it, _| with_ctl(|c| c.menu_chosen(&key, it.key))),
      on_side: None,
      thumbs: g.windows.iter().map(|w| w.hwnd).collect(),
    };
    crate::context_menu::show_for(menu, anchor, &owner);
    if !system {
      spawn("jumplist", move || {
        let jl = choc_core::jumplist::read(&app_id, &jl_exe);
        let _ = slint::invoke_from_event_loop(move || with_ctl(|c| c.jumplist_read(&owner, jl)));
      });
    }
  }

  /// The jump list read for the app menu `owner`: its rows are replaced when it changed, the
  /// menu is still open (its open submenus follow, `context_menu::refresh`) and it opened moments
  /// ago (later, rows shifting under the pointer would be worse than a list one read behind; the
  /// next open has it anyway).
  fn jumplist_read(&self, owner: &str, jl: choc_core::jumplist::JumpList) {
    let rows = APP_MENU.with(|m| {
      let m = m.borrow();
      let m = m.as_ref().filter(|m| m.owner == owner && !m.system && m.opened.elapsed() < JUMPLIST_WAIT)?;
      (m.shown.as_ref() != Some(&jl) && !(m.shown.is_none() && jl.sections.is_empty()))
        .then(|| crate::taskbar_menu::rows(&m.facts, Some(&jl)))
    });
    let Some((items, acts)) = rows else { return };
    if crate::context_menu::refresh(owner, items) {
      APP_MENU.with(|m| {
        if let Some(m) = m.borrow_mut().as_mut() {
          m.acts = acts;
          m.shown = Some(jl);
        }
      });
    }
  }

  /// Menu `i` of the menu bar on `device` for the app in front on that monitor (None: no app
  /// in front, or no such menu). Records it as the app menu open, so other bar actions close it.
  fn menu_bar_menu(&self, i: usize, device: &str, role: Role) -> Option<crate::context_menu::Menu> {
    let slot = self.slot_of(device, role)?;
    let monitor = windows_list::monitor_of(slot.hwnd.get());
    let (key, hwnd, exe, app_id) = {
      let st = self.st.borrow();
      let (g, w) = menu_bar::front(&st.groups, monitor)?;
      (g.key.clone(), w.hwnd, w.exe.clone(), w.app_id.clone())
    };
    // The titles on screen were made for this window; if it changed meanwhile, they follow first.
    self.sync_front_menus(&slot, Some((hwnd, exe.clone(), app_id)));
    let front = slot.front.borrow().clone()?;
    let (items, actions) = self.front_items(&front, i, !exe.is_empty())?;
    if matches!(front.kind, app_menus::Kind::Hmenu(_)) && !front.blocked {
      // The app brings the menu's states up to date (as before showing it); the rows follow.
      let owner = menu_bar::owner(device, i);
      app_menus::refresh(hwnd, i, move || {
        let _ = slint::invoke_from_event_loop(move || with_ctl(|c| c.app_menu_refreshed(&owner, hwnd, i)));
      });
    }
    {
      let mut st = self.st.borrow_mut();
      st.menu_key = Some(key.clone());
      st.menu_bar = Some((device.to_string(), role));
      st.app_actions = actions;
    }
    let dev = device.to_string();
    Some(crate::context_menu::Menu {
      heading: String::new(),
      icon: None,
      items,
      on_choose: Box::new(move |it, _| with_ctl(|c| c.app_menu_chosen(&key, hwnd, it.key))),
      on_side: Some(Rc::new(move |dir| with_ctl(|c| c.menu_bar_side(&dev, role, i, dir)))),
      thumbs: Vec::new(),
    })
  }

  /// The rows of menu `i` for the front window `front` and what they do (None: no such menu).
  /// `has_exe`: the generic menus offer "Mostrar na pasta".
  fn front_items(&self, front: &app_menus::Front, i: usize, has_exe: bool) -> Option<(Vec<crate::context_menu::Item>, Vec<app_menus::Action>)> {
    let hwnd = front.hwnd;
    let maximized = windows_list::is_maximized(hwnd);
    let mut actions = Vec::new();
    let items = match front.kind {
      app_menus::Kind::Profile(b) => {
        let menu = app_menus::profile(b).into_iter().nth(i)?;
        app_menus::to_items(&menu.nodes, maximized, front.blocked, &mut actions)
      }
      app_menus::Kind::Hmenu(_) => app_menus::hmenu_items(hwnd, i, front.blocked, &mut actions)?,
      app_menus::Kind::Generic => {
        let mut items = menu_bar::items(i, maximized, has_exe);
        app_menus::keyed_generic(&mut items, &mut actions);
        if i == 1 {
          // Janela: the window's own system menu entries (Mover, Tamanho, an app's extras) before
          // "Fechar todas as janelas".
          let mut sys = app_menus::system_items(hwnd, front.blocked, &mut actions);
          if let Some(first) = sys.first_mut() {
            first.sep = true;
          }
          let at = items.len().saturating_sub(1);
          items.splice(at..at, sys);
        }
        items
      }
    };
    (!items.is_empty()).then_some((items, actions))
  }

  /// The app answered the refresh of its menu `i` (`app_menus::refresh`): when that menu is still
  /// open for the same window, its rows are read again in place.
  fn app_menu_refreshed(&self, owner: &str, hwnd: isize, i: usize) {
    if crate::context_menu::open_owner().as_deref() != Some(owner) {
      return;
    }
    let front = {
      let bars = self.bars.borrow();
      bars.iter().find_map(|s| s.front.borrow().clone().filter(|f| f.hwnd == hwnd))
    };
    let Some(front) = front else { return };
    let Some((items, actions)) = self.front_items(&front, i, true) else { return };
    if crate::context_menu::refresh(owner, items) {
      self.st.borrow_mut().app_actions = actions;
    }
  }

  /// A row of a menu-bar menu was chosen (`key` into the actions of the menu open): Choc's generic
  /// entries run here, the app's own commands go to it (`app_menus::run`).
  fn app_menu_chosen(&self, group: &str, hwnd: isize, key: u32) {
    let action = app_menus::action_of(&self.st.borrow().app_actions, key).cloned();
    self.st.borrow_mut().app_actions.clear();
    match action {
      Some(app_menus::Action::Generic(id)) => self.menu_bar_chosen(group, hwnd, id),
      Some(a) => {
        {
          let mut st = self.st.borrow_mut();
          st.menu_bar = None;
          st.menu_key = None;
        }
        app_menus::run(a, hwnd);
      }
      None => {}
    }
  }

  /// The menu-bar menu open on the bar `(device, role)`: its title index.
  fn bar_menu_on(&self, device: &str, role: Role) -> Option<usize> {
    let open = self.st.borrow().bar_menu.clone();
    let (d, _, i) = open.filter(|(d, r, _)| d == device && *r == role)?;
    (crate::context_menu::open_owner() == Some(menu_bar::owner(&d, i))).then_some(i)
  }

  /// Opens menu `i` of the bar in place of the one open there (no exit and enter): the panel
  /// gets the new entries and jumps under the title centred at `(x, y)`.
  fn switch_bar_menu(&self, i: usize, device: &str, role: Role, x: f32, y: f32, first: bool) -> bool {
    let Some(anchor) = self.bar_anchor(device, role, x, y) else { return false };
    let Some(menu) = self.menu_bar_menu(i, device, role) else { return false };
    let done = crate::context_menu::switch(menu, anchor, &menu_bar::owner(device, i), first);
    if done {
      self.st.borrow_mut().bar_menu = Some((device.to_string(), role, i));
    }
    self.sync_menu_titles();
    done
  }

  /// Left button down on title `i` of the menu bar on `device` (centre `c`, size `size`, logical
  /// px): opens that menu below it for the app in front on that monitor, or closes it when it is
  /// the one open (a menu of this bar open on another title switches to it in place). The menu
  /// opens on the press, not the release, so a drag to an entry and a release there runs it
  /// (`context_menu::track_press`). The bar never takes the activation, so the foreground window
  /// is still the target.
  fn menu_bar_pressed(&self, i: i32, device: &str, role: Role, c: (f32, f32), size: (f32, f32)) {
    let Ok(idx) = usize::try_from(i) else { return };
    let owner = menu_bar::owner(device, idx);
    let open_here = self.bar_menu_on(device, role);
    let opened = if open_here.is_some_and(|j| j != idx) {
      self.switch_bar_menu(idx, device, role, c.0, c.1, false)
    } else {
      let Some(anchor) = self.bar_anchor(device, role, c.0, c.1) else { return };
      let Some(menu) = self.menu_bar_menu(idx, device, role) else { return };
      crate::context_menu::show_for(menu, anchor, &owner);
      let opened = crate::context_menu::open_owner().as_deref() == Some(owner.as_str());
      self.st.borrow_mut().bar_menu = opened.then(|| (device.to_string(), role, idx));
      self.sync_menu_titles();
      opened
    };
    if opened && let Some(title) = self.title_area(device, role, c, size) {
      crate::context_menu::track_press(&owner, title);
    }
  }

  /// Where a title is on screen (physical px): its width, and the whole bar's thickness (the
  /// pointer released on the screen's edge above it is still on it).
  fn title_area(&self, device: &str, role: Role, c: (f32, f32), size: (f32, f32)) -> Option<popups::Area> {
    let slot = self.slot_of(device, role)?;
    let g = appbar::geom(HWND(slot.hwnd.get() as *mut _))?;
    let scale = slot.bar.window().scale_factor();
    let px = |v: f32| (v * scale).round() as i32;
    Some(popups::Area {
      left: g.bar.left + px(c.0 - size.0 / 2.0),
      top: g.bar.top,
      right: g.bar.left + px(c.0 + size.0 / 2.0),
      bottom: g.bar.bottom,
    })
  }

  /// The pointer entered title `i` (centre `(x, y)`): while a menu of this bar is open on another
  /// title, that title's menu takes its place at once, without a click.
  fn menu_bar_hovered(&self, i: i32, device: &str, role: Role, x: f32, y: f32) {
    let Ok(idx) = usize::try_from(i) else { return };
    if self.bar_menu_on(device, role).is_some_and(|j| j != idx) {
      self.switch_bar_menu(idx, device, role, x, y, false);
    }
  }

  /// Left / Right in the open menu `i` of the bar: asks the title beside for its place (it
  /// answers with `menu_bar_placed`, the bar knows where its titles are, Rust doesn't).
  fn menu_bar_side(&self, device: &str, role: Role, i: usize, dir: i32) {
    let Some(slot) = self.slot_of(device, role) else { return };
    let next = menu_bar::beside(i, dir, slot.bar.get_menu_titles().row_count());
    if next == i {
      return;
    }
    slot.bar.set_menu_request(next as i32);
    slot.bar.set_menu_request_gen(slot.bar.get_menu_request_gen().wrapping_add(1).max(0));
  }

  /// Title `i` answered `menu_bar_side` with its centre: the open menu moves there, with its
  /// first entry highlighted (the keyboard got there).
  fn menu_bar_placed(&self, i: i32, device: &str, role: Role, x: f32, y: f32) {
    let Ok(idx) = usize::try_from(i) else { return };
    if self.bar_menu_on(device, role).is_some_and(|j| j != idx) {
      self.switch_bar_menu(idx, device, role, x, y, true);
    }
  }

  /// Lights the title of the menu-bar menu that is open (and none when it closed).
  pub fn sync_menu_titles(&self) {
    let open = crate::context_menu::open_owner();
    let cur = {
      let mut st = self.st.borrow_mut();
      if st.bar_menu.as_ref().is_some_and(|(d, _, i)| open.as_deref() != Some(menu_bar::owner(d, *i).as_str())) {
        st.bar_menu = None;
      }
      st.bar_menu.clone()
    };
    let slots: Vec<Rc<Slot>> = self.bars.borrow().clone();
    for s in slots {
      let v = match &cur {
        Some((d, r, i)) if *d == s.device && *r == s.role => *i as i32,
        _ => -1,
      };
      if s.bar.get_menu_open() != v {
        s.bar.set_menu_open(v);
      }
    }
    self.sync_menu_watch(cur.is_some());
  }

  /// Runs the pointer poll only while a menu-bar menu is open (no idle timer).
  fn sync_menu_watch(&self, open: bool) {
    if !open {
      self.menu_watch.stop();
      self.menu_leave.borrow_mut().take();
      return;
    }
    if self.menu_watch.running() {
      return;
    }
    *self.menu_leave.borrow_mut() = Some((Instant::now(), menu_bar::Leave::new(crate::context_menu::keys(), cursor_pos())));
    self.menu_watch.start(TimerMode::Repeated, Duration::from_millis(menu_bar::WATCH_EVERY_MS), || {
      with_ctl(|c| c.menu_watch_tick());
    });
  }

  /// One poll: closes the open menu-bar menu when the pointer has been out of the menus' region
  /// (the titles' span, the menu window and its open submenus) for the grace.
  fn menu_watch_tick(&self) {
    let Some((device, role, _)) = self.st.borrow().bar_menu.clone() else { return };
    let Some(titles) = self.titles_span(&device, role) else { return };
    let pos = cursor_pos();
    // The submenus beside the menu count too.
    let inside = menu_bar::in_region(pos, titles, crate::context_menu::window_area(), menu_bar::REGION_SLACK)
      || crate::context_menu::on_submenu(pos, menu_bar::REGION_SLACK);
    let held = crate::context_menu::any_button_down();
    let close = {
      let mut guard = self.menu_leave.borrow_mut();
      let Some((t0, leave)) = guard.as_mut() else { return };
      leave.tick(t0.elapsed().as_millis() as u64, pos, inside, held, crate::context_menu::keys())
    };
    if close {
      self.menu_watch.stop();
      crate::context_menu::hide();
    }
  }

  /// The span of the bar's menu titles on screen (physical px), over the bar's full height; the
  /// whole bar when the titles haven't reported their place yet.
  fn titles_span(&self, device: &str, role: Role) -> Option<popups::Area> {
    let slot = self.slot_of(device, role)?;
    let g = appbar::geom(HWND(slot.hwnd.get() as *mut _))?;
    let (x, w) = (slot.bar.get_menu_span_x(), slot.bar.get_menu_span_w());
    if w <= 0.0 {
      return Some(popups::Area { left: g.bar.left, top: g.bar.top, right: g.bar.right, bottom: g.bar.bottom });
    }
    let scale = slot.bar.window().scale_factor();
    Some(popups::Area {
      left: g.bar.left + (x * scale).round() as i32,
      top: g.bar.top,
      right: g.bar.left + ((x + w) * scale).round() as i32,
      bottom: g.bar.bottom,
    })
  }

  /// An entry of a menu-bar menu was chosen: it acts on the window `hwnd` (the app in front when
  /// the menu opened) or on every window of its group `key`.
  fn menu_bar_chosen(&self, key: &str, hwnd: isize, id: &str) {
    {
      let mut st = self.st.borrow_mut();
      st.menu_bar = None;
      st.menu_key = None;
    }
    let Some(g) = self.st.borrow().groups.iter().find(|g| g.key == key).cloned() else { return };
    match id {
      menu_bar::NEW_WINDOW => {
        if let Some(target) = groups::launch_target(&g) {
          launch(target);
        }
      }
      menu_bar::REVEAL => {
        if let Some(w) = g.windows.iter().find(|w| w.hwnd == hwnd).filter(|w| !w.exe.is_empty()) {
          let exe = w.exe.clone();
          spawn("reveal", move || {
            if let Err(e) = windows_list::reveal_in_folder(&exe) {
              log::warn!("[bar] reveal failed: {e}");
            }
          });
        }
      }
      menu_bar::CLOSE => windows_list::close_window(hwnd),
      menu_bar::MINIMIZE => windows_list::minimize_window(hwnd),
      menu_bar::MAXIMIZE => windows_list::toggle_maximize(hwnd),
      menu_bar::CLOSE_ALL => {
        for w in &g.windows {
          windows_list::close_window(w.hwnd);
        }
      }
      _ => {}
    }
  }

  /// Hides the app context menu (another bar action, its group is gone, its bar removed).
  fn close_menu(&self) {
    let was_open = {
      let mut st = self.st.borrow_mut();
      st.menu_bar = None;
      st.menu_key.take().is_some()
    };
    if was_open {
      crate::context_menu::hide();
    }
    // Every bar action that closes the app menu also ends the window previews.
    crate::previews::hide();
  }

  /// An entry of the app context menu of the group `key` was chosen (the menu is already hidden):
  /// `row` is its key into the menu's acts.
  fn menu_chosen(&self, key: &str, row: u32) {
    {
      let mut st = self.st.borrow_mut();
      st.menu_bar = None;
      st.menu_key = None;
    }
    let Some(open) = APP_MENU.with(|m| m.borrow_mut().take()).filter(|m| m.key == key) else { return };
    let Some(act) = crate::taskbar_menu::act_of(&open.acts, row).cloned() else { return };
    let g = self.st.borrow().groups.iter().find(|g| g.key == key).cloned();
    use crate::taskbar_menu::Act;
    match act {
      Act::Jump(item) => spawn("jumplist-open", move || {
        if let Err(e) = choc_core::jumplist::open(&item) {
          log::warn!("[bar] jump list item failed: {e}");
        }
      }),
      Act::Launch => {
        if let Some(target) = g.as_ref().and_then(groups::launch_target) {
          launch(target);
        }
      }
      Act::Pin => {
        if let Some(g) = g {
          self.toggle_pin(&g);
        }
      }
      Act::Reveal(exe) => spawn("reveal", move || {
        if let Err(e) = windows_list::reveal_in_folder(&exe) {
          log::warn!("[bar] reveal failed: {e}");
        }
      }),
      Act::RunAsAdmin(exe) => spawn("runas", move || {
        if let Err(e) = windows_list::run_as_admin(&exe) {
          log::warn!("[bar] run as administrator failed: {e}");
        }
      }),
      Act::EndTask => {
        let (hwnds, app_id) = (open.hwnds, open.app_id);
        spawn("end-task", move || {
          let n = windows_list::end_task(&hwnds, &app_id);
          log::info!("[bar] end task: {n} process(es) ended");
        });
      }
      Act::CloseAll => {
        // Windows drops posts to elevated windows anyway (UIPI); skip them.
        for h in open.hwnds.iter().filter(|h| !app_menus::blocked(**h)) {
          windows_list::close_window(*h);
        }
      }
      Act::Sys { hwnd, sc } => app_menus::run(app_menus::Action::SysCommand { hwnd, sc }, hwnd),
      Act::RestoreAll => open.hwnds.iter().for_each(|h| windows_list::restore_window(*h)),
      Act::MinimizeAll => open.hwnds.iter().for_each(|h| windows_list::minimize_window(*h)),
    }
  }

  /// "Fixar / Desafixar da barra de tarefas" for group `g`, keeping its button where it is.
  fn toggle_pin(&self, g: &AppGroup) {
    match (&g.pinned, g.windows.first()) {
      (Some(p), _) => {
        // Keep the button where it is: save the on-screen order first. The unpinned windows
        // may report another app id than the pin did (versioned exe): carry the slot over.
        let mut list = self.merge_order(&self.shown_keys());
        if let Some(w) = g.windows.first() {
          list = pinned::renamed_key(&list, &groups::order_key(g), &w.app_id);
          self.st.borrow_mut().order = list.clone();
        }
        let id = p.id.clone();
        spawn("unpin", move || {
          pinned::save_order(list);
          pinned::unpin(id);
        });
      }
      (None, Some(w)) => {
        // Keep the button where it is: save the on-screen order first (the key stays the same).
        let list = self.merge_order(&self.shown_keys());
        let h = w.hwnd;
        spawn("pin", move || {
          pinned::save_order(list);
          if let Err(e) = pinned::pin_window_app(h) {
            log::warn!("[bar] pin failed: {e}");
          }
        });
      }
      (None, None) => {}
    }
  }

  /// Shows a right-click menu (no heading) of plain entries next to `(x, y)` in the `role` bar of
  /// `device`; `owner` makes a second right-click on the same spot close it.
  fn show_bar_menu(&self, device: &str, role: Role, x: f32, y: f32, items: Vec<crate::context_menu::Item>, owner: &str) {
    let Some(anchor) = self.bar_anchor(device, role, x, y) else { return };
    let menu = crate::context_menu::Menu {
      heading: String::new(),
      icon: None,
      items,
      on_choose: Box::new(|it, _| with_ctl(|c| c.bar_menu_chosen(it.id))),
      on_side: None,
      thumbs: Vec::new(),
    };
    crate::context_menu::show_for(menu, anchor, owner);
  }

  /// Right-click on the status group, on its network (0), volume (1) or battery (2) icon.
  fn status_menu(&self, part: i32, device: &str, role: Role, x: f32, y: f32) {
    use crate::context_menu::Item;
    let items = match part {
      0 => vec![
        Item::new(MENU_TROUBLE_NET, "Diagnosticar problemas de rede", ""),
        Item::new(MENU_NETWORK, "Configurações de rede e Internet", ""),
      ],
      1 => vec![
        Item::new(MENU_MIXER, "Abrir mixer de volume", ""),
        Item::new(MENU_SOUND, "Configurações de som", ""),
        Item::new(MENU_TROUBLE_SOUND, "Solucionar problemas de som", ""),
      ],
      _ => vec![Item::new(MENU_POWER, "Configurações de energia e suspensão", "")],
    };
    self.show_bar_menu(device, role, x, y, items, &format!("status:{part}"));
  }

  /// Right-click on the clock.
  fn clock_menu(&self, device: &str, role: Role, x: f32, y: f32) {
    use crate::context_menu::Item;
    let items = vec![
      Item::new(MENU_DATETIME, "Ajustar data e hora", ""),
      Item::new(MENU_NOTIFS, "Configurações de notificação", ""),
    ];
    self.show_bar_menu(device, role, x, y, items, "clock");
  }

  /// Right-click on the bar's empty space or a button with no menu of its own: the taskbar menu.
  fn taskbar_menu(&self, device: &str, role: Role, x: f32, y: f32) {
    use crate::context_menu::Item;
    let items = vec![
      Item::new(MENU_TASKMGR, "Gerenciador de Tarefas", ""),
      Item { sep: true, ..Item::new(MENU_BAR_SETTINGS, "Configurações da barra de tarefas", "") },
    ];
    self.show_bar_menu(device, role, x, y, items, "taskbar");
  }

  /// An entry of the status / clock / taskbar menus was chosen (the menu is already hidden).
  fn bar_menu_chosen(&self, id: &str) {
    match id {
      MENU_TASKMGR => launch("taskmgr.exe".into()),
      // Page 1 of the settings window is the bar's.
      MENU_BAR_SETTINGS => crate::settings_view::open_page(1),
      _ => {
        if let Some(uri) = settings_uri(id) {
          launch(uri.into());
        }
      }
    }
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

  /// Right-click on Start: what Win+X opens (Choc's power menu next to this Start button, or
  /// the Windows one).
  fn start_menu(&self, device: &str) {
    self.close_menu();
    if settings::replace_power() {
      popups::toggle(PopupKind::PowerMenu, self.anchor_on(Some(device), None), "");
    } else {
      keyhook::win_combo(Some(VK_X));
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

  /// The anchor of a button whose center is `(x, y)` logical px in the `role` bar window of
  /// `device`.
  fn bar_anchor(&self, device: &str, role: Role, x: f32, y: f32) -> Option<Anchor> {
    let slot = self.slot_of(device, role)?;
    let hwnd = slot.hwnd.get();
    let g = appbar::geom(HWND(hwnd as *mut _))?;
    let scale = slot.bar.window().scale_factor();
    let point = (g.bar.left + (x * scale).round() as i32, g.bar.top + (y * scale).round() as i32);
    Some(Anchor::Bar { device: device.to_string(), hwnd, point })
  }

  /// The tray button's center is `(x, y)` logical px in the bar window of `device`.
  fn tray_clicked(&self, device: &str, role: Role, x: f32, y: f32) {
    self.close_menu();
    if let Some(anchor) = self.bar_anchor(device, role, x, y) {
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
    self.anchor_on(None, off)
  }

  /// Like `hotkey_anchor_at`, on the bar of monitor `device` (None: the primary monitor).
  fn anchor_on(&self, device: Option<&str>, off: Option<f32>) -> Anchor {
    let primary = match device {
      Some(d) => Some(d.to_string()),
      None => appbar::monitors().into_iter().find(|m| m.primary).map(|m| m.device),
    };
    // With a menu bar (mac, or the option) the status popups open under it, not under the dock
    // or the apps-only bar.
    let slot = primary.and_then(|d| {
      let bars = self.bars.borrow();
      let mut here = bars.iter().filter(|s| s.device == d && s.role != Role::Dock);
      here.clone().find(|s| s.role == Role::MenuBar).or_else(|| here.next()).cloned()
    });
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
  fn status_clicked(&self, device: &str, role: Role, x: f32, y: f32) {
    self.close_menu();
    if settings::replace_quick() {
      if let Some(anchor) = self.bar_anchor(device, role, x, y) {
        popups::toggle(PopupKind::Quick, anchor, "");
      }
    } else {
      keyhook::win_combo(Some(VK_A));
    }
  }

  /// The clock's center is `(x, y)` logical px in the bar window of `device`.
  fn clock_clicked(&self, device: &str, role: Role, x: f32, y: f32) {
    self.close_menu();
    if settings::replace_notifications() {
      if let Some(anchor) = self.bar_anchor(device, role, x, y) {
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

/// Whether two icon ladders hold the same images, in the same order.
fn same_images(a: &ModelRc<Image>, b: &ModelRc<Image>) -> bool {
  a.row_count() == b.row_count() && (0..a.row_count()).all(|i| a.row_data(i) == b.row_data(i))
}

/// How long after an app menu opens its jump list may still replace its rows.
const JUMPLIST_WAIT: Duration = Duration::from_millis(800);

/// The app menu on screen: what its rows do and what it was built from.
struct OpenAppMenu {
  /// Its `context_menu` owner (`app:<group key>`).
  owner: String,
  key: String,
  acts: Vec<crate::taskbar_menu::Act>,
  hwnds: Vec<isize>,
  app_id: String,
  facts: crate::taskbar_menu::Facts,
  /// The jump list its rows show (None: none read yet).
  shown: Option<choc_core::jumplist::JumpList>,
  /// The Shift+right-click system menu.
  system: bool,
  opened: Instant,
}

thread_local! {
  static APP_MENU: RefCell<Option<OpenAppMenu>> = const { RefCell::new(None) };
}

/// Whether Shift is held, as of the input being handled (the right-click's release).
fn shift_down() -> bool {
  use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
  (unsafe { GetKeyState(VK_SHIFT.0 as i32) }) < 0
}

/// Shift+right-click rows: the window's own system menu (its states set from the window, since
/// the app only updates them when the menu opens on screen), or for several windows restore /
/// minimize / close them all. Empty when the window has no system menu.
fn system_rows(g: &AppGroup, all_blocked: bool) -> (Vec<crate::context_menu::Item>, Vec<crate::taskbar_menu::Act>) {
  use crate::taskbar_menu::{Act, WinState, sys_enabled};
  if g.windows.len() > 1 {
    return crate::taskbar_menu::group_sys_rows(g.windows.len(), all_blocked);
  }
  let Some(w) = g.windows.first() else { return (Vec::new(), Vec::new()) };
  let blocked = app_menus::blocked(w.hwnd);
  let mut table = Vec::new();
  let mut items = app_menus::full_system_items(w.hwnd, blocked, &mut table);
  let state = WinState { minimized: windows_list::is_minimized(w.hwnd), maximized: windows_list::is_maximized(w.hwnd) };
  let mut acts = Vec::new();
  fn rekey(items: &mut [crate::context_menu::Item], table: &[app_menus::Action], acts: &mut Vec<Act>, state: WinState, blocked: bool) {
    for it in items {
      if !it.submenu.is_empty() {
        rekey(&mut it.submenu, table, acts, state, blocked);
        continue;
      }
      if let Some(app_menus::Action::SysCommand { hwnd, sc }) = app_menus::action_of(table, it.key) {
        if !blocked && let Some(on) = sys_enabled(*sc, state) {
          it.disabled = !on;
        }
        acts.push(Act::Sys { hwnd: *hwnd, sc: *sc });
        it.key = acts.len() as u32;
      } else {
        it.key = 0;
        it.disabled = true;
      }
    }
  }
  rekey(&mut items, &table, &mut acts, state, blocked);
  (items, acts)
}

fn launch(target: String) {
  spawn("launch", move || {
    if let Err(e) = windows_list::launch(target) {
      log::warn!("[bar] launch failed: {e}");
    }
  });
}

#[cfg(test)]
mod tests {
  use super::*;

  fn ks(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
  }

  #[test]
  fn merge_keeps_closed_apps_in_place_until_dropped() {
    let none = HashSet::new();
    assert_eq!(merge_keys(&ks(&["a", "b", "c"]), &ks(&["a", "c"]), &none), ks(&["a", "b", "c"]));
    assert_eq!(merge_keys(&ks(&["a", "b", "c"]), &ks(&["c"]), &none), ks(&["a", "b", "c"]));
    assert_eq!(merge_keys(&ks(&["a", "b"]), &ks(&["a", "b", "n"]), &none), ks(&["a", "b", "n"]));
    let dropped: HashSet<String> = ks(&["b"]).into_iter().collect();
    assert_eq!(merge_keys(&ks(&["a", "b", "c"]), &ks(&["a", "c"]), &dropped), ks(&["a", "c"]));
    // A leaving first button stays first.
    assert_eq!(merge_keys(&ks(&["a", "b"]), &ks(&["b"]), &none), ks(&["a", "b"]));
  }

  #[test]
  fn edit_plan_tells_insert_from_reorder() {
    assert_eq!(edit_plan(&ks(&["a", "b"]), &ks(&["a", "b"])), EditPlan::InPlace);
    assert_eq!(edit_plan(&ks(&["a", "c"]), &ks(&["a", "b", "c"])), EditPlan::Incremental);
    assert_eq!(edit_plan(&ks(&["a", "b", "c"]), &ks(&["a", "c"])), EditPlan::Incremental);
    assert_eq!(edit_plan(&ks(&["a", "b", "c"]), &ks(&["b", "a", "c"])), EditPlan::Rebuild);
  }

  #[test]
  fn leaving_rows_shift_the_group_index() {
    let flags = [false, true, false];
    assert_eq!(group_index(&flags, 0), Some(0));
    assert_eq!(group_index(&flags, 1), None);
    assert_eq!(group_index(&flags, 2), Some(1));
    assert_eq!(group_index(&flags, 3), None);
  }

  #[test]
  fn status_and_clock_entries_open_their_settings_page() {
    assert_eq!(settings_uri(MENU_MIXER), Some("ms-settings:apps-volume"));
    assert_eq!(settings_uri(MENU_TROUBLE_NET), settings_uri(MENU_TROUBLE_SOUND));
    assert_eq!(settings_uri(MENU_DATETIME), Some("ms-settings:dateandtime"));
    assert_eq!(settings_uri(MENU_TASKMGR), None);
  }

  #[test]
  fn icon_bitmap_matches_the_size_each_style_draws() {
    // Classic draws Theme.ico (0.6), floating BarLook.f-ico (0.56), the dock at rest
    // BarLook.dock-ico (0.7): 1:1 at 40 px and 100 %.
    assert_eq!(icon_pixels_for(0, 40.0, 1.0), 24);
    assert_eq!(icon_pixels_for(FLOATING_STYLE, 40.0, 1.0), 22);
    assert_eq!(icon_pixels_for(FLOATING_STYLE, 40.0, 1.5), 34);
    assert_eq!(icon_pixels_for(DOCK_STYLE, 40.0, 1.0), 28);
    // The mac style's icons are the dock's.
    // Fixed dock height (48 px), whatever the bar height says.
    assert_eq!(icon_pixels_for(settings::MAC_STYLE, 40.0, 1.0), 34);
    assert_eq!(icon_pixels_for(settings::MAC_STYLE, 20.0, 1.0), 34);
    // The largest dock on a high-DPI screen is no longer cut at 80 px.
    assert_eq!(icon_pixels_for(DOCK_STYLE, 56.0, 2.5), 98);
    assert_eq!(icon_pixels_for(DOCK_STYLE, 300.0, 3.0), ICON_MAX_PX);
    assert_eq!(icon_pixels_for(0, 4.0, 1.0), 16);
  }

  #[test]
  fn dock_ladder_runs_from_rest_to_magnified_in_steps() {
    assert_eq!(dock_ladder(28, 28, 1.4, 2), vec![28, 30, 32, 34, 36, 38, 40]);
    // 39 * 1.4 = 54.6 -> 55: the last step overshoots by one pixel.
    let l = dock_ladder(39, 39, 1.4, 2);
    assert_eq!((l[0], *l.last().unwrap(), l.len()), (39, 55, 9));
    assert!(l.windows(2).all(|w| w[1] - w[0] == 2));
    // Never past the cap, and a rest size at the cap has a ladder of one.
    assert!(dock_ladder(150, 150, 1.4, 2).iter().all(|&s| s <= ICON_MAX_PX + 1));
    assert_eq!(dock_ladder(ICON_MAX_PX, ICON_MAX_PX, 1.4, 2), vec![ICON_MAX_PX]);
    assert_eq!(dock_ladder(20, 20, 1.0, 2), vec![20]);
    // The mac dock: 34 px at rest (48 * 0.7 at 100 %) up to 34 * 1.7 = 57.8 -> 58, in 2 px steps.
    let m = dock_ladder(34, 34, settings::MAC_DOCK_MAG as f32, 2);
    assert_eq!((m[0], *m.last().unwrap(), m.len()), (34, 58, 13));
    assert!(*m.last().unwrap() as f64 >= 34.0 * settings::MAC_DOCK_MAG - 1.0);
  }

  #[test]
  fn ladder_covers_every_monitor_scale() {
    // The mac dock on a 100 % monitor and a 150 % one: 39 px at rest on the first, 59 on the
    // second, up to 59 * 1.7 = 100. Before, the ladder started at 59 and the 100 % monitor drew
    // that bitmap squeezed into 39 px.
    let m = dock_ladder(39, 59, settings::MAC_DOCK_MAG as f32, 2);
    assert_eq!((m[0], *m.last().unwrap()), (39, 101));
    // Each monitor's resting and magnified sizes have a bitmap within a pixel.
    for want in [39u32, 66, 59, 100] {
      assert!(m.iter().any(|s| s.abs_diff(want) <= 1), "{want}");
    }
    // A style that does not magnify: just the resting sizes between the two scales.
    assert_eq!(dock_ladder(24, 36, 1.0, 2), vec![24, 26, 28, 30, 32, 34, 36]);
    // The menus keep the bitmap of the largest scale, or its neighbour (100 % and 200 %: 39 and 78).
    assert_eq!(dock_ladder(39, 78, 1.0, 2).iter().copied().min_by_key(|s| s.abs_diff(78)), Some(77));
  }
}
