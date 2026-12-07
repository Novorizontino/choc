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
//! Like the Windows Win+V panel, the popup never takes the foreground (`Hooks::no_activate`, see
//! popups.rs): the field the user is typing in keeps its focus, caret and selection. Clicks reach
//! the popup without activating it. Keys don't: while it is open, Choc's keyboard hook asks
//! `key_filter`, which claims Up, Down, Home, End, Enter, Esc and Delete (posted to the UI thread
//! as the same codes `MenuKeys` sends) and closes the popup on any other key press, letting that
//! key reach the field (typing goes on where it was). Modifiers, lock and media keys do nothing.
//!
//! A paste: put the item on the system clipboard (worker), hide the popup (UI thread), send
//! Ctrl+V (worker). The field never lost the focus, so nothing has to be given back first.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use choc_core::Event;
use choc_core::clipboard::{self, ClipboardHistory, ClipboardItem};
use choc_core::host::Menu;
use choc_core::windows_list;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use windows::Win32::UI::Input::KeyboardAndMouse::{
  GetAsyncKeyState, VIRTUAL_KEY, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LAUNCH_APP2,
  VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NUMLOCK, VK_RCONTROL, VK_RETURN, VK_RMENU, VK_RSHIFT, VK_RWIN,
  VK_SCROLL, VK_SHIFT, VK_UP, VK_VOLUME_MUTE,
};

use super::{
  KEY_DELETE, KEY_DOWN, KEY_END, KEY_ENTER, KEY_ESCAPE, KEY_HOME, KEY_UP, Key, Nav, Out, set_shown, spawn,
};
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

/// What a key press does while the popup is open (the keyboard hook asks, see `key_filter`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookKey {
  /// A menu key: swallowed, sent to the menu as this `MenuKeys` code.
  Menu(i32),
  /// Typing: the popup closes and the key goes on to the field.
  Close,
  /// Modifiers, lock and media keys: passed through, the popup stays.
  Ignore,
}

fn is(vk: u32, k: VIRTUAL_KEY) -> bool {
  vk == k.0 as u32
}

/// The decision for a key-down `vk`; `ctrl_or_alt`: Ctrl or Alt is held (a shortcut for the app,
/// not a menu key).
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
  let menu = [
    (VK_UP, KEY_UP),
    (VK_DOWN, KEY_DOWN),
    (VK_HOME, KEY_HOME),
    (VK_END, KEY_END),
    (VK_RETURN, KEY_ENTER),
    (VK_ESCAPE, KEY_ESCAPE),
    (VK_DELETE, KEY_DELETE),
  ];
  match menu.iter().find(|(k, _)| is(vk, *k)) {
    Some((_, code)) => HookKey::Menu(*code),
    None => HookKey::Close,
  }
}

/// The popup is open: `key_filter` routes the keys (set in `after_show`, cleared in `hidden`,
/// or by the filter itself when a key closes it).
static KEYS_ON: AtomicBool = AtomicBool::new(false);

/// `keyhook::KeyFilter`, inside the keyboard hook's callback: an atomic, a state read, a post.
pub fn key_filter(vk: u32, repeat: bool) -> bool {
  if !KEYS_ON.load(Ordering::SeqCst) {
    return false;
  }
  let held = |k: VIRTUAL_KEY| unsafe { GetAsyncKeyState(k.0 as i32) } as u16 & 0x8000 != 0;
  match hook_key(vk, held(VK_CONTROL) || held(VK_MENU)) {
    HookKey::Menu(code) => {
      if code == KEY_ESCAPE {
        KEYS_ON.store(false, Ordering::SeqCst);
      }
      let _ = slint::invoke_from_event_loop(move || {
        with_view(|v| v.key(code));
      });
      true
    }
    // Not for the repeat of a key swallowed before (the V of Win+V): that is not typing.
    HookKey::Close if !repeat => {
      // Off now: the next keys must reach the field even before the UI thread hides it.
      KEYS_ON.store(false, Ordering::SeqCst);
      let _ = slint::invoke_from_event_loop(|| popups::hide(PopupKind::Clipboard, false));
      false
    }
    HookKey::Close | HookKey::Ignore => false,
  }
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
        log::warn!("[clipboard] {e}");
        return;
      }
      // Hide the popup, then Ctrl+V into the field, which kept the focus all along.
      let (tx, rx) = mpsc::channel::<()>();
      let sent = slint::invoke_from_event_loop(move || {
        popups::hide(PopupKind::Clipboard, false);
        let _ = tx.send(());
      });
      if sent.is_ok() {
        let _ = rx.recv_timeout(HIDE_WAIT);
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
        log::warn!("[clipboard] {e}");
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
        log::warn!("[clipboard] {e}");
        refresh();
      }
    });
  }

  fn open_settings(&self) {
    popups::hide(PopupKind::Clipboard, false);
    spawn("clipboard-settings", || {
      if let Err(e) = windows_list::launch("ms-settings:clipboard".into()) {
        log::warn!("[clipboard] {e}");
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
    }
  });
  KEYS_ON.store(true, Ordering::SeqCst);
  refresh();
}

pub fn hidden() {
  KEYS_ON.store(false, Ordering::SeqCst);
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
  fn menu_keys_are_claimed() {
    assert_eq!(hook_key(VK_UP.0 as u32, false), HookKey::Menu(KEY_UP));
    assert_eq!(hook_key(VK_DOWN.0 as u32, false), HookKey::Menu(KEY_DOWN));
    assert_eq!(hook_key(VK_HOME.0 as u32, false), HookKey::Menu(KEY_HOME));
    assert_eq!(hook_key(VK_END.0 as u32, false), HookKey::Menu(KEY_END));
    assert_eq!(hook_key(VK_RETURN.0 as u32, false), HookKey::Menu(KEY_ENTER));
    assert_eq!(hook_key(VK_ESCAPE.0 as u32, false), HookKey::Menu(KEY_ESCAPE));
    assert_eq!(hook_key(VK_DELETE.0 as u32, false), HookKey::Menu(KEY_DELETE));
  }

  #[test]
  fn typing_closes_and_modifiers_do_nothing() {
    assert_eq!(hook_key(b'A' as u32, false), HookKey::Close);
    assert_eq!(hook_key(b' ' as u32, false), HookKey::Close);
    assert_eq!(hook_key(0x25, false), HookKey::Close); // Left
    assert_eq!(hook_key(0x09, false), HookKey::Close); // Tab
    assert_eq!(hook_key(VK_LSHIFT.0 as u32, false), HookKey::Ignore);
    assert_eq!(hook_key(VK_RCONTROL.0 as u32, true), HookKey::Ignore);
    assert_eq!(hook_key(VK_CAPITAL.0 as u32, false), HookKey::Ignore);
    assert_eq!(hook_key(VK_VOLUME_MUTE.0 as u32, false), HookKey::Ignore);
  }

  #[test]
  fn shortcuts_with_ctrl_or_alt_go_to_the_app() {
    assert_eq!(hook_key(VK_DOWN.0 as u32, true), HookKey::Close);
    assert_eq!(hook_key(VK_RETURN.0 as u32, true), HookKey::Close);
    assert_eq!(hook_key(b'V' as u32, true), HookKey::Close);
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
