//! The window previews of an app button (`PopupKind::Previews`, ui/previews/previews.slint): one
//! card per window of the group, with its live thumbnail (src/thumbs.rs), its title and a close
//! button, like the Windows 11 taskbar's.
//!
//! Two ways in:
//! - **hover**: the pointer rests `SHOW_DELAY` on an app button with windows. Moving to another
//!   such button switches the panel in place at once (`popups::retarget`); leaving both the button
//!   and the panel closes it after `GRACE` (time to cross the gap between them). Not while another
//!   popup is open or a button is being dragged.
//! - **click** on an app with several windows (it replaces the old text-only window picker): the
//!   panel is *pinned*: it stays when the pointer leaves, takes the arrow keys, Enter, Delete and
//!   Esc (through the keyboard hook, `key_filter`), and a second click on the button closes it.
//!   A click on a hover-opened panel's button pins it.
//!
//! Like the clipboard history the panel never takes the foreground (`Hooks::no_activate`): the
//! app in front keeps its focus while the pointer wanders over the previews. It closes on a click
//! outside it and its bar (popups.rs `outside_tick`, `Hooks::inside`), on a choice, or when the
//! foreground changes.
//!
//! A card's click focuses its window; its X (or a middle click, or Delete) closes the window: the
//! card fades out and the others close the gap. UI thread only, except `key_filter`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use choc_core::settings::{EDGE_LEFT, EDGE_RIGHT};
use choc_core::windows_list;
use slint::{ComponentHandle, Image, Model, ModelRc, Timer, TimerMode, VecModel, Weak};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
  GetAsyncKeyState, VIRTUAL_KEY, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_LAUNCH_APP2, VK_LCONTROL,
  VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NUMLOCK, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT,
  VK_RWIN, VK_SCROLL, VK_SHIFT, VK_SPACE, VK_UP, VK_VOLUME_MUTE,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

use crate::popups::{self, Anchor, OpenCtx, PopupKind};
use crate::thumbs::{self, Rect, Thumbs};
use crate::{PreviewCard, PreviewsWindow, appbar};

/// How long the pointer rests on an app button before its previews open.
pub const SHOW_DELAY: Duration = Duration::from_millis(400);
/// How long the hover-opened panel waits once the pointer left the button and the panel.
pub const GRACE: Duration = Duration::from_millis(300);

/// Layout of ui/previews/previews.slint, logical px. Keep in step with that file.
const CARD_PAD: f32 = 8.0;
const TITLE_H: f32 = 28.0;
const TITLE_GAP: f32 = 4.0;
/// Between the cards, and around them inside the panel.
const GAP: f32 = 6.0;
const PANEL_PAD: f32 = 6.0;
/// Thumbnail slot sizes: the normal one, and the smaller one when many windows don't fit.
const THUMB: (f32, f32) = (200.0, 120.0);
const THUMB_SMALL: (f32, f32) = (144.0, 86.0);
/// Margin from the work area's edges, and how much of the work area's depth (away from the bar)
/// the panel may take.
const MARGIN: f32 = 8.0;
const DEPTH_SHARE: f32 = 0.6;
/// The card's fade-out (Theme.exit-time) plus a frame; then it leaves the model.
const LEAVE: Duration = Duration::from_millis(130);
/// The cards' slide to their new places (Theme.dur-2) plus a frame; then the thumbnails return.
const REFLOW: Duration = Duration::from_millis(220);
/// The panel's enter (Theme.enter-time): the thumbnails fade in after it.
const ENTER: Duration = Duration::from_millis(180);

// --- Pure layout ------------------------------------------------------------------------------------

/// Where the cards go: a grid of `cols` x `rows` cards of `card` size around thumbnails of
/// `thumb` size; the panel is `size`. `shown`: how many cards fit (the first ones are shown).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
  pub cols: usize,
  pub rows: usize,
  pub thumb: (f32, f32),
  pub card: (f32, f32),
  pub size: (f32, f32),
  pub shown: usize,
  /// Cards run down then across (a vertical bar) instead of across then down.
  pub vertical: bool,
}

fn card_size(thumb: (f32, f32)) -> (f32, f32) {
  (thumb.0 + 2.0 * CARD_PAD, CARD_PAD + TITLE_H + TITLE_GAP + thumb.1 + CARD_PAD)
}

/// How many cards of length `card` fit in `room` (at least one).
fn fits(room: f32, card: f32) -> usize {
  (((room - 2.0 * PANEL_PAD + GAP) / (card + GAP)).floor() as usize).max(1)
}

/// The grid for `n` windows in a panel at most `max` (logical px). A horizontal bar lines the
/// cards up across and wraps into rows; a vertical bar (`vertical`) stacks them and wraps into
/// columns. The normal size first, the small one when it doesn't fit; when even that doesn't, as
/// many small cards as fit.
pub fn layout(n: usize, vertical: bool, max: (f32, f32)) -> Layout {
  let n = n.max(1);
  let grid = |thumb: (f32, f32)| {
    let card = card_size(thumb);
    let (per_row, per_col) = (fits(max.0, card.0), fits(max.1, card.1));
    let fit = n <= per_row * per_col;
    let shown = n.min(per_row * per_col);
    let (cols, rows) = if vertical {
      let rows = shown.min(per_col);
      (shown.div_ceil(rows), rows)
    } else {
      let cols = shown.min(per_row);
      (cols, shown.div_ceil(cols))
    };
    let size = (
      2.0 * PANEL_PAD + cols as f32 * card.0 + (cols - 1) as f32 * GAP,
      2.0 * PANEL_PAD + rows as f32 * card.1 + (rows - 1) as f32 * GAP,
    );
    (fit, Layout { cols, rows, thumb, card, size, shown, vertical })
  };
  match grid(THUMB) {
    (true, l) => l,
    _ => grid(THUMB_SMALL).1,
  }
}

/// Top-left of card `i` in the panel (logical px).
pub fn card_pos(l: &Layout, i: usize) -> (f32, f32) {
  let (col, row) = if l.vertical { (i / l.rows, i % l.rows) } else { (i % l.cols, i / l.cols) };
  (PANEL_PAD + col as f32 * (l.card.0 + GAP), PANEL_PAD + row as f32 * (l.card.1 + GAP))
}

/// The thumbnail slot of card `i` (logical px in the panel): x, y, width, height.
pub fn thumb_slot(l: &Layout, i: usize) -> (f32, f32, f32, f32) {
  let (x, y) = card_pos(l, i);
  (x + CARD_PAD, y + CARD_PAD + TITLE_H + TITLE_GAP, l.thumb.0, l.thumb.1)
}

/// The card the keyboard goes to from `sel` (None: nothing lit yet) among `n`: Left / Up back,
/// Right / Down on, wrapping around.
pub fn step(sel: Option<usize>, n: usize, forward: bool) -> Option<usize> {
  if n == 0 {
    return None;
  }
  Some(match (sel, forward) {
    (None, true) => 0,
    (None, false) => n - 1,
    (Some(i), true) => (i + 1) % n,
    (Some(i), false) => (i + n - 1) % n,
  })
}

// --- Pure hover state machine -----------------------------------------------------------------------

/// What the hover asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
  None,
  /// (Re)start the single timer (show delay or close grace).
  Arm(Duration),
  /// Stop the timer.
  Stop,
  /// Open the previews of this group.
  Show(String),
  /// Replace the open previews by this group's, in place (stops the timer).
  Switch(String),
  Close,
}

/// The hover of the app buttons and the panel: which button and whether the panel is under the
/// pointer, the button waiting for its delay, the group shown and whether a click pinned it.
#[derive(Debug, Default)]
pub struct Hover {
  over_button: Option<String>,
  over_panel: bool,
  pending: Option<String>,
  open: Option<String>,
  pinned: bool,
}

impl Hover {
  /// The pointer entered the button of group `key`. `eligible`: it has windows; `blocked`: another
  /// popup is open or a drag is on.
  pub fn button_enter(&mut self, key: &str, eligible: bool, blocked: bool) -> Act {
    self.over_button = Some(key.to_string());
    match &self.open {
      Some(o) if o == key => Act::Stop,
      Some(_) if eligible && !blocked => {
        self.open = Some(key.to_string());
        self.pinned = false;
        Act::Switch(key.to_string())
      }
      // A button without windows: the panel goes after the grace, unless a click pinned it.
      Some(_) if self.pinned => Act::None,
      Some(_) => Act::Arm(GRACE),
      None if eligible && !blocked => {
        self.pending = Some(key.to_string());
        Act::Arm(SHOW_DELAY)
      }
      None => {
        self.pending = None;
        Act::Stop
      }
    }
  }

  /// The pointer left the button of group `key` (None: a button whose group is gone).
  pub fn button_leave(&mut self, key: Option<&str>) -> Act {
    if key.is_none() || self.over_button.as_deref() == key {
      self.over_button = None;
    }
    if key.is_none() || self.pending.as_deref() == key {
      self.pending = None;
    }
    self.after_leave()
  }

  /// The pointer entered (`true`) or left the panel.
  pub fn panel(&mut self, over: bool) -> Act {
    self.over_panel = over;
    match (&self.open, over) {
      (Some(_), true) => Act::Stop,
      (Some(_), false) => self.after_leave(),
      (None, _) => Act::None,
    }
  }

  fn after_leave(&self) -> Act {
    match &self.open {
      Some(_) if !self.pinned && !self.over_panel && self.over_button.is_none() => Act::Arm(GRACE),
      Some(_) => Act::None,
      None if self.pending.is_none() => Act::Stop,
      None => Act::None,
    }
  }

  /// The timer fired.
  pub fn fire(&mut self) -> Act {
    match &self.open {
      None => match self.pending.take() {
        Some(k) if self.over_button.as_deref() == Some(k.as_str()) => {
          self.open = Some(k.clone());
          self.pinned = false;
          Act::Show(k)
        }
        _ => Act::None,
      },
      Some(o) if !self.pinned && !self.over_panel && self.over_button.as_deref() != Some(o.as_str()) => Act::Close,
      Some(_) => Act::None,
    }
  }

  /// A click opened (or pinned) the previews of `key`.
  pub fn pin(&mut self, key: &str) {
    self.open = Some(key.to_string());
    self.pinned = true;
    self.pending = None;
  }

  /// The panel closed (any path).
  pub fn closed(&mut self) {
    self.open = None;
    self.pinned = false;
    self.pending = None;
    self.over_panel = false;
  }

  pub fn open_key(&self) -> Option<&str> {
    self.open.as_deref()
  }

  pub fn pinned(&self) -> bool {
    self.pinned
  }
}

// --- Keyboard (pinned panel, from the keyboard hook) ---------------------------------------------------

/// What a key press does while a pinned panel is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookKey {
  /// Swallowed: Left / Up (false) or Right / Down (true).
  Step(bool),
  Activate,
  /// Close the lit card's window.
  CloseWindow,
  Escape,
  /// Typing: the panel closes and the key goes on to the app.
  Close,
  /// Modifiers, lock and media keys: passed through, the panel stays.
  Ignore,
}

fn is(vk: u32, k: VIRTUAL_KEY) -> bool {
  vk == k.0 as u32
}

/// The decision for a key-down `vk`; `ctrl_or_alt`: a shortcut for the app.
pub fn hook_key(vk: u32, ctrl_or_alt: bool) -> HookKey {
  let passive = [
    VK_SHIFT, VK_LSHIFT, VK_RSHIFT, VK_CONTROL, VK_LCONTROL, VK_RCONTROL, VK_MENU, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN,
    VK_CAPITAL, VK_NUMLOCK, VK_SCROLL,
  ];
  if passive.iter().any(|k| is(vk, *k)) || (VK_VOLUME_MUTE.0 as u32..=VK_LAUNCH_APP2.0 as u32).contains(&vk) {
    return HookKey::Ignore;
  }
  if ctrl_or_alt {
    return HookKey::Close;
  }
  if is(vk, VK_LEFT) || is(vk, VK_UP) {
    HookKey::Step(false)
  } else if is(vk, VK_RIGHT) || is(vk, VK_DOWN) {
    HookKey::Step(true)
  } else if is(vk, VK_RETURN) || is(vk, VK_SPACE) {
    HookKey::Activate
  } else if is(vk, VK_DELETE) {
    HookKey::CloseWindow
  } else if is(vk, VK_ESCAPE) {
    HookKey::Escape
  } else {
    HookKey::Close
  }
}

/// A pinned panel is open: `key_filter` routes the keys.
static KEYS_ON: AtomicBool = AtomicBool::new(false);

/// The keyboard hook's filter (hook thread): true swallows the key.
pub fn key_filter(vk: u32, repeat: bool) -> bool {
  if !KEYS_ON.load(Ordering::SeqCst) {
    return false;
  }
  let held = |k: VIRTUAL_KEY| unsafe { GetAsyncKeyState(k.0 as i32) } as u16 & 0x8000 != 0;
  match hook_key(vk, held(VK_CONTROL) || held(VK_MENU)) {
    HookKey::Ignore => false,
    HookKey::Close if repeat => false,
    HookKey::Close => {
      KEYS_ON.store(false, Ordering::SeqCst);
      let _ = slint::invoke_from_event_loop(hide);
      false
    }
    k => {
      if k == HookKey::Escape {
        KEYS_ON.store(false, Ordering::SeqCst);
      }
      let _ = slint::invoke_from_event_loop(move || {
        with_view(|v| v.key(k));
      });
      true
    }
  }
}

// --- Data from the bar --------------------------------------------------------------------------------

/// A window of the group, as the bar knows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Win {
  pub hwnd: isize,
  pub title: String,
  pub minimized: bool,
  pub active: bool,
}

/// What a panel shows: the group (its key and icon) and its windows.
#[derive(Clone)]
pub struct Data {
  pub key: String,
  pub icon: Option<Image>,
  pub windows: Vec<Win>,
}

// --- View ---------------------------------------------------------------------------------------------

struct View {
  win: Weak<PreviewsWindow>,
  model: Rc<VecModel<PreviewCard>>,
  thumbs: Rc<Thumbs>,
  hover: RefCell<Hover>,
  /// Show delay / close grace.
  timer: Timer,
  /// The data and anchor of the button waiting for its show delay.
  pending: RefCell<Option<(Data, Anchor)>>,
  /// The windows shown (with the closing ones still fading), and which are closing.
  wins: RefCell<Vec<Win>>,
  leaving: RefCell<Vec<isize>>,
  layout: Cell<Layout>,
  /// The keyboard's card.
  sel: Cell<Option<usize>>,
  /// The anchor bar's window (a click on it is not "outside").
  bar: Cell<isize>,
  /// That bar is a left / right one: the cards stack.
  vertical: Cell<bool>,
  /// Largest panel on the anchor's monitor (logical px).
  max: Cell<(f32, f32)>,
  /// Drops the faded-out cards.
  leave_timer: Timer,
  /// Places the thumbnails once the panel or the cards stopped moving.
  place_timer: Timer,
}

thread_local! {
  static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}

fn with_view<R>(f: impl FnOnce(&Rc<View>) -> R) -> Option<R> {
  VIEW.with(|v| v.borrow().clone()).map(|v| f(&v))
}

/// Wires the window. Call once at startup, before `popups::register`.
pub fn install(win: &PreviewsWindow) {
  let model = Rc::new(VecModel::<PreviewCard>::default());
  win.set_cards(ModelRc::from(model.clone()));
  let view = Rc::new(View {
    win: win.as_weak(),
    model,
    thumbs: Thumbs::new(),
    hover: RefCell::new(Hover::default()),
    timer: Timer::default(),
    pending: RefCell::new(None),
    wins: RefCell::new(Vec::new()),
    leaving: RefCell::new(Vec::new()),
    layout: Cell::new(layout(1, false, (1000.0, 1000.0))),
    sel: Cell::new(None),
    bar: Cell::new(0),
    vertical: Cell::new(false),
    max: Cell::new((1000.0, 1000.0)),
    leave_timer: Timer::default(),
    place_timer: Timer::default(),
  });
  VIEW.with(|v| *v.borrow_mut() = Some(view));
  win.on_chosen(|i| {
    with_view(|v| v.choose(i.max(0) as usize));
  });
  win.on_close_window(|i| {
    with_view(|v| v.close_window(i.max(0) as usize));
  });
  win.on_panel_hover(|over| {
    with_view(|v| {
      let act = v.hover.borrow_mut().panel(over);
      v.run(act);
    });
  });
}

impl View {
  fn run(&self, act: Act) {
    match act {
      Act::None => {}
      Act::Arm(d) => {
        self.timer.start(TimerMode::SingleShot, d, || {
          with_view(|v| {
            let act = v.hover.borrow_mut().fire();
            v.run(act);
          });
        });
      }
      Act::Stop => self.timer.stop(),
      Act::Show(key) => {
        self.timer.stop();
        let pending = self.pending.borrow_mut().take();
        match pending {
          Some((data, anchor)) if data.key == key => self.open(data, anchor),
          _ => self.hover.borrow_mut().closed(),
        }
      }
      Act::Switch(key) => {
        self.timer.stop();
        // A hover switch unpins the panel: the keys go back to the app.
        KEYS_ON.store(false, Ordering::SeqCst);
        let pending = self.pending.borrow_mut().take();
        match pending {
          Some((data, anchor)) if data.key == key => self.switch(data, anchor),
          _ => popups::hide(PopupKind::Previews, false),
        }
      }
      Act::Close => {
        self.timer.stop();
        popups::hide(PopupKind::Previews, false);
      }
    }
  }

  /// Sizes the panel for the anchor's monitor and bar, and fills the cards.
  fn fill(&self, data: &Data, anchor: &Anchor) {
    let (vertical, bar) = match anchor {
      Anchor::Bar { hwnd, .. } => {
        let edge = appbar::geom(HWND(*hwnd as *mut _)).map(|g| g.edge);
        (matches!(edge, Some(EDGE_LEFT) | Some(EDGE_RIGHT)), *hwnd)
      }
      _ => (false, 0),
    };
    self.bar.set(bar);
    self.vertical.set(vertical);
    let point = match anchor {
      Anchor::Bar { point, .. } => *point,
      _ => (0, 0),
    };
    let (work, scale) = popups::work_area_at(point);
    let (w, h) = ((work.right - work.left) as f32 / scale, (work.bottom - work.top) as f32 / scale);
    let max = if vertical {
      (w * DEPTH_SHARE, h - 2.0 * MARGIN)
    } else {
      (w - 2.0 * MARGIN, h * DEPTH_SHARE)
    };
    self.max.set(max);
    if let Some(win) = self.win.upgrade() {
      win.set_has_icon(data.icon.is_some());
      win.set_app_icon(data.icon.clone().unwrap_or_default());
    }
    *self.wins.borrow_mut() = data.windows.clone();
    self.leaving.borrow_mut().clear();
    self.sel.set(None);
    self.relayout();
  }

  /// Lays the shown windows out and resizes the panel.
  fn relayout(&self) {
    let Some(win) = self.win.upgrade() else { return };
    let wins = self.wins.borrow();
    let l = layout(wins.len(), self.vertical.get(), self.max.get());
    self.layout.set(l);
    let leaving = self.leaving.borrow();
    let cards: Vec<PreviewCard> = wins
      .iter()
      .take(l.shown)
      .enumerate()
      .map(|(i, w)| {
        let (x, y) = card_pos(&l, i);
        PreviewCard {
          title: w.title.as_str().into(),
          minimized: w.minimized,
          active: w.active,
          leaving: leaving.contains(&w.hwnd),
          x,
          y,
        }
      })
      .collect();
    // Same count: update in place, so the cards slide (a fresh row wouldn't animate).
    if self.model.row_count() == cards.len() {
      for (i, c) in cards.into_iter().enumerate() {
        if self.model.row_data(i).as_ref() != Some(&c) {
          self.model.set_row_data(i, c);
        }
      }
    } else {
      self.model.set_vec(cards);
    }
    win.set_card_w(l.card.0);
    win.set_card_h(l.card.1);
    win.set_thumb_w(l.thumb.0);
    win.set_thumb_h(l.thumb.1);
    win.set_content_w(l.size.0);
    win.set_content_h(l.size.1);
    win.set_sel(self.sel.get().map_or(-1, |i| i as i32));
  }

  /// Registers (or moves) the thumbnails of the shown, non-minimized windows.
  fn place_thumbs(&self) {
    let Some(dest) = popups::hwnd_of(PopupKind::Previews) else { return };
    let Some(win) = self.win.upgrade() else { return };
    let scale = win.window().scale_factor();
    let l = self.layout.get();
    let leaving = self.leaving.borrow();
    let slots: Vec<(isize, Rect)> = self
      .wins
      .borrow()
      .iter()
      .take(l.shown)
      .enumerate()
      .filter(|(_, w)| !w.minimized && !leaving.contains(&w.hwnd) && thumbs::exists(w.hwnd))
      .map(|(i, w)| {
        let (x, y, sw, sh) = thumb_slot(&l, i);
        (w.hwnd, Rect::from_logical(x, y, sw, sh, scale))
      })
      .collect();
    self.thumbs.set(dest, &slots);
  }

  /// Places the thumbnails after `wait` (the panel's enter, the cards' slide) and fades them in.
  fn show_thumbs_after(&self, wait: Duration) {
    self.thumbs.hide();
    let wait = if crate::motion::enabled() { wait } else { Duration::ZERO };
    self.place_timer.start(TimerMode::SingleShot, wait, || {
      with_view(|v| {
        v.place_thumbs();
        v.thumbs.fade_in(Duration::ZERO);
      });
    });
  }

  fn open(&self, data: Data, anchor: Anchor) {
    self.fill(&data, &anchor);
    popups::open(PopupKind::Previews, anchor, "");
    if popups::hwnd_of(PopupKind::Previews).is_none() {
      self.hover.borrow_mut().closed();
      return;
    }
    self.show_thumbs_after(ENTER);
  }

  fn switch(&self, data: Data, anchor: Anchor) {
    self.thumbs.clear();
    self.fill(&data, &anchor);
    if !popups::retarget(PopupKind::Previews, anchor.clone()) {
      self.open(data, anchor);
      return;
    }
    self.show_thumbs_after(Duration::ZERO);
  }

  fn choose(&self, i: usize) {
    let Some(w) = self.wins.borrow().get(i).cloned() else { return };
    if self.leaving.borrow().contains(&w.hwnd) {
      return;
    }
    popups::hide(PopupKind::Previews, false);
    std::thread::spawn(move || windows_list::focus_window(w.hwnd));
  }

  /// Closes window `i` (WM_CLOSE): its card fades out, then the others close the gap.
  fn close_window(&self, i: usize) {
    let Some(w) = self.wins.borrow().get(i).cloned() else { return };
    if self.leaving.borrow().contains(&w.hwnd) {
      return;
    }
    self.thumbs.remove(w.hwnd);
    self.leaving.borrow_mut().push(w.hwnd);
    windows_list::close_window(w.hwnd);
    self.relayout();
    let delay = if crate::motion::enabled() { LEAVE } else { Duration::ZERO };
    self.leave_timer.start(TimerMode::SingleShot, delay, || {
      with_view(|v| v.drop_leaving());
    });
  }

  /// The closed windows' cards faded out: they go, the rest slide together.
  fn drop_leaving(&self) {
    let gone: Vec<isize> = std::mem::take(&mut *self.leaving.borrow_mut());
    self.wins.borrow_mut().retain(|w| !gone.contains(&w.hwnd));
    if self.wins.borrow().is_empty() {
      popups::hide(PopupKind::Previews, false);
      return;
    }
    let n = self.wins.borrow().len();
    self.sel.set(self.sel.get().map(|s| s.min(n - 1)));
    self.relayout();
    popups::reposition(PopupKind::Previews);
    self.show_thumbs_after(REFLOW);
  }

  /// The group's windows changed while the panel shows them (opened, closed, renamed).
  fn update(&self, data: &Data) {
    let leaving = self.leaving.borrow().clone();
    let now: Vec<Win> = data.windows.iter().filter(|w| !leaving.contains(&w.hwnd)).cloned().collect();
    let kept: Vec<Win> = self.wins.borrow().iter().filter(|w| !leaving.contains(&w.hwnd)).cloned().collect();
    if now == kept {
      return;
    }
    if now.is_empty() {
      popups::hide(PopupKind::Previews, false);
      return;
    }
    let same_set = now.len() == kept.len() && now.iter().zip(&kept).all(|(a, b)| a.hwnd == b.hwnd && a.minimized == b.minimized);
    // Closing cards stay until their fade ends (`drop_leaving`).
    let mut wins = now;
    for w in self.wins.borrow().iter().filter(|w| leaving.contains(&w.hwnd)) {
      wins.push(w.clone());
    }
    *self.wins.borrow_mut() = wins;
    let n = self.wins.borrow().len();
    self.sel.set(self.sel.get().filter(|&s| s < n));
    self.relayout();
    if same_set {
      // Only titles or the active mark changed: the thumbnails stay where they are.
      return;
    }
    popups::reposition(PopupKind::Previews);
    self.show_thumbs_after(REFLOW);
  }

  fn key(&self, k: HookKey) {
    let n = self.wins.borrow().len().min(self.layout.get().shown);
    match k {
      HookKey::Step(forward) => {
        self.sel.set(step(self.sel.get(), n, forward));
        if let Some(win) = self.win.upgrade() {
          win.set_sel(self.sel.get().map_or(-1, |i| i as i32));
        }
      }
      HookKey::Activate => {
        if let Some(i) = self.sel.get() {
          self.choose(i);
        }
      }
      HookKey::CloseWindow => {
        if let Some(i) = self.sel.get() {
          self.close_window(i);
        }
      }
      HookKey::Escape | HookKey::Close => popups::hide(PopupKind::Previews, false),
      HookKey::Ignore => {}
    }
  }
}

// --- API for the bar -----------------------------------------------------------------------------------

/// The pointer entered the app button of group `key`. `target`: its previews and the button's
/// anchor when it has windows (None: nothing to preview). `blocked`: a drag is on.
pub fn button_enter(key: &str, target: Option<(Data, Anchor)>, blocked: bool) {
  with_view(|v| {
    let other_popup = popups::open_kind().is_some_and(|k| k != PopupKind::Previews);
    let eligible = target.is_some();
    *v.pending.borrow_mut() = target;
    let act = v.hover.borrow_mut().button_enter(key, eligible, blocked || other_popup);
    v.run(act);
  });
}

/// The pointer left the app button of group `key` (None: its group is gone).
pub fn button_leave(key: Option<&str>) {
  with_view(|v| {
    let act = v.hover.borrow_mut().button_leave(key);
    v.run(act);
  });
}

/// A click on an app with several windows: opens its previews pinned; pins a hover-opened
/// panel of the same app; a second click on a pinned one closes it.
pub fn click(data: Data, anchor: Anchor) {
  with_view(|v| {
    let (same, pinned) = {
      let h = v.hover.borrow();
      (h.open_key() == Some(data.key.as_str()), h.pinned())
    };
    v.timer.stop();
    if same && pinned {
      popups::hide(PopupKind::Previews, false);
      return;
    }
    let open_other = !same && popups::hwnd_of(PopupKind::Previews).is_some();
    v.hover.borrow_mut().pin(&data.key);
    if same {
      v.update(&data);
    } else if open_other {
      v.switch(data, anchor);
    } else {
      v.open(data, anchor);
    }
    KEYS_ON.store(popups::hwnd_of(PopupKind::Previews).is_some(), Ordering::SeqCst);
  });
}

/// The group shown (None when the panel is closed).
pub fn open_key() -> Option<String> {
  popups::hwnd_of(PopupKind::Previews)?;
  with_view(|v| v.hover.borrow().open_key().map(str::to_string)).flatten()
}

/// The bar's windows changed: `data` is the open group now (None: it is gone).
pub fn refresh(data: Option<Data>) {
  match data {
    Some(d) => {
      with_view(|v| v.update(&d));
    }
    None => hide(),
  }
}

/// Hides the panel if it is open, and forgets a pending hover.
pub fn hide() {
  with_view(|v| {
    v.timer.stop();
    v.pending.borrow_mut().take();
  });
  popups::hide(PopupKind::Previews, false);
}

// --- Popup hooks -----------------------------------------------------------------------------------------

/// `Hooks::prepare`: the cards were filled before the open.
pub fn prepare(_ctx: &OpenCtx) {}

/// `Hooks::hidden`: the thumbnails go at once (they can't fade with the panel), the state resets.
pub fn hidden() {
  KEYS_ON.store(false, Ordering::SeqCst);
  with_view(|v| {
    v.thumbs.clear();
    v.timer.stop();
    v.place_timer.stop();
    v.leave_timer.stop();
    v.leaving.borrow_mut().clear();
    v.sel.set(None);
    v.hover.borrow_mut().closed();
  });
}

/// `Hooks::inside`: a press on the anchor bar is not "outside" (the bar's own click handling
/// decides: pin, switch or close).
pub fn inside(p: (i32, i32)) -> bool {
  let bar = with_view(|v| v.bar.get()).unwrap_or(0);
  if bar == 0 {
    return false;
  }
  let mut r = RECT::default();
  if unsafe { GetWindowRect(HWND(bar as *mut _), &mut r) }.is_err() {
    return false;
  }
  p.0 >= r.left && p.0 < r.right && p.1 >= r.top && p.1 < r.bottom
}

#[cfg(test)]
mod tests {
  use super::*;

  fn act_key(a: &Act) -> Option<&str> {
    match a {
      Act::Show(k) | Act::Switch(k) => Some(k),
      _ => None,
    }
  }

  #[test]
  fn a_single_window_is_one_normal_card() {
    let l = layout(1, false, (1900.0, 600.0));
    assert_eq!((l.cols, l.rows, l.shown), (1, 1, 1));
    assert_eq!(l.thumb, THUMB);
    assert_eq!(l.size, (2.0 * PANEL_PAD + 216.0, 2.0 * PANEL_PAD + 168.0));
    assert_eq!(thumb_slot(&l, 0), (PANEL_PAD + 8.0, PANEL_PAD + 40.0, 200.0, 120.0));
  }

  #[test]
  fn cards_line_up_and_wrap_into_rows_on_a_horizontal_bar() {
    // 1000 px wide: 4 cards of 216 + gaps fit across.
    let l = layout(6, false, (1000.0, 600.0));
    assert_eq!((l.cols, l.rows, l.shown), (4, 2, 6));
    assert_eq!(card_pos(&l, 4), (PANEL_PAD, PANEL_PAD + 168.0 + GAP));
    assert!(l.size.0 <= 1000.0);
  }

  #[test]
  fn cards_stack_and_wrap_into_columns_on_a_vertical_bar() {
    let l = layout(5, true, (1000.0, 700.0));
    // 700 px high: 3 cards of 168 + gaps per column.
    assert_eq!((l.cols, l.rows, l.shown), (2, 3, 5));
    assert_eq!(card_pos(&l, 3), (PANEL_PAD + 216.0 + GAP, PANEL_PAD));
  }

  #[test]
  fn too_many_windows_get_smaller_cards_then_are_capped() {
    let l = layout(10, false, (1000.0, 360.0));
    assert_eq!(l.thumb, THUMB_SMALL);
    assert!(l.size.0 <= 1000.0 && l.size.1 <= 360.0);
    assert_eq!(l.shown, 10);
    let l = layout(100, false, (1000.0, 360.0));
    assert_eq!(l.thumb, THUMB_SMALL);
    assert!(l.shown < 100 && l.size.0 <= 1000.0 && l.size.1 <= 360.0);
  }

  #[test]
  fn the_keyboard_wraps_around_the_cards() {
    assert_eq!(step(None, 3, true), Some(0));
    assert_eq!(step(None, 3, false), Some(2));
    assert_eq!(step(Some(2), 3, true), Some(0));
    assert_eq!(step(Some(0), 3, false), Some(2));
    assert_eq!(step(None, 0, true), None);
  }

  #[test]
  fn resting_on_a_button_shows_its_previews_after_the_delay() {
    let mut h = Hover::default();
    assert_eq!(h.button_enter("a", true, false), Act::Arm(SHOW_DELAY));
    let a = h.fire();
    assert_eq!(act_key(&a), Some("a"));
    assert_eq!(h.open_key(), Some("a"));
  }

  #[test]
  fn leaving_before_the_delay_shows_nothing() {
    let mut h = Hover::default();
    h.button_enter("a", true, false);
    assert_eq!(h.button_leave(Some("a")), Act::Stop);
    assert_eq!(h.fire(), Act::None);
  }

  #[test]
  fn no_previews_for_buttons_without_windows_or_while_blocked() {
    let mut h = Hover::default();
    assert_eq!(h.button_enter("a", false, false), Act::Stop);
    assert_eq!(h.button_enter("b", true, true), Act::Stop);
    assert_eq!(h.fire(), Act::None);
  }

  #[test]
  fn another_button_switches_at_once() {
    let mut h = Hover::default();
    h.button_enter("a", true, false);
    h.fire();
    h.button_leave(Some("a"));
    assert_eq!(act_key(&h.button_enter("b", true, false)), Some("b"));
    assert_eq!(h.open_key(), Some("b"));
    // Enter before leave (the order Slint may use) switches the same way.
    assert_eq!(act_key(&h.button_enter("c", true, false)), Some("c"));
    assert_eq!(h.button_leave(Some("b")), Act::None);
  }

  #[test]
  fn leaving_button_and_panel_closes_after_the_grace() {
    let mut h = Hover::default();
    h.button_enter("a", true, false);
    h.fire();
    assert_eq!(h.button_leave(Some("a")), Act::Arm(GRACE));
    // Into the panel in time: it stays.
    assert_eq!(h.panel(true), Act::Stop);
    assert_eq!(h.panel(false), Act::Arm(GRACE));
    assert_eq!(h.fire(), Act::Close);
  }

  #[test]
  fn back_on_the_button_keeps_it() {
    let mut h = Hover::default();
    h.button_enter("a", true, false);
    h.fire();
    h.button_leave(Some("a"));
    assert_eq!(h.button_enter("a", true, false), Act::Stop);
    assert_eq!(h.fire(), Act::None);
  }

  #[test]
  fn a_button_without_windows_closes_a_hover_panel_but_not_a_pinned_one() {
    let mut h = Hover::default();
    h.button_enter("a", true, false);
    h.fire();
    assert_eq!(h.button_enter("x", false, false), Act::Arm(GRACE));
    assert_eq!(h.fire(), Act::Close);
    let mut h = Hover::default();
    h.pin("a");
    assert_eq!(h.button_enter("x", false, false), Act::None);
    assert_eq!(h.button_leave(Some("x")), Act::None);
    assert_eq!(h.fire(), Act::None);
  }

  #[test]
  fn a_pinned_panel_stays_when_the_pointer_leaves() {
    let mut h = Hover::default();
    h.pin("a");
    assert_eq!(h.panel(false), Act::None);
    assert_eq!(h.fire(), Act::None);
    h.closed();
    assert_eq!(h.open_key(), None);
  }

  #[test]
  fn keys_of_a_pinned_panel() {
    assert_eq!(hook_key(VK_LEFT.0 as u32, false), HookKey::Step(false));
    assert_eq!(hook_key(VK_DOWN.0 as u32, false), HookKey::Step(true));
    assert_eq!(hook_key(VK_RETURN.0 as u32, false), HookKey::Activate);
    assert_eq!(hook_key(VK_DELETE.0 as u32, false), HookKey::CloseWindow);
    assert_eq!(hook_key(VK_ESCAPE.0 as u32, false), HookKey::Escape);
    assert_eq!(hook_key(0x41, false), HookKey::Close);
    assert_eq!(hook_key(VK_LEFT.0 as u32, true), HookKey::Close);
    assert_eq!(hook_key(VK_SHIFT.0 as u32, false), HookKey::Ignore);
  }
}
