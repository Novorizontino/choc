//! Popup manager: every popup window (launcher, tray flyout, later quick settings, notification
//! center, menus) is created once at startup and only shown and hidden afterwards.
//!
//! One popup is open at a time: opening one hides the other. The manager owns what they share:
//! placement (centered on a monitor, a flyout next to the bar button that opened it, or next to
//! the text caret of the app in front), the foreground window to give back on hide (and, for a
//! caret-placed popup, the keyboard focus inside it: `caret::restore_focus`), hiding on focus loss, the "reopen" guard (a click on
//! the bar button that hid the popup by blur must not open it again) and DWM rounded corners.
//!
//! To add a popup kind:
//! 1. A Slint `Window` component with `in property <bool> open` (drives the enter animation: the
//!    close has duration 0) and `out property <float> content-opacity` (read before `open` is set,
//!    see `PopupWindow::settle`). Export it from `ui/app.slint`.
//! 2. `popup_window!(crate::MyWindow, |w| (logical_w, logical_h))` below, the variant in
//!    `PopupKind`, and `popups::register(&win, PopupKind::My, Placement::..., Hooks { .. })` in
//!    main.rs (Hooks has `..Hooks::NONE` for the ones you don't need).
//! 3. Open it with `popups::toggle(kind, Anchor::..., arg)` (`Anchor::Bar` from a bar button).
//!
//! All of it runs on the UI thread.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use choc_core::settings::{EDGE_BOTTOM, EDGE_LEFT, EDGE_RIGHT};
use slint::{ComponentHandle, PhysicalPosition, Timer, TimerMode};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{
  GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
  MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindow, SetForegroundWindow};

use crate::{appbar, caret, dwm, theme};

/// How long after a blur-hide a request to open the same popup is ignored.
const REOPEN_GUARD: Duration = Duration::from_millis(300);
/// How often a popup that kept its place on blur checks whether it should go now.
const WATCH_EVERY: Duration = Duration::from_millis(80);
/// When a `NearCaret` popup's focus give-back checks again (after the app's own activation).
pub const FOCUS_RECHECK: Duration = Duration::from_millis(50);

// --- Pure placement math (physical px) --------------------------------------------------------------

/// A rectangle in physical screen pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
  pub left: i32,
  pub top: i32,
  pub right: i32,
  pub bottom: i32,
}

impl Area {
  fn width(&self) -> i32 {
    self.right - self.left
  }
  fn height(&self) -> i32 {
    self.bottom - self.top
  }
}

impl From<windows::Win32::Foundation::RECT> for Area {
  fn from(r: windows::Win32::Foundation::RECT) -> Self {
    Area { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
  }
}

fn clamp(v: i32, lo: i32, hi: i32) -> i32 {
  v.clamp(lo, hi.max(lo))
}

/// Top-left of a popup centered horizontally in `work`, `y_frac` of the free height from the top
/// (0.4: slightly above the middle, like Start).
pub fn center_position(work: Area, size: (i32, i32), y_frac: f64) -> (i32, i32) {
  let x = work.left + (work.width() - size.0) / 2;
  let y = work.top + ((work.height() - size.1) as f64 * y_frac).round() as i32;
  (x, y)
}

/// Top-left of a flyout next to the bar: below a top bar, above a bottom bar, right of a left bar,
/// left of a right bar, centered on `anchor` (screen point of the clicked button) along the bar's
/// axis, and clamped inside the monitor's work area (`margin` from the ends of the axis).
pub fn flyout_position(
  bar: Area,
  edge: u32,
  anchor: (i32, i32),
  size: (i32, i32),
  work: Area,
  gap: i32,
  margin: i32,
) -> (i32, i32) {
  let (w, h) = size;
  if edge == EDGE_LEFT || edge == EDGE_RIGHT {
    let x = if edge == EDGE_RIGHT { bar.left - gap - w } else { bar.right + gap };
    let y = anchor.1 - h / 2;
    (clamp(x, work.left, work.right - w), clamp(y, work.top + margin, work.bottom - h - margin))
  } else {
    let y = if edge == EDGE_BOTTOM { bar.top - gap - h } else { bar.bottom + gap };
    let x = anchor.0 - w / 2;
    (clamp(x, work.left + margin, work.right - w - margin), clamp(y, work.top, work.bottom - h))
  }
}

/// Top-left of a popup next to a text caret (`caret`, physical screen px): below it and
/// left-aligned with it, `gap` away; above it when it does not fit below; then clamped inside
/// `work` (`margin` from its left and right edges when there is room).
pub fn near_rect_position(caret: Area, size: (i32, i32), work: Area, gap: i32, margin: i32) -> (i32, i32) {
  let (w, h) = size;
  let below = caret.bottom + gap;
  let above = caret.top - gap - h;
  let y = if below + h <= work.bottom {
    below
  } else if above >= work.top {
    above
  } else if work.bottom - caret.bottom >= caret.top - work.top {
    // Fits neither side: the side with more room, clamped below.
    below
  } else {
    above
  };
  (
    clamp(caret.left, work.left + margin, work.right - w - margin),
    clamp(y, work.top, work.bottom - h),
  )
}

/// Bottom-right corner of the work area: where a flyout goes when nothing anchors it (a hotkey).
pub fn corner_position(work: Area, size: (i32, i32), margin: i32) -> (i32, i32) {
  (
    clamp(work.right - size.0 - margin, work.left, work.right - size.0),
    clamp(work.bottom - size.1 - margin, work.top, work.bottom - size.1),
  )
}

// --- Public types -------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopupKind {
  Launcher,
  Tray,
  Quick,
  Center,
  Project,
  Cast,
  Clipboard,
  PowerMenu,
  ContextMenu,
}

/// Where a popup goes.
#[derive(Clone, Copy, Debug)]
pub enum Placement {
  /// Centered on the monitor, `y_frac` of the free height from the top.
  Centered { y_frac: f64 },
  /// Next to the bar that opened it (corner of the primary monitor without a bar).
  Flyout,
  /// Below (or above) the text caret of the window in front when it opens (Win+V), on that
  /// caret's monitor; centered like `Centered` on the foreground window's monitor when no caret
  /// is found. The anchor is ignored. On hide it also gives the keyboard focus back to the
  /// control that had it (taking the foreground can leave that window without one).
  NearCaret { y_frac: f64 },
}

/// What opened the popup.
#[derive(Clone, Debug)]
pub enum Anchor {
  /// No bar involved (a hotkey): the primary monitor.
  Primary,
  /// A monitor by device name, no button.
  Monitor(String),
  /// A bar button: the bar's window, its monitor and the button's center (physical screen px).
  Bar { device: String, hwnd: isize, point: (i32, i32) },
}

impl Anchor {
  fn device(&self) -> Option<&str> {
    match self {
      Anchor::Primary => None,
      Anchor::Monitor(d) | Anchor::Bar { device: d, .. } => Some(d),
    }
  }
}

/// Handed to `Hooks::prepare`.
pub struct OpenCtx<'a> {
  /// Free-form argument of `open` / `toggle` (the launcher's mode).
  pub arg: &'a str,
  /// Display scale of the monitor the popup opens on.
  pub scale: f32,
  /// Device name of that monitor.
  pub device: &'a str,
}

/// What a popup kind does at the three moments of a show, plus its focus-loss policy.
#[derive(Clone, Copy)]
pub struct Hooks {
  /// Before the window is placed and shown: reset the state and fill the models.
  pub prepare: fn(&OpenCtx),
  /// After it is shown (focus into a field, background refresh).
  pub after_show: fn(),
  /// After it was hidden.
  pub hidden: fn(),
  /// Asked when the window loses focus: `true` keeps it open for now (the manager asks again
  /// every 80 ms until the answer is `false` or the focus is back).
  pub keep_on_blur: fn() -> bool,
}

impl Hooks {
  pub const NONE: Hooks = Hooks { prepare: |_| {}, after_show: || {}, hidden: || {}, keep_on_blur: || false };
}

/// What the manager needs from a Slint popup window component (see `popup_window!`).
pub trait PopupWindow {
  fn window(&self) -> &slint::Window;
  fn set_open(&self, open: bool);
  /// Reads the `content-opacity` out property. Slint evaluates bindings lazily: the close (set
  /// while hiding) may never have been evaluated, and the enter would then animate from the
  /// open values to themselves. Reading it settles the closed state first.
  fn settle(&self);
  /// Current size in logical px (read from properties: a window's own size lags behind).
  fn logical_size(&self) -> (f32, f32);
  fn apply_theme(&self, colors: &theme::Colors, bar_h: f32);
  /// The gel material's backdrop image (empty when the material is not gel).
  fn set_gel(&self, img: slint::Image);
}

/// Implements `PopupWindow` for a Slint window with `open` and `content-opacity`. The closure
/// gives the logical size.
macro_rules! popup_window {
  ($ty:ty, |$w:ident| $size:expr) => {
    impl PopupWindow for $ty {
      fn window(&self) -> &slint::Window {
        ComponentHandle::window(self)
      }
      fn set_open(&self, open: bool) {
        <$ty>::set_open(self, open)
      }
      fn settle(&self) {
        let _ = self.get_content_opacity();
      }
      fn logical_size(&self) -> (f32, f32) {
        let $w = self;
        $size
      }
      fn apply_theme(&self, colors: &theme::Colors, bar_h: f32) {
        theme::apply_colors!(self, crate::Theme, colors, bar_h);
      }
      fn set_gel(&self, img: slint::Image) {
        self.set_gel_backdrop(img);
      }
    }
  };
}

popup_window!(crate::LauncherWindow, |w| {
  let win = ComponentHandle::window(w);
  let s = win.size().to_logical(win.scale_factor());
  (s.width, s.height)
});
popup_window!(crate::TrayWindow, |w| (w.get_content_w(), w.get_content_h()));
popup_window!(crate::QuickWindow, |w| (w.get_content_w(), w.get_content_h()));
popup_window!(crate::CenterWindow, |w| (w.get_content_w(), w.get_content_h()));
popup_window!(crate::ProjectWindow, |w| (w.get_content_w(), w.get_content_h()));
popup_window!(crate::CastWindow, |w| (w.get_content_w(), w.get_content_h()));
popup_window!(crate::ClipboardWindow, |w| (w.get_content_w(), w.get_content_h()));
popup_window!(crate::PowerWindow, |w| (w.get_content_w(), w.get_content_h()));
popup_window!(crate::ContextMenuWindow, |w| (w.get_content_w(), w.get_content_h()));

// --- Registry -----------------------------------------------------------------------------------------

struct Popup {
  kind: PopupKind,
  win: Box<dyn PopupWindow>,
  placement: Placement,
  hooks: Hooks,
  hwnd: Cell<isize>,
  open: Cell<bool>,
  /// Device of the monitor it is open on.
  device: RefCell<String>,
  anchor: RefCell<Option<Anchor>>,
  /// `NearCaret`: the caret it opened by (None: centered).
  caret: Cell<Option<Area>>,
  /// Where it was last placed (physical screen px, top-left).
  pos: Cell<(i32, i32)>,
}

struct Mgr {
  popups: RefCell<Vec<Rc<Popup>>>,
  /// Foreground window before the first popup opened, given back on hide.
  prev_fg: Cell<isize>,
  /// Foreground window and focused control when a `NearCaret` popup opened (focus give-back).
  target: Cell<caret::Target>,
  /// The popup that last hid on focus loss, and when.
  blur_hidden: Cell<Option<(PopupKind, Instant)>>,
  watch: Timer,
}

thread_local! {
  static MGR: Mgr = Mgr {
    popups: RefCell::new(Vec::new()),
    prev_fg: Cell::new(0),
    target: Cell::new(caret::Target { fg: 0, focus: 0, caret: None }),
    blur_hidden: Cell::new(None),
    watch: Timer::default(),
  };
}

fn all() -> Vec<Rc<Popup>> {
  MGR.with(|m| m.popups.borrow().clone())
}

fn find(kind: PopupKind) -> Option<Rc<Popup>> {
  all().into_iter().find(|p| p.kind == kind)
}

/// Registers a popup window. Call once per kind at startup, before `init_windows`. The window
/// is parked off screen until it is created.
pub fn register<W: PopupWindow + ComponentHandle + 'static>(win: &W, kind: PopupKind, placement: Placement, hooks: Hooks) {
  ComponentHandle::window(win).set_position(PhysicalPosition::new(-32000, -32000));
  let popup = Rc::new(Popup {
    kind,
    win: Box::new(win.clone_strong()),
    placement,
    hooks,
    hwnd: Cell::new(0),
    open: Cell::new(false),
    device: RefCell::new(String::new()),
    anchor: RefCell::new(None),
    caret: Cell::new(None),
    pos: Cell::new((-32000, -32000)),
  });
  MGR.with(|m| m.popups.borrow_mut().push(popup));
}

/// Creates every popup window now (off screen) and hides it, so showing it later is only a
/// visibility change. Needs the event loop.
///
/// The winit backend creates the OS window a few turns of the event loop after `show`, so the
/// handle is not there yet when `show` returns: `attach_pending` polls for it and only then
/// applies the rounded corners, the backdrop and the tool-window style, and hands the window to
/// the gel capture. (Reading the handle right after `show` used to fail silently: no popup had
/// rounded corners, a system backdrop or gel.)
pub fn init_windows() {
  for p in all() {
    if let Err(e) = p.win.window().show() {
      eprintln!("[popup] create {:?} failed: {e}", p.kind);
    }
    let _ = p.win.window().hide();
  }
  attach_pending(0);
}

/// Attaches every popup whose OS window exists by now; retries every 16 ms (up to ~3 s) while
/// some are missing.
fn attach_pending(tries: u32) {
  let mut attached = false;
  let mut missing = false;
  for p in all() {
    match attach(&p) {
      Attach::New => attached = true,
      Attach::Missing => missing = true,
      Attach::Already => {}
    }
  }
  if attached {
    crate::gel::update_targets();
  }
  if missing {
    if tries < 200 {
      Timer::single_shot(Duration::from_millis(16), move || attach_pending(tries + 1));
    } else {
      eprintln!("[popup] some popup windows were never created");
    }
  }
}

enum Attach {
  Already,
  New,
  Missing,
}

/// Records the popup's window handle once the OS window exists and sets it up: material,
/// rounded corners, tool window. The caller tells the gel capture (`gel::update_targets`).
fn attach(p: &Popup) -> Attach {
  if p.hwnd.get() != 0 {
    return Attach::Already;
  }
  let Some(h) = crate::hwnd_of(p.win.window()) else { return Attach::Missing };
  p.hwnd.set(h.0 as isize);
  let s = choc_core::settings::current();
  let dark = theme::is_dark(&s.theme, theme::system_prefers_dark());
  dwm::backdrop(h, true, &s.material, dark);
  appbar::make_tool_window(h, false);
  Attach::New
}

/// Re-applies the system material (and the dark / light frame) to every popup window.
pub fn apply_material(material: &str, dark: bool) {
  for p in all() {
    let h = p.hwnd.get();
    if h != 0 {
      dwm::backdrop(HWND(h as *mut _), true, material, dark);
    }
  }
}

/// The popups' window handles (for the gel capture).
pub fn hwnds() -> Vec<isize> {
  all().iter().map(|p| p.hwnd.get()).filter(|&h| h != 0).collect()
}

/// Puts a gel frame on the popup whose window is `hwnd`; false when none is.
pub fn set_gel(hwnd: isize, img: &slint::Image) -> bool {
  let Some(p) = all().into_iter().find(|p| p.hwnd.get() == hwnd) else { return false };
  p.win.set_gel(img.clone());
  true
}

/// Sets every popup's gel image to `img` (empty: material switched away).
pub fn clear_gel(img: &slint::Image) {
  for p in all() {
    p.win.set_gel(img.clone());
  }
}

/// Writes the theme tokens to every popup window (each has its own `Theme` global).
pub fn apply_theme(colors: &theme::Colors, bar_h: f32) {
  for p in all() {
    p.win.apply_theme(colors, bar_h);
  }
}

// --- Queries ------------------------------------------------------------------------------------------

/// Some popup is open on the monitor `device`: that bar stays revealed while auto-hide is on.
pub fn has_open_on(device: &str) -> bool {
  all().iter().any(|p| p.open.get() && *p.device.borrow() == device)
}

// --- Monitors -----------------------------------------------------------------------------------------

struct MonInfo {
  device: String,
  work: Area,
  scale: f32,
}

/// The monitor named `device`, else the primary one: its work area and display scale.
fn resolve_monitor(device: Option<&str>) -> MonInfo {
  let mons = appbar::monitors();
  let found = device.and_then(|d| mons.iter().find(|m| m.device == d)).or_else(|| mons.iter().find(|m| m.primary));
  let handle = match found {
    Some(m) => HMONITOR(m.handle as *mut _),
    None => unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) },
  };
  mon_info(handle, found.map(|m| m.device.clone()).unwrap_or_default())
}

/// The monitor `handle` (its device name looked up).
fn monitor_by_handle(handle: HMONITOR) -> MonInfo {
  let device =
    appbar::monitors().into_iter().find(|m| m.handle == handle.0 as isize).map(|m| m.device).unwrap_or_default();
  mon_info(handle, device)
}

/// Work area and display scale of the monitor nearest to `point` (physical screen px).
pub fn work_area_at(point: (i32, i32)) -> (Area, f32) {
  let handle = unsafe { MonitorFromPoint(POINT { x: point.0, y: point.1 }, MONITOR_DEFAULTTONEAREST) };
  let m = mon_info(handle, String::new());
  (m.work, m.scale)
}

fn mon_info(handle: HMONITOR, device: String) -> MonInfo {
  let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
  let ok = unsafe { GetMonitorInfoW(handle, &mut mi) }.as_bool();
  let (mut dx, mut dy) = (96u32, 96u32);
  if unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_err() {
    dy = 96;
  }
  MonInfo {
    device,
    work: if ok { mi.rcWork.into() } else { Area { left: 0, top: 0, right: 1920, bottom: 1080 } },
    scale: dy as f32 / 96.0,
  }
}

fn position_for(p: &Popup, anchor: &Anchor, mon: &MonInfo) -> (i32, i32) {
  let (lw, lh) = p.win.logical_size();
  let size = ((lw * mon.scale).round() as i32, (lh * mon.scale).round() as i32);
  let gap = (6.0 * mon.scale).round() as i32;
  let margin = (8.0 * mon.scale).round() as i32;
  match (p.placement, anchor) {
    (Placement::Centered { y_frac }, _) => center_position(mon.work, size, y_frac),
    (Placement::Flyout, Anchor::Bar { hwnd, point, .. }) => match appbar::geom(HWND(*hwnd as *mut _)) {
      Some(g) => flyout_position(g.bar.into(), g.edge, *point, size, mon.work, gap, margin),
      None => corner_position(mon.work, size, margin),
    },
    (Placement::Flyout, _) => corner_position(mon.work, size, margin),
    (Placement::NearCaret { y_frac }, _) => match p.caret.get() {
      Some(c) => near_rect_position(c, size, mon.work, gap, margin),
      None => center_position(mon.work, size, y_frac),
    },
  }
}

/// The monitor a popup opens on: the anchor's, or for `NearCaret` the caret's (else the one of
/// the window in front). Records the caret and the focus target for `NearCaret`.
fn monitor_for_open(p: &Popup, anchor: &Anchor) -> MonInfo {
  let Placement::NearCaret { .. } = p.placement else { return resolve_monitor(anchor.device()) };
  // The window the foreground goes back to (another popup may be in front right now).
  let t = caret::capture_for(MGR.with(|m| m.prev_fg.get()));
  MGR.with(|m| m.target.set(t));
  p.caret.set(t.caret);
  let handle = match t.caret {
    Some(c) => unsafe { MonitorFromPoint(POINT { x: c.left, y: (c.top + c.bottom) / 2 }, MONITOR_DEFAULTTONEAREST) },
    None if t.fg != 0 => unsafe { MonitorFromWindow(HWND(t.fg as *mut _), MONITOR_DEFAULTTOPRIMARY) },
    None => return resolve_monitor(None),
  };
  monitor_by_handle(handle)
}

/// Top-left of `kind`'s window where it was last placed (physical screen px); None when closed.
pub fn position_of(kind: PopupKind) -> Option<(i32, i32)> {
  find(kind).filter(|p| p.open.get()).map(|p| p.pos.get())
}

/// What opened `kind` last (None before its first open).
pub fn anchor_of(kind: PopupKind) -> Option<Anchor> {
  find(kind).and_then(|p| p.anchor.borrow().clone())
}

// --- Open / hide --------------------------------------------------------------------------------------

/// Opens `kind` (the others are hidden). Does nothing when it is already open, or when it just
/// hid on focus loss (the click that took the focus is the same one that asks to open it).
/// `arg` goes to `Hooks::prepare`.
pub fn open(kind: PopupKind, anchor: Anchor, arg: &str) {
  let Some(p) = find(kind) else { return };
  if p.open.get() {
    return;
  }
  let guarded = MGR.with(|m| m.blur_hidden.take()).is_some_and(|(k, t)| k == kind && t.elapsed() < REOPEN_GUARD);
  if guarded {
    return;
  }
  let others: Vec<Rc<Popup>> = all().into_iter().filter(|o| o.kind != kind && o.open.get()).collect();
  for o in &others {
    hide_inner(o, false, false);
  }
  if others.is_empty() {
    MGR.with(|m| m.prev_fg.set(unsafe { GetForegroundWindow() }.0 as isize));
  }
  let mon = monitor_for_open(&p, &anchor);
  *p.device.borrow_mut() = mon.device.clone();
  // Fresh state and model first, so the first painted frame is already the right one.
  (p.hooks.prepare)(&OpenCtx { arg, scale: mon.scale, device: &mon.device });
  let (x, y) = position_for(&p, &anchor, &mon);
  *p.anchor.borrow_mut() = Some(anchor);
  p.win.window().set_position(PhysicalPosition::new(x, y));
  p.pos.set((x, y));
  p.open.set(true);
  // Normally attached at startup; a late window is set up now (corners, material, gel target).
  if let Attach::New = attach(&p) {
    crate::gel::update_targets();
  }
  // A hidden window's capture affinity is only changed right before it shows (gel/mod.rs).
  crate::gel::sync_affinity(HWND(p.hwnd.get() as *mut _));
  if let Err(e) = p.win.window().show() {
    eprintln!("[popup] show {kind:?} failed: {e}");
  }
  // Ask the capture thread for this window's first frame now instead of at its next tick.
  crate::gel::wake();
  dwm::force_foreground(HWND(p.hwnd.get() as *mut _));
  p.win.settle();
  p.win.set_open(true);
  (p.hooks.after_show)();
}

/// Opens `kind` even if it just hid on focus loss (a context menu: the right-click on another
/// button that took the focus from the open menu asks for a new one). Call it closed.
pub fn open_fresh(kind: PopupKind, anchor: Anchor, arg: &str) {
  MGR.with(|m| {
    if m.blur_hidden.get().is_some_and(|(k, _)| k == kind) {
      m.blur_hidden.set(None);
    }
  });
  open(kind, anchor, arg);
}

/// Opens `kind`, or hides it when it is open on the same monitor (it moves when the request
/// comes from another monitor's bar).
pub fn toggle(kind: PopupKind, anchor: Anchor, arg: &str) {
  let Some(p) = find(kind) else { return };
  if !p.open.get() {
    open(kind, anchor, arg);
    return;
  }
  // A caret-placed popup ignores its anchor: the hotkey again always closes it.
  let same = matches!(p.placement, Placement::NearCaret { .. })
    || resolve_monitor(anchor.device()).device == *p.device.borrow();
  hide_inner(&p, false, true);
  if !same {
    open(kind, anchor, arg);
  }
}

/// Moves an open popup to where its anchor says now (its size changed).
pub fn reposition(kind: PopupKind) {
  let Some(p) = find(kind) else { return };
  if !p.open.get() {
    return;
  }
  let Some(anchor) = p.anchor.borrow().clone() else { return };
  let mon = match p.placement {
    Placement::NearCaret { .. } => resolve_monitor(Some(p.device.borrow().as_str())),
    _ => resolve_monitor(anchor.device()),
  };
  let (x, y) = position_for(&p, &anchor, &mon);
  p.win.window().set_position(PhysicalPosition::new(x, y));
  p.pos.set((x, y));
}

/// Hides `kind`. `blur`: because it lost the focus (arms the reopen guard).
pub fn hide(kind: PopupKind, blur: bool) {
  if let Some(p) = find(kind) {
    hide_inner(&p, blur, true);
  }
}

/// Hides whatever is open.
pub fn hide_all(blur: bool) {
  for p in all() {
    hide_inner(&p, blur, true);
  }
}

/// `give_back`: hand the foreground back to the window that had it before (not when another
/// popup takes over).
fn hide_inner(p: &Popup, blur: bool, give_back: bool) {
  if !p.open.replace(false) {
    return;
  }
  if blur {
    MGR.with(|m| m.blur_hidden.set(Some((p.kind, Instant::now()))));
  }
  if give_back {
    unsafe {
      // Hand the foreground back first: if Windows picks the next window itself, it can pick the
      // cloaked Start menu host, which then opens.
      let me = HWND(p.hwnd.get() as *mut _);
      let prev = HWND(MGR.with(|m| m.prev_fg.get()) as *mut _);
      if GetForegroundWindow() == me && !prev.is_invalid() && prev != me && IsWindow(Some(prev)).as_bool() {
        let _ = SetForegroundWindow(prev);
      }
    }
    // Not on blur: the click that took the focus may have picked another field on purpose.
    if !blur && matches!(p.placement, Placement::NearCaret { .. }) {
      give_focus_back();
    }
  }
  p.win.set_open(false);
  let _ = p.win.window().hide();
  (p.hooks.hidden)();
}

/// Puts the keyboard focus back on the control that had it when the `NearCaret` popup opened:
/// now, and once more after the target app handled its re-activation (it may focus its main
/// window there). The clipboard paste waits for both before sending Ctrl+V.
fn give_focus_back() {
  let t = MGR.with(|m| m.target.get());
  if t.focus == 0 || t.fg != MGR.with(|m| m.prev_fg.get()) {
    return;
  }
  caret::restore_focus(t.fg, t.focus);
  Timer::single_shot(FOCUS_RECHECK, move || {
    caret::restore_focus(t.fg, t.focus);
  });
}

// --- Focus loss ---------------------------------------------------------------------------------------

/// A window lost the focus (from the winit handler): hides the popup it belongs to, if any.
pub fn focus_lost(hwnd: isize) {
  if hwnd == 0 {
    return;
  }
  if let Some(p) = all().into_iter().find(|p| p.open.get() && p.hwnd.get() == hwnd) {
    let kind = p.kind;
    Timer::single_shot(Duration::ZERO, move || blur(kind));
  }
}

fn blur(kind: PopupKind) {
  let Some(p) = find(kind) else { return };
  if !p.open.get() {
    return;
  }
  if (p.hooks.keep_on_blur)() {
    MGR.with(|m| {
      m.watch.start(TimerMode::Repeated, WATCH_EVERY, move || watch_tick(kind));
    });
  } else {
    hide_inner(&p, true, true);
  }
}

fn watch_tick(kind: PopupKind) {
  let stop = || MGR.with(|m| m.watch.stop());
  let Some(p) = find(kind) else { return stop() };
  if !p.open.get() || unsafe { GetForegroundWindow() }.0 as isize == p.hwnd.get() {
    // Closed meanwhile, or the focus came back: the normal blur handling applies again.
    return stop();
  }
  if !(p.hooks.keep_on_blur)() {
    stop();
    hide_inner(&p, true, true);
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use choc_core::settings::EDGE_TOP;

  const WORK: Area = Area { left: 0, top: 40, right: 1920, bottom: 1080 };
  const SIZE: (i32, i32) = (224, 100);

  #[test]
  fn centers_slightly_above_the_middle() {
    let work = Area { left: 100, top: 0, right: 1100, bottom: 800 };
    assert_eq!(center_position(work, (680, 460), 0.4), (100 + 160, (340.0f64 * 0.4).round() as i32));
  }

  #[test]
  fn top_bar_flyout_hangs_below_centered_on_the_button() {
    let bar = Area { left: 0, top: 0, right: 1920, bottom: 40 };
    let pos = flyout_position(bar, EDGE_TOP, (1000, 20), SIZE, WORK, 6, 8);
    assert_eq!(pos, (1000 - 112, 46));
  }

  #[test]
  fn bottom_bar_flyout_sits_above() {
    let bar = Area { left: 0, top: 1040, right: 1920, bottom: 1080 };
    let work = Area { left: 0, top: 0, right: 1920, bottom: 1040 };
    let pos = flyout_position(bar, EDGE_BOTTOM, (500, 1060), SIZE, work, 6, 8);
    assert_eq!(pos, (500 - 112, 1040 - 6 - 100));
  }

  #[test]
  fn flyout_is_clamped_to_the_work_area_ends() {
    let bar = Area { left: 0, top: 0, right: 1920, bottom: 40 };
    assert_eq!(flyout_position(bar, EDGE_TOP, (10, 20), SIZE, WORK, 6, 8).0, 8);
    assert_eq!(flyout_position(bar, EDGE_TOP, (1915, 20), SIZE, WORK, 6, 8).0, 1920 - 224 - 8);
  }

  #[test]
  fn vertical_bars_open_beside_and_center_on_y() {
    let left = Area { left: 0, top: 0, right: 40, bottom: 1080 };
    let work = Area { left: 40, top: 0, right: 1920, bottom: 1080 };
    assert_eq!(flyout_position(left, EDGE_LEFT, (20, 500), SIZE, work, 6, 8), (46, 450));
    let right = Area { left: 1880, top: 0, right: 1920, bottom: 1080 };
    let work = Area { left: 0, top: 0, right: 1880, bottom: 1080 };
    assert_eq!(flyout_position(right, EDGE_RIGHT, (1900, 500), SIZE, work, 6, 8), (1880 - 6 - 224, 450));
    // near the ends of the bar: margin from the work area
    assert_eq!(flyout_position(left, EDGE_LEFT, (20, 5), SIZE, work, 6, 8).1, 8);
    assert_eq!(flyout_position(left, EDGE_LEFT, (20, 1075), SIZE, work, 6, 8).1, 1080 - 100 - 8);
  }

  #[test]
  fn dpi_scaled_sizes_stay_inside() {
    // 150%: the caller passes physical sizes, gap and margin.
    let bar = Area { left: 0, top: 0, right: 2880, bottom: 60 };
    let work = Area { left: 0, top: 60, right: 2880, bottom: 1620 };
    let pos = flyout_position(bar, EDGE_TOP, (2870, 30), (336, 150), work, 9, 12);
    assert_eq!(pos, (2880 - 336 - 12, 69));
  }

  #[test]
  fn a_popup_bigger_than_the_work_area_keeps_its_top_left_corner() {
    let bar = Area { left: 0, top: 0, right: 200, bottom: 40 };
    let work = Area { left: 0, top: 40, right: 200, bottom: 140 };
    assert_eq!(flyout_position(bar, EDGE_TOP, (100, 20), (300, 300), work, 6, 8), (8, 40));
  }

  #[test]
  fn near_caret_goes_below_left_aligned() {
    let caret = Area { left: 500, top: 300, right: 502, bottom: 318 };
    assert_eq!(near_rect_position(caret, (360, 420), WORK, 6, 8), (500, 324));
  }

  #[test]
  fn near_caret_flips_above_when_it_does_not_fit_below() {
    let caret = Area { left: 500, top: 900, right: 502, bottom: 918 };
    assert_eq!(near_rect_position(caret, (360, 420), WORK, 6, 8), (500, 900 - 6 - 420));
  }

  #[test]
  fn near_caret_is_clamped_horizontally() {
    let caret = Area { left: 1800, top: 300, right: 1802, bottom: 318 };
    assert_eq!(near_rect_position(caret, (360, 420), WORK, 6, 8).0, 1920 - 360 - 8);
    let caret = Area { left: -5, top: 300, right: -3, bottom: 318 };
    assert_eq!(near_rect_position(caret, (360, 420), WORK, 6, 8).0, 8);
  }

  #[test]
  fn near_caret_uses_the_carets_monitor_work_area() {
    // a second monitor on the right, no taskbar, 150 %
    let work = Area { left: 1920, top: 0, right: 4480, bottom: 1440 };
    let caret = Area { left: 4400, top: 1400, right: 4402, bottom: 1427 };
    assert_eq!(near_rect_position(caret, (540, 630), work, 9, 12), (4480 - 540 - 12, 1400 - 9 - 630));
  }

  #[test]
  fn near_caret_fitting_neither_side_stays_inside() {
    let work = Area { left: 0, top: 0, right: 800, bottom: 500 };
    let caret = Area { left: 100, top: 240, right: 102, bottom: 260 };
    let (x, y) = near_rect_position(caret, (300, 400), work, 6, 8);
    assert_eq!(x, 100);
    assert!(y >= 0 && y + 400 <= 500, "{y}");
  }

  #[test]
  fn corner_fallback_is_bottom_right() {
    assert_eq!(corner_position(WORK, SIZE, 8), (1920 - 224 - 8, 1080 - 100 - 8));
  }
}
