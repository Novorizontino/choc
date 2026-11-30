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

/// How long the "searching" hint stays (`SEARCH_MS` in CastView.tsx).
const SEARCH: Duration = Duration::from_secs(10);

// --- Pure logic -----------------------------------------------------------------------------------------

/// The devices in display order: wireless displays first, then audio (the core sorts by kind
/// name, which puts audio first). Names keep the core's order inside a group.
pub fn ordered(devices: &[CastDevice]) -> Vec<&CastDevice> {
  let displays = devices.iter().filter(|d| d.kind == "display");
  let audio = devices.iter().filter(|d| d.kind == "audio");
  displays.chain(audio).collect()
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
      action: action_label(d).into(),
    });
  }
  out
}

// --- View -----------------------------------------------------------------------------------------------

struct State {
  nav: Nav,
  devices: Vec<CastDevice>,
  searching: bool,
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
      win.set_searching(st.searching);
      win.set_sel(st.nav.sel() as i32);
    }
  }

  fn set_devices(&self, devices: Vec<CastDevice>) {
    {
      let mut st = self.st.borrow_mut();
      let n = devices.len();
      st.devices = devices;
      st.nav.set_count(n);
    }
    self.push();
  }

  fn activate(&self, i: usize) {
    let id = ordered(&self.st.borrow().devices).get(i).map(|d| d.id.clone());
    let Some(id) = id else { return };
    popups::hide(PopupKind::Cast, false);
    spawn("cast-connect", move || {
      if let Err(e) = cast::open_system_flow(&id) {
        eprintln!("[cast] {e}");
      }
    });
  }

  fn open_bluetooth(&self) {
    popups::hide(PopupKind::Cast, false);
    spawn("cast-settings", || {
      if let Err(e) = windows_list::launch("ms-settings:bluetooth".into()) {
        eprintln!("[cast] {e}");
      }
    });
  }

  fn key(&self, code: i32) {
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
    st: RefCell::new(State { nav: Nav::new(1), devices: Vec::new(), searching: false }),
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
    {
      let mut st = v.st.borrow_mut();
      st.searching = true;
      st.nav.set_sel(0);
    }
    v.push();
    let weak = Rc::downgrade(v);
    v.search.start(TimerMode::SingleShot, SEARCH, move || {
      if let Some(v) = weak.upgrade() {
        v.st.borrow_mut().searching = false;
        v.push();
      }
    });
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
    assert_eq!(ids, ["b", "a", "c"]);
  }

  #[test]
  fn only_the_first_row_of_a_group_has_a_title() {
    let list = vec![dev("a", "audio", false), dev("b", "display", false), dev("c", "audio", true)];
    let r = rows(&list);
    let titles: Vec<&str> = r.iter().map(|x| x.section.as_str()).collect();
    assert_eq!(titles, ["Telas sem fio", "Áudio", ""]);
    assert!(r[2].connected);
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
}
