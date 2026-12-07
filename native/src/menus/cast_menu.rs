//! Win+K (src/menus/CastView.tsx): wireless displays and paired Bluetooth audio devices.
//!
//! The core discovers them while the popup is shown (`cast::start_discovery`, which watches
//! `menus::shown(Menu::Cast)`) and pushes `Event::CastDevicesChanged`. The core cannot connect a
//! device itself: `open_system_flow` hands it to the Windows flow, so activating a row (connect or
//! disconnect) closes the popup first and then calls it, like the web.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use choc_core::Event;
use choc_core::cast::{self, CastDevice};
use choc_core::host::Menu;
use choc_core::windows_list;
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use super::{Key, Nav, Out, set_shown, spawn};
use crate::popups::{self, OpenCtx, PopupKind};
use crate::{CastRow, CastWindow};

/// How long the spinner may spin. Past it the list (or the empty state) shows; the watchers keep
/// running, so late devices still come in.
const SEARCH: Duration = Duration::from_secs(8);

// --- Pure logic -----------------------------------------------------------------------------------------

/// The devices in display order: wireless displays first, then audio (the core sorts by kind
/// name, which puts audio first). Names keep the core's order inside a group.
pub fn ordered(devices: &[CastDevice]) -> Vec<&CastDevice> {
  let mut out: Vec<&CastDevice> = Vec::with_capacity(devices.len());
  for kind in ["display", "audio"] {
    let mut group: Vec<&CastDevice> = devices.iter().filter(|d| d.kind == kind).collect();
    // Connected ones first; the sort is stable, so names keep the core's order.
    group.sort_by_key(|d| !d.connected);
    out.extend(group);
  }
  out
}

/// What the body of the window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Body {
  /// The device list.
  List,
  /// Nothing yet, still looking.
  Searching,
  /// Nothing found, the search is over.
  Empty,
  /// The search could not start.
  Failed,
}

/// Is the spinner on? Only while a watcher still enumerates and the timeout has not struck.
pub fn spinning(enumerating: bool, failed: bool, timed_out: bool) -> bool {
  enumerating && !failed && !timed_out
}

pub fn body(devices: usize, enumerating: bool, failed: bool, timed_out: bool) -> Body {
  if devices > 0 {
    Body::List
  } else if failed {
    Body::Failed
  } else if spinning(enumerating, failed, timed_out) {
    Body::Searching
  } else {
    Body::Empty
  }
}

/// Second line of a row.
pub fn subtitle(d: &CastDevice) -> &'static str {
  match (d.connected, d.kind) {
    (true, _) => "Conectado",
    (false, "display") => "Tela sem fio",
    (false, _) => "Áudio Bluetooth pareado",
  }
}

/// Label of the pill at the end of a row.
pub fn action_label(d: &CastDevice) -> &'static str {
  if d.connected {
    "Desconectar"
  } else if d.can_connect {
    "Conectar"
  } else {
    "Abrir no Windows"
  }
}

/// Rows for the window: the first of each group carries its title.
pub fn rows(devices: &[CastDevice]) -> Vec<CastRow> {
  let mut out = Vec::new();
  let mut last: Option<&str> = None;
  for d in ordered(devices) {
    let section = if last == Some(d.kind) {
      ""
    } else if d.kind == "display" {
      "Telas sem fio"
    } else {
      "Áudio"
    };
    last = Some(d.kind);
    out.push(CastRow {
      section: section.into(),
      name: d.name.as_str().into(),
      glyph: if d.kind == "display" { "display" } else { "sound" }.into(),
      connected: d.connected,
      subtitle: subtitle(d).into(),
      action: action_label(d).into(),
    });
  }
  out
}

// --- View -----------------------------------------------------------------------------------------------

struct State {
  nav: Nav,
  devices: Vec<CastDevice>,
  /// Some watcher is still on its first enumeration (from the core).
  enumerating: bool,
  /// No watcher could start (from the core).
  failed: bool,
  /// The spinner timeout struck.
  timed_out: bool,
}

struct View {
  win: slint::Weak<CastWindow>,
  rows: Rc<VecModel<CastRow>>,
  st: RefCell<State>,
  search: Timer,
}

thread_local! {
  static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}

fn with_view<R>(f: impl FnOnce(&Rc<View>) -> R) -> Option<R> {
  VIEW.with(|v| v.borrow().clone()).map(|v| f(&v))
}

impl View {
  fn push_sel(&self) {
    if let Some(win) = self.win.upgrade() {
      win.set_sel(self.st.borrow().nav.sel() as i32);
    }
  }

  fn push(&self) {
    let st = self.st.borrow();
    self.rows.set_vec(rows(&st.devices));
    if let Some(win) = self.win.upgrade() {
      win.set_searching(spinning(st.enumerating, st.failed, st.timed_out));
      let b = body(st.devices.len(), st.enumerating, st.failed, st.timed_out);
      win.set_body(match b {
        Body::List => 0,
        Body::Searching => 1,
        Body::Empty => 2,
        Body::Failed => 3,
      });
      win.set_sel(st.nav.sel() as i32);
    }
  }

  fn set_devices(&self, devices: Vec<CastDevice>) {
    let progress = cast::progress();
    {
      let mut st = self.st.borrow_mut();
      let n = devices.len();
      st.devices = devices;
      st.enumerating = progress.enumerating;
      st.failed = progress.failed;
      st.nav.set_count(n);
    }
    self.push();
  }

  /// Starts the spinner (and its timeout) over.
  fn begin_search(self: &Rc<Self>) {
    {
      let mut st = self.st.borrow_mut();
      st.enumerating = true;
      st.failed = false;
      st.timed_out = false;
    }
    self.push();
    let weak = Rc::downgrade(self);
    self.search.start(TimerMode::SingleShot, SEARCH, move || {
      if let Some(v) = weak.upgrade() {
        v.st.borrow_mut().timed_out = true;
        v.push();
      }
    });
  }

  fn rescan(self: &Rc<Self>) {
    self.begin_search();
    spawn("cast-rescan", cast::rescan);
  }

  fn activate(self: &Rc<Self>, i: usize) {
    let id = ordered(&self.st.borrow().devices).get(i).map(|d| d.id.clone());
    let Some(id) = id else {
      // Enter on the empty state searches again.
      if self.st.borrow().devices.is_empty() {
        self.rescan();
      }
      return;
    };
    popups::hide(PopupKind::Cast, false);
    spawn("cast-connect", move || {
      if let Err(e) = cast::open_system_flow(&id) {
        log::warn!("[cast] {e}");
      }
    });
  }

  fn open_bluetooth(&self) {
    popups::hide(PopupKind::Cast, false);
    spawn("cast-settings", || {
      if let Err(e) = windows_list::launch("ms-settings:bluetooth".into()) {
        log::warn!("[cast] {e}");
      }
    });
  }

  fn key(self: &Rc<Self>, code: i32) {
    let Some(key) = Key::from_code(code) else { return };
    let out = self.st.borrow_mut().nav.press(key);
    match out {
      Out::Close => popups::hide(PopupKind::Cast, false),
      Out::Activate(i) => self.activate(i),
      Out::Moved(_) => self.push_sel(),
      Out::Delete(_) | Out::None => {}
    }
  }

  fn hover(&self, i: usize) {
    let moved = {
      let mut st = self.st.borrow_mut();
      let before = st.nav.sel();
      st.nav.set_sel(i);
      before != st.nav.sel()
    };
    if moved {
      self.push_sel();
    }
  }
}

pub fn install(win: &CastWindow) {
  let rows = Rc::new(VecModel::<CastRow>::default());
  win.set_rows(ModelRc::from(rows.clone()));
  let view = Rc::new(View {
    win: win.as_weak(),
    rows,
    st: RefCell::new(State { nav: Nav::new(1), devices: Vec::new(), enumerating: false, failed: false, timed_out: false }),
    search: Timer::default(),
  });
  VIEW.with(|c| *c.borrow_mut() = Some(view));

  win.on_key(|c| {
    with_view(|v| v.key(c));
  });
  win.on_hovered(|i| {
    with_view(|v| v.hover(i.max(0) as usize));
  });
  win.on_choose(|i| {
    with_view(|v| v.activate(i.max(0) as usize));
  });
  win.on_rescan(|| {
    with_view(|v| v.rescan());
  });
  win.on_open_bluetooth(|| {
    with_view(|v| v.open_bluetooth());
  });
}

pub fn on_event(ev: &Event) {
  if let Event::CastDevicesChanged(devices) = ev {
    let devices = devices.clone();
    with_view(|v| v.set_devices(devices));
  }
}

pub fn prepare(_ctx: &OpenCtx) {
  set_shown(Menu::Cast, true);
  with_view(|v| {
    v.st.borrow_mut().nav.set_sel(0);
    v.begin_search();
  });
}

pub fn after_show() {
  with_view(|v| {
    if let Some(win) = v.win.upgrade() {
      win.invoke_reset_scroll();
      win.invoke_focus_panel();
    }
  });
  // Starts the discovery session; the devices come back as events, this is the first snapshot.
  spawn("cast-discover", || {
    // A fresh search on every open (the core starts it, or restarts a session still winding down).
    cast::rescan();
    let devices = cast::get_cast_devices();
    let _ = slint::invoke_from_event_loop(move || {
      with_view(|v| v.set_devices(devices));
    });
  });
}

pub fn hidden() {
  set_shown(Menu::Cast, false);
  with_view(|v| v.search.stop());
}

#[cfg(test)]
mod tests {
  use super::*;

  fn dev(id: &str, kind: &'static str, connected: bool) -> CastDevice {
    CastDevice { id: id.into(), name: id.into(), kind, connected, can_connect: false }
  }

  #[test]
  fn displays_come_before_audio() {
    let list = vec![dev("a", "audio", false), dev("b", "display", false), dev("c", "audio", true)];
    let ids: Vec<&str> = ordered(&list).iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["b", "c", "a"]);
  }

  #[test]
  fn only_the_first_row_of_a_group_has_a_title() {
    let list = vec![dev("a", "audio", false), dev("b", "display", false), dev("c", "audio", true)];
    let r = rows(&list);
    let titles: Vec<&str> = r.iter().map(|x| x.section.as_str()).collect();
    assert_eq!(titles, ["Telas sem fio", "Áudio", ""]);
    assert!(r[1].connected);
    assert_eq!(r[0].glyph.as_str(), "display");
    assert_eq!(r[1].glyph.as_str(), "sound");
  }

  #[test]
  fn action_labels() {
    let mut d = dev("a", "display", false);
    assert_eq!(action_label(&d), "Abrir no Windows");
    d.can_connect = true;
    assert_eq!(action_label(&d), "Conectar");
    d.connected = true;
    assert_eq!(action_label(&d), "Desconectar");
  }

  #[test]
  fn no_devices_no_rows() {
    assert!(rows(&[]).is_empty());
  }

  #[test]
  fn connected_devices_lead_their_group() {
    let list = vec![dev("a", "display", false), dev("b", "display", true), dev("c", "audio", false), dev("d", "audio", true)];
    let ids: Vec<&str> = ordered(&list).iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["b", "a", "d", "c"]);
  }

  #[test]
  fn subtitles() {
    assert_eq!(subtitle(&dev("a", "display", true)), "Conectado");
    assert_eq!(subtitle(&dev("a", "display", false)), "Tela sem fio");
    assert_eq!(subtitle(&dev("a", "audio", false)), "Áudio Bluetooth pareado");
  }

  #[test]
  fn spinner_stops_on_timeout_or_end_of_enumeration() {
    assert!(spinning(true, false, false));
    assert!(!spinning(true, false, true));
    assert!(!spinning(false, false, false));
    assert!(!spinning(true, true, false));
  }

  #[test]
  fn body_state_machine() {
    // Devices always win, even while searching.
    assert_eq!(body(2, true, false, false), Body::List);
    assert_eq!(body(0, true, false, false), Body::Searching);
    // The timeout ends the spinner with the empty state, never with an endless wait.
    assert_eq!(body(0, true, false, true), Body::Empty);
    assert_eq!(body(0, false, false, false), Body::Empty);
    assert_eq!(body(0, false, true, false), Body::Failed);
    assert_eq!(body(0, true, true, false), Body::Failed);
  }
}
