//! Popup manager: every popup window (launcher, tray flyout, later quick settings, notification
//! center, menus) is created once at startup and only shown and hidden afterwards.
//!
//! One popup is open at a time: opening one hides the other. The manager owns what they share:
//! placement (centered on a monitor, a flyout next to the bar button that opened it, or next to
//! the text caret of the app in front), the foreground window to give back on hide (and, for a
//! caret-placed popup, the keyboard focus inside it: `caret::restore_focus`), hiding on focus loss, the "reopen" guard (a click on
//! the bar button that hid the popup by blur must not open it again) and DWM rounded corners.
//!
//! **Non-activating popups** (`Hooks::no_activate`, the clipboard history): like the Windows
//! Win+V panel, the window never takes the foreground, so the field the user was typing in keeps
//! its keyboard focus, caret and selection. Three things make that hold:
//! - the winit window is created with `with_active(false)` (main.rs's attributes hook reads
//!   `take_no_activate_next`): winit then shows it with `SW_SHOWNOACTIVATE` on every
//!   `set_visible(true)` (window_state.rs `apply_diff`), never `SW_SHOW`;
//! - `WS_EX_NOACTIVATE` (set in `attach`, kept across winit's style rewrites by the frame
//!   subclass in dwm.rs) and a subclass answering `WM_MOUSEACTIVATE` with `MA_NOACTIVATE`: clicks
//!   work without activating it;
//! - no `force_foreground` on open and no foreground / focus give-back on hide.
//!
//! It never has the focus, so it can't close on blur: `outside_tick` closes it when the
//! foreground window changes or a mouse button goes down outside it. Its keys come from the
//! keyboard hook (`menus::clipboard_menu::key_filter`).
//!
//! To add a popup kind:
//! 1. A Slint `Window` component whose panel is a `PopupSurface` (ui/widgets/popup-surface.slint),
//!    with `in property <bool> open` (drives the surface's enter and exit), `in property <length>
//!    enter-dx` / `enter-dy` (where it slides in from), `in property <image> gel-backdrop` and
//!    `out property <float> content-opacity` (the surface's `t`, read before `open` is set, see
//!    `PopupWindow::settle`). Export it from `ui/app.slint`.
//! 2. `popup_window!(crate::MyWindow, |w| (logical_w, logical_h))` below, the variant in
//!    `PopupKind`, and `popups::register(&win, PopupKind::My, Placement::..., Hooks { .. })` in
//!    main.rs (Hooks has `..Hooks::NONE` for the ones you don't need).
//! 3. Open it with `popups::toggle(kind, Anchor::..., arg)` (`Anchor::Bar` from a bar button).
//!
//! **Closing** is logical at once (`open` false: queries, the reopen guard, the foreground and
//! focus give-back and `Hooks::hidden` all see it closed), while the window stays on screen for
//! the exit animation (`Theme.exit-time`) and is hidden by a per-popup timer (`hide_delay`). It
//! is disabled meanwhile (`EnableWindow`): a click on the fading panel neither runs an action nor
//! activates it. Opening the same popup again during that time cancels the hide: the panel turns
//! back from where it is. Another popup opening never waits for it.
//!
//! All of it runs on the UI thread.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use choc_core::settings::{EDGE_BOTTOM, EDGE_LEFT, EDGE_RIGHT, EDGE_TOP};
use slint::{ComponentHandle, PhysicalPosition, Timer, TimerMode};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
  GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
  MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
  GetCursorPos, GetForegroundWindow, GetWindowRect, HWND_TOPMOST, IsWindow, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
  SWP_NOSIZE, SetForegroundWindow, SetWindowPos, WM_MOUSEACTIVATE,
};

use crate::{appbar, caret, dwm, theme};

/// How long after a blur-hide a request to open the same popup is ignored.
const REOPEN_GUARD: Duration = Duration::from_millis(300);
/// How often a popup that kept its place on blur checks whether it should go now (the tray
/// flyout looks for a mouse-down outside it then: short enough to see most clicks while down).
const WATCH_EVERY: Duration = Duration::from_millis(40);
/// When a `NearCaret` popup's focus give-back checks again (after the app's own activation).
const FOCUS_RECHECK: Duration = Duration::from_millis(50);
/// How often an open non-activating popup checks the foreground window and the mouse buttons.
const OUTSIDE_EVERY: Duration = Duration::from_millis(40);
/// Subclass id of the non-activating popups (`WM_MOUSEACTIVATE`); dwm.rs uses 0xC40D.
const NO_ACTIVATE_SUBCLASS_ID: usize = 0xC40E;
/// The exit animation (theme.slint `exit-time`, keep them equal): the window hides after it.
const EXIT_TIME: Duration = Duration::from_millis(110);
/// Extra time so the exit's last frame is painted before the window goes.
const EXIT_MARGIN: Duration = Duration::from_millis(20);
/// How far the panel slides in from (logical px), see `enter_from`.
const ENTER_OFFSET: f32 = 8.0;

// --- Pure motion math ---------------------------------------------------------------------------------

/// How long a closed popup's window stays on screen for its exit; zero when Windows' animation
/// effects are off (`motion`): it hides at once.
pub fn hide_delay(motion: bool) -> Duration {
  if motion { EXIT_TIME + EXIT_MARGIN } else { Duration::ZERO }
}

/// Where a popup's panel slides in from (logical px, added to its place): out of the bar that
/// opened it (`edge`), a small rise from below when no bar did.
pub fn enter_from(edge: Option<u32>) -> (f32, f32) {
  match edge {
    Some(EDGE_TOP) => (0.0, -ENTER_OFFSET),
    Some(EDGE_LEFT) => (-ENTER_OFFSET, 0.0),
    Some(EDGE_RIGHT) => (ENTER_OFFSET, 0.0),
    _ => (0.0, ENTER_OFFSET),
  }
}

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
impl Area {
  pub fn contains(&self, p: (i32, i32)) -> bool {
    p.0 >= self.left && p.0 < self.right && p.1 >= self.top && p.1 < self.bottom
  }
}

/// Whether an open non-activating popup (`me`, at `rect`) closes now: the foreground moved away
/// from the window that had it at open (`fg_open`; 0 and the popup itself don't count, they are
/// transient), or a mouse button is (or was just) down while the pointer is outside the popup.
pub fn outside_close(fg_now: isize, fg_open: isize, me: isize, button: bool, cursor: (i32, i32), rect: Area) -> bool {
  let fg_moved = fg_now != 0 && fg_now != fg_open && fg_now != me;
  fg_moved || (button && !rect.contains(cursor))
}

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
  Previews,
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
  /// control that had it (taking the foreground can leave that window without one), unless the
  /// popup is non-activating (`Hooks::no_activate`: the focus never moved).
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
  /// Height of that monitor's work area, in logical px.
  pub work_h: f32,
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
  /// every 40 ms until the answer is `false` or the focus is back).
  pub keep_on_blur: fn() -> bool,
  /// The window never takes the foreground (see the module docs). Create it right after
  /// `set_no_activate_next()` so its winit window gets `with_active(false)`.
  pub no_activate: bool,
  /// A non-activating popup: screen points (physical px) where a mouse press does not count as
  /// outside it (the window previews: their bar, whose own click handling decides).
  pub inside: fn((i32, i32)) -> bool,
}

impl Hooks {
  pub const NONE: Hooks =
    Hooks {
      prepare: |_| {},
      after_show: || {},
      hidden: || {},
      keep_on_blur: || false,
      no_activate: false,
      inside: |_| false,
    };
}

static NO_ACTIVATE_NEXT: AtomicBool = AtomicBool::new(false);

/// The next window adapter Slint creates is a non-activating popup's. Call right before its
/// `Window::new()`; `register` checks that the flag was used.
pub fn set_no_activate_next() {
  NO_ACTIVATE_NEXT.store(true, Ordering::SeqCst);
}

/// Read (and cleared) by the winit attributes hook in main.rs: the window being created must be
/// shown without activation (`WindowAttributes::with_active(false)`).
pub fn take_no_activate_next() -> bool {
  NO_ACTIVATE_NEXT.swap(false, Ordering::SeqCst)
}

/// What the manager needs from a Slint popup window component (see `popup_window!`).
pub trait PopupWindow {
  fn window(&self) -> &slint::Window;
  fn set_open(&self, open: bool);
  /// Where the panel slides in from (logical px), see `enter_from`.
  fn set_enter_from(&self, dx: f32, dy: f32);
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

/// Implements `PopupWindow` for a Slint window with `open`, `enter-dx` / `enter-dy` and
/// `content-opacity`. The closure gives the logical size.
macro_rules! popup_window {
  ($ty:ty, |$w:ident| $size:expr) => {
    impl PopupWindow for $ty {
      fn window(&self) -> &slint::Window {
        ComponentHandle::window(self)
      }
      fn set_open(&self, open: bool) {
        <$ty>::set_open(self, open)
      }
      fn set_enter_from(&self, dx: f32, dy: f32) {
        self.set_enter_dx(dx);
        self.set_enter_dy(dy);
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
popup_window!(crate::PreviewsWindow, |w| (w.get_content_w(), w.get_content_h()));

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
  /// Closed, its window still on screen for the exit animation (see the module docs).
  hiding: Cell<bool>,
  /// Hides the window once the exit played.
  hide_timer: Timer,
}

struct Mgr {
  popups: RefCell<Vec<Rc<Popup>>>,
  /// Satellite windows (`register_child`).
  children: RefCell<Vec<Rc<Child>>>,
  /// Foreground window before the first popup opened, given back on hide.
  prev_fg: Cell<isize>,
  /// Foreground window and focused control when a `NearCaret` popup opened (focus give-back).
  target: Cell<caret::Target>,
  /// The popup that last hid on focus loss, and when.
  blur_hidden: Cell<Option<(PopupKind, Instant)>>,
  watch: Timer,
  /// A non-activating popup: the foreground window when it opened, and its close watch.
  outside_fg: Cell<isize>,
  outside: Timer,
}

thread_local! {
  static MGR: Mgr = Mgr {
    popups: RefCell::new(Vec::new()),
    children: RefCell::new(Vec::new()),
    prev_fg: Cell::new(0),
    target: Cell::new(caret::Target { fg: 0, focus: 0, caret: None }),
    blur_hidden: Cell::new(None),
    watch: Timer::default(),
    outside_fg: Cell::new(0),
    outside: Timer::default(),
  };
}

fn all() -> Vec<Rc<Popup>> {
  MGR.with(|m| m.popups.borrow().clone())
}

fn find(kind: PopupKind) -> Option<Rc<Popup>> {
  all().into_iter().find(|p| p.kind == kind)
}

fn children() -> Vec<Rc<Child>> {
  MGR.with(|m| m.children.borrow().clone())
}

/// A window dressed like a popup (theme tokens, material, gel, rounded corners, tool window,
/// never activated) that the manager neither opens, places nor hides: the context menu's
/// submenu windows. Their owner shows and hides them; they are never "the open popup", so the
/// one-at-a-time rule, the focus give-back and the blur handling don't see them.
struct Child {
  win: Box<dyn PopupWindow>,
  hwnd: Cell<isize>,
}

/// Registers a satellite window (see `Child`), created right after `set_no_activate_next()`.
/// Unlike `register` it may come late (created on first use): the current theme is written to it
/// now and its OS window is created off screen and set up (corners, material, non-activating
/// style, gel target) as soon as it exists.
pub fn register_child<W: PopupWindow + ComponentHandle + 'static>(win: &W) {
  ComponentHandle::window(win).set_position(PhysicalPosition::new(-32000, -32000));
  if take_no_activate_next() {
    log::warn!("[popup] child window: set_no_activate_next was not consumed, it may take the foreground");
  }
  let s = choc_core::settings::current();
  let dark = theme::is_dark(&s.theme, theme::system_prefers_dark());
  win.apply_theme(&theme::derive(&s, dark), s.bar_height as f32);
  if let Err(e) = ComponentHandle::window(win).show() {
    log::warn!("[popup] create child window failed: {e}");
  }
  let _ = ComponentHandle::window(win).hide();
  MGR.with(|m| m.children.borrow_mut().push(Rc::new(Child { win: Box::new(win.clone_strong()), hwnd: Cell::new(0) })));
  attach_pending(0);
}

/// Registers a popup window. Call once per kind at startup, before `init_windows`. The window
/// is parked off screen until it is created.
pub fn register<W: PopupWindow + ComponentHandle + 'static>(win: &W, kind: PopupKind, placement: Placement, hooks: Hooks) {
  // `window()` creates the window adapter (and runs the winit attributes hook) if `new()` didn't.
  ComponentHandle::window(win).set_position(PhysicalPosition::new(-32000, -32000));
  if hooks.no_activate && take_no_activate_next() {
    log::warn!("[popup] {kind:?}: set_no_activate_next was not consumed, the window may take the foreground");
  }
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
    hiding: Cell::new(false),
    hide_timer: Timer::default(),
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
      log::warn!("[popup] create {:?} failed: {e}", p.kind);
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
  let found = all()
    .iter()
    .map(|p| attach(p))
    .chain(children().iter().map(|c| attach_window(c.win.as_ref(), &c.hwnd, true, "child")))
    .collect::<Vec<_>>();
  for a in found {
    match a {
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
      log::warn!("[popup] some popup windows were never created");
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
  attach_window(p.win.as_ref(), &p.hwnd, p.hooks.no_activate, &format!("{:?}", p.kind))
}

/// `attach` for any dressed window (a popup or a `Child`): `hwnd` is filled once it exists.
fn attach_window(win: &dyn PopupWindow, hwnd: &Cell<isize>, no_activate: bool, what: &str) -> Attach {
  if hwnd.get() != 0 {
    return Attach::Already;
  }
  let Some(h) = crate::hwnd_of(win.window()) else { return Attach::Missing };
  hwnd.set(h.0 as isize);
  let s = choc_core::settings::current();
  let dark = theme::is_dark(&s.theme, theme::system_prefers_dark());
  dwm::backdrop(h, true, &s.effective_material(), dark);
  // WS_EX_NOACTIVATE survives winit's style rewrites: dwm's frame subclass keeps it.
  appbar::make_tool_window(h, no_activate);
  if no_activate && !unsafe { SetWindowSubclass(h, Some(no_activate_subclass), NO_ACTIVATE_SUBCLASS_ID, 0) }.as_bool() {
    log::warn!("[popup] {what}: SetWindowSubclass failed");
  }
  Attach::New
}

/// Re-applies the system material (and the dark / light frame) to every popup window.
pub fn apply_material(material: &str, dark: bool) {
  let hs: Vec<isize> = all().iter().map(|p| p.hwnd.get()).chain(children().iter().map(|c| c.hwnd.get())).collect();
  for h in hs {
    if h != 0 {
      dwm::backdrop(HWND(h as *mut _), true, material, dark);
    }
  }
}

/// The popups' window handles, satellites included (for the gel capture).
pub fn hwnds() -> Vec<isize> {
  all().iter().map(|p| p.hwnd.get()).chain(children().iter().map(|c| c.hwnd.get())).filter(|&h| h != 0).collect()
}

/// Puts a gel frame on the popup (or satellite) whose window is `hwnd`; false when none is.
pub fn set_gel(hwnd: isize, img: &slint::Image) -> bool {
  if let Some(p) = all().into_iter().find(|p| p.hwnd.get() == hwnd) {
    p.win.set_gel(img.clone());
    return true;
  }
  let Some(c) = children().into_iter().find(|c| c.hwnd.get() == hwnd) else { return false };
  c.win.set_gel(img.clone());
  true
}

/// Sets every popup's gel image to `img` (empty: material switched away).
pub fn clear_gel(img: &slint::Image) {
  for p in all() {
    p.win.set_gel(img.clone());
  }
  for c in children() {
    c.win.set_gel(img.clone());
  }
}

/// Writes the theme tokens to every popup window (each has its own `Theme` global).
pub fn apply_theme(colors: &theme::Colors, bar_h: f32) {
  for p in all() {
    p.win.apply_theme(colors, bar_h);
  }
  for c in children() {
    c.win.apply_theme(colors, bar_h);
  }
}

// --- Queries ------------------------------------------------------------------------------------------

/// Some popup is open on the monitor `device`: that bar stays revealed while auto-hide is on.
/// One still playing its exit counts, so the bar doesn't slide away under the fading panel.
pub fn has_open_on(device: &str) -> bool {
  all().iter().any(|p| (p.open.get() || p.hiding.get()) && *p.device.borrow() == device)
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

/// `kind`'s window handle while it is open (None when closed or not created yet).
pub fn hwnd_of(kind: PopupKind) -> Option<isize> {
  find(kind).filter(|p| p.open.get() && p.hwnd.get() != 0).map(|p| p.hwnd.get())
}

/// The popup open now, if any (one at a time).
pub fn open_kind() -> Option<PopupKind> {
  all().into_iter().find(|p| p.open.get()).map(|p| p.kind)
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
    // A non-activating popup won't take the foreground over: hand it back to the app now.
    hide_inner(o, false, p.hooks.no_activate);
  }
  if others.is_empty() {
    MGR.with(|m| m.prev_fg.set(unsafe { GetForegroundWindow() }.0 as isize));
  }
  // Still fading out from a close: it stays on screen and turns back from there.
  cancel_hide(&p);
  let mon = monitor_for_open(&p, &anchor);
  *p.device.borrow_mut() = mon.device.clone();
  // Fresh state and model first, so the first painted frame is already the right one.
  let work_h = mon.work.height() as f32 / mon.scale;
  (p.hooks.prepare)(&OpenCtx { arg, scale: mon.scale, device: &mon.device, work_h });
  let (x, y) = position_for(&p, &anchor, &mon);
  let edge = match (p.placement, &anchor) {
    (Placement::Flyout, Anchor::Bar { hwnd, .. }) => appbar::geom(HWND(*hwnd as *mut _)).map(|g| g.edge),
    _ => None,
  };
  let (dx, dy) = enter_from(edge);
  p.win.set_enter_from(dx, dy);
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
    log::warn!("[popup] show {kind:?} failed: {e}");
  }
  // Ask the capture thread for this window's first frame now instead of at its next tick.
  crate::gel::wake();
  let me = HWND(p.hwnd.get() as *mut _);
  if p.hooks.no_activate {
    unsafe {
      // Shown with SW_SHOWNOACTIVATE (winit, `with_active(false)`): only raise it in the
      // topmost band, above the bars and the app in front.
      let _ = SetWindowPos(me, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
    start_outside_watch(kind);
  } else {
    dwm::force_foreground(me);
  }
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

/// Moves the open `kind` to `anchor` at once, without the exit and enter (the menu bar's menu
/// switching to another title: high-frequency, so instant). False when it is not open.
pub fn retarget(kind: PopupKind, anchor: Anchor) -> bool {
  let Some(p) = find(kind) else { return false };
  if !p.open.get() {
    return false;
  }
  *p.anchor.borrow_mut() = Some(anchor);
  reposition(kind);
  // The gel backdrop behind it changed: ask for the new frame now.
  crate::gel::wake();
  true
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
  if p.hooks.no_activate {
    // It never had the foreground nor the focus: nothing to give back.
    MGR.with(|m| m.outside.stop());
  } else if give_back {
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
  // The exit plays from here (the surface animates `open` both ways).
  p.win.set_open(false);
  let delay = hide_delay(crate::motion::enabled());
  if delay.is_zero() || p.hwnd.get() == 0 {
    let _ = p.win.window().hide();
  } else {
    // No input while it fades: a click on it must not run an action nor activate it (and take
    // the foreground back from the app it was just given to). Clicks there are swallowed for
    // the ~130 ms, which is shorter than any aimed click.
    set_enabled(p, false);
    p.hiding.set(true);
    let kind = p.kind;
    p.hide_timer.start(TimerMode::SingleShot, delay, move || {
      if let Some(p) = find(kind) {
        finish_hide(&p);
      }
    });
  }
  // Every hook only resets state (flags, timers, the context menu's callback), none clears what
  // the panel shows: it runs now, with the logical close (`open` of the same popup may follow
  // in this turn, the context menu's switch, and must find the state of the new open).
  (p.hooks.hidden)();
}

/// The exit played: the window goes.
fn finish_hide(p: &Popup) {
  if !p.hiding.replace(false) {
    return;
  }
  let _ = p.win.window().hide();
  set_enabled(p, true);
}

/// Opening a popup that is still fading out: it stays on screen, takes input again and the
/// enter turns the exit back from its current value.
fn cancel_hide(p: &Popup) {
  if p.hiding.replace(false) {
    p.hide_timer.stop();
    set_enabled(p, true);
  }
}

fn set_enabled(p: &Popup, on: bool) {
  let h = p.hwnd.get();
  if h != 0 {
    let _ = unsafe { EnableWindow(HWND(h as *mut _), on) };
  }
}

/// Puts the keyboard focus back on the control that had it when the `NearCaret` popup opened:
/// now, and once more after the target app handled its re-activation (it may focus its main
/// window there). Not for non-activating popups (the clipboard history).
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
  if let Some(p) = all().into_iter().find(|p| p.open.get() && p.hwnd.get() == hwnd && !p.hooks.no_activate) {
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

// --- Non-activating popups -----------------------------------------------------------------------------

/// Clicks on a non-activating popup must not activate it (not left to DefWindowProc).
unsafe extern "system" fn no_activate_subclass(
  h: HWND,
  msg: u32,
  wparam: WPARAM,
  lparam: LPARAM,
  _id: usize,
  _data: usize,
) -> LRESULT {
  if msg == WM_MOUSEACTIVATE {
    return LRESULT(MA_NOACTIVATE as isize);
  }
  unsafe { DefSubclassProc(h, msg, wparam, lparam) }
}

/// A mouse button is down, or was pressed since the last call (a click shorter than a tick).
fn mouse_button_pressed() -> bool {
  [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().fold(false, |any, vk| {
    let s = unsafe { GetAsyncKeyState(vk.0 as i32) } as u16;
    any | (s & 0x8001 != 0)
  })
}

/// Records the window in front and starts the close watch of the non-activating popup `kind`.
fn start_outside_watch(kind: PopupKind) {
  let fg = unsafe { GetForegroundWindow() }.0 as isize;
  // Clears the "pressed since the last call" bits of clicks made before the popup opened.
  let _ = mouse_button_pressed();
  MGR.with(|m| {
    m.outside_fg.set(fg);
    m.outside.start(TimerMode::Repeated, OUTSIDE_EVERY, move || outside_tick(kind));
  });
}

fn outside_tick(kind: PopupKind) {
  let Some(p) = find(kind).filter(|p| p.open.get()) else {
    return MGR.with(|m| m.outside.stop());
  };
  let me = p.hwnd.get();
  let fg = unsafe { GetForegroundWindow() }.0 as isize;
  let button = mouse_button_pressed();
  let mut cursor = POINT::default();
  let mut rect = RECT::default();
  let known = unsafe { GetCursorPos(&mut cursor).is_ok() && GetWindowRect(HWND(me as *mut _), &mut rect).is_ok() };
  let fg_open = MGR.with(|m| m.outside_fg.get());
  let button = button && known && !(p.hooks.inside)((cursor.x, cursor.y));
  if outside_close(fg, fg_open, me, button, (cursor.x, cursor.y), rect.into()) {
    hide_inner(&p, false, false);
  }
}

#[cfg(test)]
mod tests {
  use super::*;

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

  const POPUP: Area = Area { left: 100, top: 100, right: 500, bottom: 600 };

  #[test]
  fn non_activating_popup_stays_while_nothing_happens() {
    assert!(!outside_close(7, 7, 9, false, (0, 0), POPUP));
    // A click inside it (a row, a button).
    assert!(!outside_close(7, 7, 9, true, (300, 300), POPUP));
    // Transient foreground values.
    assert!(!outside_close(0, 7, 9, false, (0, 0), POPUP));
    assert!(!outside_close(9, 7, 9, false, (0, 0), POPUP));
  }

  #[test]
  fn non_activating_popup_closes_on_foreground_change_or_outside_click() {
    assert!(outside_close(8, 7, 9, false, (300, 300), POPUP));
    assert!(outside_close(7, 7, 9, true, (50, 300), POPUP));
    // The right and bottom edges are outside.
    assert!(outside_close(7, 7, 9, true, (500, 300), POPUP));
    assert!(outside_close(7, 7, 9, true, (300, 600), POPUP));
  }

  #[test]
  fn the_window_waits_for_the_exit_unless_motion_is_off() {
    assert_eq!(hide_delay(false), Duration::ZERO);
    assert!(hide_delay(true) > EXIT_TIME);
    assert!(hide_delay(true) < Duration::from_millis(200));
  }

  #[test]
  fn panels_slide_in_out_of_their_bar() {
    assert_eq!(enter_from(Some(EDGE_BOTTOM)), (0.0, 8.0));
    assert_eq!(enter_from(Some(EDGE_TOP)), (0.0, -8.0));
    assert_eq!(enter_from(Some(EDGE_LEFT)), (-8.0, 0.0));
    assert_eq!(enter_from(Some(EDGE_RIGHT)), (8.0, 0.0));
    // No bar (a hotkey, the launcher, the caret): a small rise.
    assert_eq!(enter_from(None), (0.0, 8.0));
  }
}
