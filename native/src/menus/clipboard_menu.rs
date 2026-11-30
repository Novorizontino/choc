//! Win+V (src/menus/ClipboardView.tsx): the clipboard history. Text and image items, Enter or a
//! click pastes, Delete or the x removes one, the trash button clears everything.
//!
//! The core pushes the whole history as `Event::ClipboardChanged` while the popup is shown (it
//! checks `menus::shown(Menu::Clipboard)`); the first read comes from a worker on show. Thumbnails
//! arrive as JPEG or PNG data URLs: they are decoded on one worker thread, once per item id, and
//! come back as `SharedPixelBuffer`s (the `slint::Image` is made on the UI thread).
//!
//! The popup opens next to the text caret of the window in front (`Placement::NearCaret`, see
//! `caret.rs`), centered when there is none.
//!
//! A paste is three steps, like the web: put the item on the system clipboard (worker), hide the
//! popup so the window that had the focus gets it back, foreground and focused control (UI
//! thread, `popups::hide_inner` + `caret::restore_focus`), then send Ctrl+V (worker) once that
//! focus give-back has settled.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use choc_core::Event;
use choc_core::clipboard::{self, ClipboardHistory, ClipboardItem};
use choc_core::host::Menu;
use choc_core::windows_list;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use super::{Key, Nav, Out, set_shown, spawn};
use crate::center_view::{decode_image, parse_iso_utc};
use crate::popups::{self, OpenCtx, PopupKind};
use crate::{ClipRow, ClipboardWindow};

/// Room for an image inside a row: the row's content width and the web's `max-height`.
const IMG_MAX_W: f32 = 324.0;
const IMG_MAX_H: f32 = 110.0;
/// A text item is cut here before it goes to the window (it shows four lines).
const TEXT_MAX_CHARS: usize = 600;
const TEXT_MAX_LINES: usize = 8;
/// How long the paste waits for the popup to be hidden before sending the keys anyway.
const HIDE_WAIT: Duration = Duration::from_millis(500);
/// Margin after the popup's second focus give-back before Ctrl+V goes out.
const FOCUS_SETTLE: Duration = Duration::from_millis(20);

// --- Pure logic -----------------------------------------------------------------------------------------

/// "agora", "5 min", "3 h", "2 d" (`ago` in ClipboardView.tsx).
pub fn ago(now: i64, then: i64) -> String {
  let min = ((now - then).max(0) as f64 / 60.0).round() as i64;
  if min < 1 {
    return "agora".into();
  }
  if min < 60 {
    return format!("{min} min");
  }
  let h = (min as f64 / 60.0).round() as i64;
  if h < 24 { format!("{h} h") } else { format!("{} d", (h as f64 / 24.0).round() as i64) }
}

/// Size an image is drawn at: its own size, shrunk to fit the row (never enlarged).
pub fn fit(w: u32, h: u32, max_w: f32, max_h: f32) -> (f32, f32) {
  if w == 0 || h == 0 {
    return (0.0, 0.0);
  }
  let (w, h) = (w as f32, h as f32);
  let s = (max_w / w).min(max_h / h).min(1.0);
  ((w * s).round(), (h * s).round())
}

/// The part of a text item the window shows: a few lines, a few hundred characters.
pub fn preview(text: &str) -> String {
  let mut out = String::new();
  for (n, line) in text.lines().enumerate() {
    if n >= TEXT_MAX_LINES || out.chars().count() >= TEXT_MAX_CHARS {
      break;
    }
    if n > 0 {
      out.push('\n');
    }
    out.push_str(line);
  }
  out.chars().take(TEXT_MAX_CHARS).collect()
}

fn now_secs() -> i64 {
  SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// --- View -----------------------------------------------------------------------------------------------

struct State {
  nav: Nav,
  enabled: bool,
  items: Vec<ClipboardItem>,
  /// Decoded thumbnails by item id, and the ids already sent to the decoder.
  images: HashMap<String, SharedPixelBuffer<Rgba8Pixel>>,
  requested: HashSet<String>,
}

struct View {
  win: slint::Weak<ClipboardWindow>,
  rows: Rc<VecModel<ClipRow>>,
  st: RefCell<State>,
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
    let now = now_secs();
    let rows: Vec<ClipRow> = st
      .items
      .iter()
      .map(|it| {
        let time = parse_iso_utc(&it.time).map(|t| ago(now, t)).unwrap_or_default();
        let mut row = ClipRow {
          kind: 2,
          text: Default::default(),
          image: Image::default(),
          iw: 0.0,
          ih: 0.0,
          time: time.into(),
        };
        if it.kind == "image" && it.image.is_some() {
          row.kind = 1;
          if let Some(buf) = st.images.get(&it.id) {
            let (w, h) = fit(buf.width(), buf.height(), IMG_MAX_W, IMG_MAX_H);
            row.image = Image::from_rgba8(buf.clone());
            row.iw = w;
            row.ih = h;
          }
        } else if let Some(t) = it.text.as_deref().filter(|t| !t.is_empty()) {
          row.kind = 0;
          row.text = preview(t).into();
        }
        row
      })
      .collect();
    self.rows.set_vec(rows);
    if let Some(win) = self.win.upgrade() {
      win.set_history_enabled(st.enabled);
      win.set_sel(st.nav.sel() as i32);
    }
  }

  /// A new history from the core: keeps the selection, decodes the thumbnails not seen yet.
  fn set_history(&self, h: ClipboardHistory) {
    let todo: Vec<(String, String)> = {
      let mut st = self.st.borrow_mut();
      st.enabled = h.enabled;
      st.nav.set_count(h.items.len());
      let ids: HashSet<&str> = h.items.iter().map(|i| i.id.as_str()).collect();
      st.images.retain(|id, _| ids.contains(id.as_str()));
      st.requested.retain(|id| ids.contains(id.as_str()));
      let mut todo = Vec::new();
      for it in &h.items {
        if let Some(url) = &it.image
          && st.requested.insert(it.id.clone())
        {
          todo.push((it.id.clone(), url.clone()));
        }
      }
      st.items = h.items;
      todo
    };
    self.push();
    if !todo.is_empty() {
      spawn("clipboard-images", move || {
        for (id, url) in todo {
          let Some((w, h, rgba)) = decode_image(&url) else { continue };
          let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h);
          let _ = slint::invoke_from_event_loop(move || {
            with_view(|v| v.image_ready(id, buf));
          });
        }
      });
    }
  }

  fn image_ready(&self, id: String, buf: SharedPixelBuffer<Rgba8Pixel>) {
    {
      let mut st = self.st.borrow_mut();
      if !st.items.iter().any(|i| i.id == id) {
        return;
      }
      st.images.insert(id, buf);
    }
    self.push();
  }

  fn paste(&self, i: usize) {
    let Some(id) = self.st.borrow().items.get(i).map(|it| it.id.clone()) else { return };
    spawn("clipboard-paste", move || {
      if let Err(e) = clipboard::paste_clipboard_item(id) {
        eprintln!("[clipboard] {e}");
        return;
      }
      // Hide the popup (the previous window gets the focus back), then Ctrl+V into it.
      let (tx, rx) = mpsc::channel::<()>();
      let sent = slint::invoke_from_event_loop(move || {
        popups::hide(PopupKind::Clipboard, false);
        let _ = tx.send(());
      });
      if sent.is_ok() && rx.recv_timeout(HIDE_WAIT).is_ok() {
        // The popup gives the focus back to the field now and checks again after
        // FOCUS_RECHECK (the app's own re-activation may move it): paste after that.
        std::thread::sleep(popups::FOCUS_RECHECK + FOCUS_SETTLE);
      }
      clipboard::send_paste_keys();
    });
  }

  fn delete(&self, i: usize) {
    let id = {
      let mut st = self.st.borrow_mut();
      if i >= st.items.len() {
        return;
      }
      let id = st.items.remove(i).id;
      let n = st.items.len();
      st.nav.set_count(n);
      id
    };
    self.push();
    spawn("clipboard-delete", move || {
      if let Err(e) = clipboard::delete_clipboard_item(id) {
        eprintln!("[clipboard] {e}");
        refresh();
      }
    });
  }

  fn clear(&self) {
    {
      let mut st = self.st.borrow_mut();
      st.items.clear();
      st.nav.set_count(0);
    }
    self.push();
    spawn("clipboard-clear", || {
      if let Err(e) = clipboard::clear_clipboard_history() {
        eprintln!("[clipboard] {e}");
        refresh();
      }
    });
  }

  fn open_settings(&self) {
    popups::hide(PopupKind::Clipboard, false);
    spawn("clipboard-settings", || {
      if let Err(e) = windows_list::launch("ms-settings:clipboard".into()) {
        eprintln!("[clipboard] {e}");
      }
    });
  }

  fn key(&self, code: i32) {
    let Some(key) = Key::from_code(code) else { return };
    let out = {
      let mut st = self.st.borrow_mut();
      if !st.enabled {
        // The list is not shown: only Esc applies.
        if key == Key::Escape { Out::Close } else { Out::None }
      } else {
        st.nav.press(key)
      }
    };
    match out {
      Out::Close => popups::hide(PopupKind::Clipboard, false),
      Out::Activate(i) => self.paste(i),
      Out::Delete(i) => self.delete(i),
      Out::Moved(_) => self.push_sel(),
      Out::None => {}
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

/// Reads the history on a worker and applies it.
fn refresh() {
  spawn("clipboard-read", || {
    let h = clipboard::get_clipboard_history();
    let _ = slint::invoke_from_event_loop(move || {
      with_view(|v| v.set_history(h));
    });
  });
}

pub fn install(win: &ClipboardWindow) {
  let rows = Rc::new(VecModel::<ClipRow>::default());
  win.set_rows(ModelRc::from(rows.clone()));
  let view = Rc::new(View {
    win: win.as_weak(),
    rows,
    st: RefCell::new(State {
      nav: Nav::new(1),
      enabled: true,
      items: Vec::new(),
      images: HashMap::new(),
      requested: HashSet::new(),
    }),
  });
  VIEW.with(|c| *c.borrow_mut() = Some(view));

  win.on_key(|c| {
    with_view(|v| v.key(c));
  });
  win.on_hovered(|i| {
    with_view(|v| v.hover(i.max(0) as usize));
  });
  win.on_paste(|i| {
    with_view(|v| v.paste(i.max(0) as usize));
  });
  win.on_delete(|i| {
    with_view(|v| v.delete(i.max(0) as usize));
  });
  win.on_clear_all(|| {
    with_view(|v| v.clear());
  });
  win.on_open_settings(|| {
    with_view(|v| v.open_settings());
  });
}

pub fn on_event(ev: &Event) {
  if let Event::ClipboardChanged(h) = ev {
    let h = h.clone();
    with_view(|v| v.set_history(h));
  }
}

pub fn prepare(_ctx: &OpenCtx) {
  set_shown(Menu::Clipboard, true);
  with_view(|v| {
    v.st.borrow_mut().nav.set_sel(0);
    v.push();
  });
}

pub fn after_show() {
  with_view(|v| {
    if let Some(win) = v.win.upgrade() {
      win.invoke_reset_scroll();
      win.invoke_focus_panel();
    }
  });
  refresh();
}

pub fn hidden() {
  set_shown(Menu::Clipboard, false);
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn relative_times() {
    assert_eq!(ago(1000, 1000), "agora");
    assert_eq!(ago(1000, 1000 - 29), "agora");
    assert_eq!(ago(1000, 1000 - 30), "1 min");
    assert_eq!(ago(10_000, 10_000 - 59 * 60), "59 min");
    assert_eq!(ago(10_000, 10_000 - 3600), "1 h");
    assert_eq!(ago(100_000, 100_000 - 23 * 3600), "23 h");
    assert_eq!(ago(1_000_000, 1_000_000 - 36 * 3600), "2 d");
    // A clock a little behind the item's: never negative.
    assert_eq!(ago(1000, 2000), "agora");
  }

  #[test]
  fn images_shrink_to_fit_but_never_grow() {
    assert_eq!(fit(100, 50, 324.0, 110.0), (100.0, 50.0));
    assert_eq!(fit(400, 400, 324.0, 110.0), (110.0, 110.0));
    assert_eq!(fit(1000, 100, 324.0, 110.0), (324.0, 32.0));
    assert_eq!(fit(0, 10, 324.0, 110.0), (0.0, 0.0));
  }

  #[test]
  fn previews_are_bounded() {
    assert_eq!(preview("a\nb"), "a\nb");
    let many: String = (0..50).map(|i| format!("line {i}\n")).collect();
    assert_eq!(preview(&many).lines().count(), TEXT_MAX_LINES);
    let long = "x".repeat(5000);
    assert_eq!(preview(&long).chars().count(), TEXT_MAX_CHARS);
    assert_eq!(preview("ação"), "ação");
  }
}
