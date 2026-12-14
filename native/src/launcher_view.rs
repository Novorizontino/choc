//! Launcher UI wiring (port of src/launcher/LauncherView.tsx): the models behind
//! `ui/launcher/launcher.slint`, ranking on every keystroke, keyboard navigation, file search off
//! the UI thread and activation. The logic (ranking, catalog, history, actions) is in
//! `crate::launcher`; the window show/hide/focus-loss lives in main.rs. Everything here runs on
//! the UI thread; workers only post closures with `slint::invoke_from_event_loop`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use choc_core::launcher::{self as core_launcher, FileItem, LaunchItem};
use choc_core::pinned::{self, PinnedApp};
use choc_core::settings;
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::icon_cache::{self, IconPixels, Lru};
use crate::launcher::{
  Action, ActionId, Candidate, History, Outcome, POWER_ACTIONS, PowerEntry, Source, SystemAction, app_candidate,
  catalog_candidates, file_action, file_candidate, letter_of, most_used, now_ms, rank_all, restart_entries, run,
  short_path, shutdown_entries, system_actions, system_items, web_url,
};
use crate::menus::{Key, Nav, Out};
use crate::{CtxItem, LRow, LauncherWindow};

/// Height of the scrolling list (window 460 - search field 58 - footer 44).
const LIST_H: f32 = 358.0;
const PAD_TOP: f32 = 6.0;
const PAD_BOTTOM: f32 = 10.0;
const TITLE_H: f32 = 30.0;
const LETTER_H: f32 = 26.0;
const ROW_H: f32 = 42.0;
const BEST_H: f32 = 52.0;
const TILE_H: f32 = 73.0;
const TILE_ROW_H: f32 = 77.0;
const TILE_COLS: usize = 6;
/// Matches the CSS `scroll-padding: 40px 0`.
const SCROLL_PAD: f32 = 40.0;
const FILE_DEBOUNCE: Duration = Duration::from_millis(200);
const ICON_CACHE_CAP: usize = 400;
/// Rows rendered beyond each edge of the viewport (the model is virtualized).
const RENDER_MARGIN: f32 = 360.0;
/// The window is rebuilt once the viewport comes closer than this to its edge.
const RENDER_SLACK: f32 = 120.0;
/// Logical size of the biggest icon (tiles).
const ICON_LOGICAL: f32 = 34.0;

/// The footer's power menu, top to bottom: lock, sign out, sleep, restart, shut down. While
/// Windows has updates waiting for a reboot (`updates`), restart and shut down come with and
/// without them.
fn power_menu_items(updates: bool) -> Vec<PowerEntry> {
  let label = |id: ActionId| POWER_ACTIONS.iter().find(|a| a.id == id).map_or("", |a| a.label);
  let mut v: Vec<PowerEntry> = [(ActionId::Lock, "lock"), (ActionId::Signout, "user"), (ActionId::Sleep, "clock")]
    .into_iter()
    .map(|(id, glyph)| (id, label(id), glyph))
    .collect();
  v.extend(restart_entries(updates));
  v.extend(shutdown_entries(updates));
  v
}

fn ctx_items(items: &[PowerEntry]) -> ModelRc<CtxItem> {
  let rows: Vec<CtxItem> =
    items.iter().map(|&(_, label, glyph)| CtxItem { label: label.into(), glyph: glyph.into(), ..Default::default() }).collect();
  ModelRc::new(VecModel::from(rows))
}

/// What a selectable row does and how it looks.
#[derive(Clone)]
struct Entry {
  label: String,
  sub: String,
  badge: String,
  /// Vector glyph (system items, actions, web row); empty when the image is used.
  glyph: &'static str,
  /// Shown until the image is loaded (files).
  fallback_glyph: &'static str,
  icon_key: Option<String>,
  /// Key in the usage history; the web row has none and is not recorded.
  usage_id: Option<String>,
  action: Action,
  /// Path of a file entry (Ctrl+Enter reveals it).
  file: Option<String>,
}

impl Entry {
  fn new(label: impl Into<String>, action: Action) -> Self {
    Entry {
      label: label.into(),
      sub: String::new(),
      badge: String::new(),
      glyph: "",
      fallback_glyph: "",
      icon_key: None,
      usage_id: None,
      action,
      file: None,
    }
  }
}

#[derive(Clone, Copy, PartialEq)]
enum Layout {
  Plain,
  Best,
  Tiles,
  Letters,
}

struct Section {
  title: &'static str,
  layout: Layout,
  entries: Vec<Entry>,
}

struct State {
  mode: &'static str,
  query: String,
  sel: usize,
  power_open: bool,
  /// The power menu's entries, rebuilt each time it opens (`power_menu_items`).
  power_items: Vec<PowerEntry>,
  /// Keyboard selection of the power menu; `power_active`: a row is highlighted.
  power_nav: Nav,
  power_active: bool,
  apps: Vec<LaunchItem>,
  pinned: Vec<PinnedApp>,
  files: Vec<FileItem>,
  history: History,
  /// apps, then the catalog (system items, actions), then `files` (from `base_len`).
  pool: Vec<Candidate>,
  base_len: usize,
  data_sig: u64,
  // The list as shown:
  entries: Vec<Entry>,
  /// (y, height) of each entry.
  geom: Vec<(f32, f32)>,
  /// Leading tile entries (arrow left/right move only inside them).
  tile_count: usize,
  /// Icon key of each model row.
  row_keys: Vec<Option<String>>,
  content_h: f32,
  /// Signature of the browse list currently in the model (skips rebuilding 300+ rows on show).
  browse_sig: Option<u64>,
  /// Every row of the list; the model holds only the slice `win.0..win.1` around the viewport.
  all_rows: Vec<LRow>,
  win: (usize, usize),
}

struct View {
  win: Weak<LauncherWindow>,
  model: Rc<VecModel<LRow>>,
  st: RefCell<State>,
  icons: RefCell<Lru<Image>>,
  pending: RefCell<HashSet<String>>,
  failed: RefCell<HashSet<String>>,
  icon_tx: Sender<(String, u32)>,
  icon_px: Cell<u32>,
  open: Cell<bool>,
  file_timer: Timer,
  /// Bumped on every query change and on show/hide: file results of an older one are stale.
  file_gen: Cell<u64>,
}

thread_local! {
  static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}

fn with_view<R>(f: impl FnOnce(&View) -> R) -> Option<R> {
  let v = VIEW.with(|c| c.borrow().clone())?;
  Some(f(&v))
}

fn hash_of(h: impl Hash) -> u64 {
  let mut s = std::collections::hash_map::DefaultHasher::new();
  h.hash(&mut s);
  s.finish()
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
  if let Err(e) = std::thread::Builder::new().name(format!("choc-{name}")).spawn(f) {
    log::warn!("[launcher] could not start {name}: {e}");
  }
}

// --- Entries -------------------------------------------------------------------------------------

fn app_entry(a: &LaunchItem) -> Entry {
  let mut e = Entry::new(a.name.clone(), Action::Launch(a.target.clone()));
  e.icon_key = Some(a.icon_key.clone());
  e.usage_id = Some(format!("app:{}", a.id));
  e
}

fn pinned_entry(p: &PinnedApp, apps: &[LaunchItem]) -> Entry {
  let mut e = Entry::new(p.name.clone(), Action::Launch(p.target.clone()));
  e.icon_key = Some(p.icon_key.clone());
  e.usage_id = Some(match apps.iter().find(|a| a.target == p.target) {
    Some(a) => format!("app:{}", a.id),
    None => format!("pin:{}", p.id),
  });
  e
}

fn system_entry(it: &crate::launcher::SystemItem) -> Entry {
  let mut e = Entry::new(it.name, Action::Sys(it.action.clone()));
  e.glyph = it.glyph;
  e.usage_id = Some(format!("sys:{}", it.id));
  if it.admin {
    e.badge = "Admin".into();
  }
  e
}

fn action_entry(a: &SystemAction) -> Entry {
  let mut e = Entry::new(a.label, Action::Act(a.id));
  e.glyph = if matches!(a.id, ActionId::Settings | ActionId::WinSettings) { "gear" } else { "power" };
  e.usage_id = Some(format!("act:{}", a.id.key()));
  e
}

fn file_entry(f: &FileItem) -> Entry {
  let mut e = Entry::new(f.name.clone(), file_action(&f.path, false));
  e.sub = short_path(&f.path);
  e.icon_key = Some(f.icon_key.clone());
  e.fallback_glyph = if f.is_dir { "folder" } else { "file" };
  e.usage_id = Some(format!("file:{}", f.path));
  e.file = Some(f.path.clone());
  e
}

fn web_entry(q: &str) -> Entry {
  let engine = settings::current().web_search;
  let mut e = Entry::new(format!("Pesquisar na web: {q}"), Action::Launch(web_url(&engine, q)));
  e.glyph = "globe";
  e
}

/// Sections for the current query (browse view when it is empty).
fn sections(st: &State) -> Vec<Section> {
  let q = st.query.trim();
  if q.is_empty() {
    let ids: Vec<String> = st.apps.iter().map(|a| format!("app:{}", a.id)).collect();
    let by_id: HashMap<&str, &LaunchItem> =
      st.apps.iter().zip(&ids).map(|(a, id)| (id.as_str(), a)).collect();
    let top: Vec<Entry> = most_used(&ids, &st.history, now_ms(), 6)
      .iter()
      .filter_map(|id| by_id.get(id.as_str()).map(|a| app_entry(a)))
      .collect();
    let pins: Vec<Entry> = st.pinned.iter().map(|p| pinned_entry(p, &st.apps)).collect();
    let all: Vec<Entry> = st.apps.iter().map(app_entry).collect();
    return [
      Section { title: "Mais usados", layout: Layout::Tiles, entries: top },
      Section { title: "Fixados", layout: Layout::Tiles, entries: pins },
      Section { title: "Todos os apps", layout: Layout::Letters, entries: all },
    ]
    .into_iter()
    .filter(|s| !s.entries.is_empty())
    .collect();
  }

  let ranked = rank_all(&st.pool, q, &st.history, now_ms(), None);
  let n_apps = st.apps.len();
  let n_sys = system_items().len();
  let acts = system_actions();
  let entry_at = |i: usize| -> Entry {
    if i < n_apps {
      app_entry(&st.apps[i])
    } else if i < n_apps + n_sys {
      system_entry(&system_items()[i - n_apps])
    } else if i < st.base_len {
      action_entry(&acts[i - n_apps - n_sys])
    } else {
      file_entry(&st.files[i - st.base_len])
    }
  };
  let mut out = Vec::new();
  if let Some(best) = ranked.first() {
    out.push(Section { title: "Melhor resultado", layout: Layout::Best, entries: vec![entry_at(best.index)] });
  }
  // The rest grouped by source in order of first appearance (so groups are ordered by best score).
  let mut groups: Vec<(Source, Vec<Entry>)> = Vec::new();
  for r in ranked.iter().skip(1) {
    let src = st.pool[r.index].source;
    let pos = match groups.iter().position(|(s, _)| *s == src) {
      Some(p) => p,
      None => {
        groups.push((src, Vec::new()));
        groups.len() - 1
      }
    };
    if groups[pos].1.len() < src.cap() {
      groups[pos].1.push(entry_at(r.index));
    }
  }
  for (src, entries) in groups {
    out.push(Section { title: src.title(), layout: Layout::Plain, entries });
  }
  out.push(Section { title: "Web", layout: Layout::Plain, entries: vec![web_entry(q)] });
  out
}

/// Positions every section: the model rows (without images) and the selectable entries.
struct Laid {
  rows: Vec<LRow>,
  keys: Vec<Option<String>>,
  entries: Vec<Entry>,
  geom: Vec<(f32, f32)>,
  tile_count: usize,
  content_h: f32,
}

fn lay_out(sections: Vec<Section>) -> Laid {
  let mut l = Laid { rows: Vec::new(), keys: Vec::new(), entries: Vec::new(), geom: Vec::new(), tile_count: 0, content_h: 0.0 };
  let mut y = PAD_TOP;
  let mut leading_tiles = true;
  for s in sections {
    let plain = |kind: i32, y: f32, h: f32, label: &str| LRow {
      kind,
      index: -1,
      col: 0,
      y: y as _,
      h: h as _,
      label: label.into(),
      sub: Default::default(),
      badge: Default::default(),
      glyph: Default::default(),
      icon: Image::default(),
      has_icon: false,
      fade: false,
    };
    l.rows.push(plain(0, y, TITLE_H, &s.title.to_uppercase()));
    l.keys.push(None);
    y += TITLE_H;
    if s.layout == Layout::Tiles && leading_tiles {
      l.tile_count += s.entries.len();
    } else {
      leading_tiles = false;
    }
    let mut last_letter: Option<char> = None;
    let n = s.entries.len();
    for (i, e) in s.entries.into_iter().enumerate() {
      let index = l.entries.len() as i32;
      let (kind, h, col) = match s.layout {
        Layout::Tiles => (4, TILE_H, (i % TILE_COLS) as i32),
        Layout::Best => (3, BEST_H, 0),
        _ => (2, ROW_H, 0),
      };
      if s.layout == Layout::Letters {
        let letter = letter_of(&e.label);
        if last_letter != Some(letter) {
          l.rows.push(plain(1, y, LETTER_H, &letter.to_string()));
          l.keys.push(None);
          y += LETTER_H;
          last_letter = Some(letter);
        }
      }
      let mut row = plain(kind, y, h, &e.label);
      row.index = index;
      row.col = col;
      row.sub = e.sub.as_str().into();
      row.badge = e.badge.as_str().into();
      row.glyph = e.glyph.into();
      l.rows.push(row);
      l.keys.push(e.icon_key.clone());
      l.geom.push((y, h));
      l.entries.push(e);
      if s.layout == Layout::Tiles {
        if i % TILE_COLS == TILE_COLS - 1 || i == n - 1 {
          y += TILE_ROW_H;
        }
      } else {
        y += h;
      }
    }
  }
  l.content_h = y + PAD_BOTTOM;
  l
}

// --- View ----------------------------------------------------------------------------------------

impl View {
  fn win(&self) -> Option<LauncherWindow> {
    self.win.upgrade()
  }

  /// Fresh state for a new show (everything the doc comment of launcher/mod.rs lists).
  fn prepare(&self, mode: &str) {
    let Some(win) = self.win() else { return };
    let px = ((ICON_LOGICAL * win.window().scale_factor()).ceil() as u32).clamp(24, 96);
    if self.icon_px.replace(px) != px {
      self.icons.borrow_mut().clear();
      self.failed.borrow_mut().clear();
    }
    let mode: &'static str = if mode == "search" { "search" } else { "apps" };
    {
      let mut st = self.st.borrow_mut();
      st.mode = mode;
      st.query.clear();
      st.files.clear();
      st.sel = 0;
      st.power_open = false;
      st.power_active = false;
      st.history = History::load();
      let base = st.base_len;
      st.pool.truncate(base);
    }
    self.open.set(true);
    self.file_gen.set(self.file_gen.get() + 1);
    self.file_timer.stop();
    win.set_query("".into());
    win.set_power_open(false);
    win.set_power_sel(-1);
    win.set_placeholder(
      if mode == "search" { "Pesquisar apps, arquivos e web" } else { "Digite para pesquisar ou escolha um app" }.into(),
    );
    self.apply(true);
  }

  fn hidden(&self) {
    self.open.set(false);
    self.file_gen.set(self.file_gen.get() + 1);
    self.file_timer.stop();
  }

  /// Rebuilds the model from the state. `top` scrolls to the top, otherwise the selected row is
  /// kept in view.
  fn apply(&self, top: bool) {
    let Some(win) = self.win() else { return };
    let laid = {
      let st = self.st.borrow();
      lay_out(sections(&st))
    };
    let browse = self.st.borrow().query.trim().is_empty();
    let sig = hash_of(laid.rows.iter().map(|r| (r.kind, r.index, r.y as i32, r.label.to_string())).collect::<Vec<_>>());
    let unchanged = browse && self.st.borrow().browse_sig == Some(sig) && self.st.borrow().all_rows.len() == laid.rows.len();
    if !unchanged {
      // While searching, only the rows that were not in the list fade in (React keeps the others).
      let seen: HashSet<(i32, SharedString)> =
        if browse { HashSet::new() } else { self.st.borrow().all_rows.iter().map(|r| (r.kind, r.label.clone())).collect() };
      let rows: Vec<LRow> = laid
        .rows
        .into_iter()
        .zip(&laid.keys)
        .map(|(mut row, key)| {
          if let Some(k) = key {
            match self.icon(k) {
              Some(img) => {
                row.icon = img;
                row.has_icon = true;
              }
              None => {
                if row.glyph.is_empty() {
                  row.glyph = laid.entries.get(row.index.max(0) as usize).map_or("", |e| e.fallback_glyph).into();
                }
              }
            }
          }
          row.fade = !browse && !seen.contains(&(row.kind, row.label.clone()));
          row
        })
        .collect();
      let mut st = self.st.borrow_mut();
      st.all_rows = rows;
      st.win = (usize::MAX, usize::MAX);
    }
    let cur = {
      let mut st = self.st.borrow_mut();
      st.browse_sig = if browse { Some(sig) } else { None };
      st.entries = laid.entries;
      st.geom = laid.geom;
      st.tile_count = laid.tile_count;
      st.row_keys = laid.keys;
      st.content_h = laid.content_h;
      st.sel = st.sel.min(st.entries.len().saturating_sub(1));
      st.sel
    };
    win.set_content_h(self.st.borrow().content_h as _);
    win.set_selected(cur as i32);
    if top {
      win.set_scroll_y(0.0 as _);
    } else {
      self.scroll_to_selected(&win);
    }
    self.sync_window(&win);
  }

  /// Keeps the model to the rows near the viewport (the list can hold hundreds of rows, and
  /// each one is a live item tree). Rebuilt only when the viewport nears the slice's edge.
  fn sync_window(&self, win: &LauncherWindow) {
    let scroll = -win.get_scroll_y();
    let mut st = self.st.borrow_mut();
    let rows = &st.all_rows;
    let (s, e) = st.win;
    if s != usize::MAX && e <= rows.len() && (e > s || rows.is_empty()) {
      let covers_top = s == 0 || rows[s].y <= scroll - RENDER_SLACK;
      let covers_bottom = e == rows.len() || rows[e - 1].y + rows[e - 1].h >= scroll + LIST_H + RENDER_SLACK;
      if covers_top && covers_bottom {
        return;
      }
    }
    let (s, e) = visible_range(rows, scroll - RENDER_MARGIN, scroll + LIST_H + RENDER_MARGIN);
    let slice: Vec<LRow> = rows[s..e].to_vec();
    // A row fades in once; scrolling back to it later must not replay the fade.
    for r in &mut st.all_rows[s..e] {
      r.fade = false;
    }
    st.win = (s, e);
    drop(st);
    self.model.set_vec(slice);
  }

  /// Like `scrollIntoView({block: 'nearest'})` with the CSS scroll padding.
  fn scroll_to_selected(&self, win: &LauncherWindow) {
    let st = self.st.borrow();
    let max = (st.content_h - LIST_H).max(0.0);
    let mut scroll = (-win.get_scroll_y()).clamp(0.0, max);
    if let Some(&(y, h)) = st.geom.get(st.sel) {
      if y < scroll + SCROLL_PAD {
        scroll = y - SCROLL_PAD;
      } else if y + h > scroll + LIST_H - SCROLL_PAD {
        scroll = y + h - LIST_H + SCROLL_PAD;
      }
    }
    win.set_scroll_y((-scroll.clamp(0.0, max)) as _);
  }

  fn select(&self, i: usize) {
    self.st.borrow_mut().sel = i;
    if let Some(win) = self.win() {
      win.set_selected(i as i32);
      self.scroll_to_selected(&win);
      self.sync_window(&win);
    }
  }

  /// Hover highlights a row without scrolling: scrolling under a still pointer would hover the
  /// next row and walk the list on its own.
  fn hover(&self, i: usize) {
    self.st.borrow_mut().sel = i;
    if let Some(win) = self.win() {
      win.set_selected(i as i32);
    }
  }

  // --- icons ---

  fn icon(&self, key: &str) -> Option<Image> {
    if let Some(img) = self.icons.borrow_mut().get(key) {
      return Some(img.clone());
    }
    if !self.failed.borrow().contains(key) && self.pending.borrow_mut().insert(key.to_string()) {
      let _ = self.icon_tx.send((key.to_string(), self.icon_px.get()));
    }
    None
  }

  fn icon_loaded(&self, key: String, px: u32, loaded: Option<IconPixels>) {
    self.pending.borrow_mut().remove(&key);
    match loaded {
      Some(p) if px == self.icon_px.get() && p.size == px && p.rgba.len() == (px * px * 4) as usize => {
        let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&p.rgba, px, px);
        let img = Image::from_rgba8(buf);
        self.icons.borrow_mut().insert(key.clone(), img.clone());
        let hits: Vec<usize> = {
          let st = self.st.borrow();
          st.row_keys.iter().enumerate().filter(|(_, k)| k.as_deref() == Some(key.as_str())).map(|(i, _)| i).collect()
        };
        let (s, e) = self.st.borrow().win;
        for i in hits {
          let row = {
            let mut st = self.st.borrow_mut();
            let Some(row) = st.all_rows.get_mut(i) else { continue };
            row.icon = img.clone();
            row.has_icon = true;
            row.glyph = Default::default();
            row.clone()
          };
          if i >= s && i < e {
            self.model.set_row_data(i - s, row);
          }
        }
      }
      Some(_) => {} // requested before a scale change: stale
      None => {
        self.failed.borrow_mut().insert(key);
      }
    }
  }

  // --- data ---

  fn data_loaded(&self, apps: Vec<LaunchItem>, pinned: Vec<PinnedApp>) {
    let sig = hash_of((
      apps.iter().map(|a| (&a.id, &a.target, &a.name)).collect::<Vec<_>>(),
      pinned.iter().map(|p| (&p.id, &p.target, &p.name)).collect::<Vec<_>>(),
    ));
    {
      let mut st = self.st.borrow_mut();
      if st.data_sig == sig {
        return;
      }
      st.data_sig = sig;
      st.pool = apps.iter().map(app_candidate).chain(catalog_candidates()).collect();
      st.base_len = st.pool.len();
      let files: Vec<Candidate> = st.files.iter().map(file_candidate).collect();
      st.pool.extend(files);
      st.apps = apps;
      st.pinned = pinned;
    }
    if self.open.get() {
      self.apply(false);
    }
  }

  fn files_loaded(&self, gen_: u64, files: Vec<FileItem>) {
    if gen_ != self.file_gen.get() || !self.open.get() {
      return;
    }
    {
      let mut st = self.st.borrow_mut();
      let cands: Vec<Candidate> = files.iter().map(file_candidate).collect();
      let base = st.base_len;
      st.pool.truncate(base);
      st.pool.extend(cands);
      st.files = files;
    }
    self.apply(false);
  }

  fn query_changed(&self, text: &str) {
    self.set_power(false);
    let q = text.trim().to_string();
    {
      let mut st = self.st.borrow_mut();
      st.query = text.to_string();
      st.sel = 0;
    }
    self.file_gen.set(self.file_gen.get() + 1);
    if q.is_empty() {
      self.file_timer.stop();
    } else {
      let gen_ = self.file_gen.get();
      self.file_timer.start(TimerMode::SingleShot, FILE_DEBOUNCE, move || {
        let q = q.clone();
        spawn("files", move || {
          let files = core_launcher::search_files(q, 8);
          let _ = slint::invoke_from_event_loop(move || {
            with_view(|v| v.files_loaded(gen_, files));
          });
        });
      });
    }
    self.apply(true);
  }

  // --- keyboard and actions ---

  /// Key codes: 1 up, 2 down, 3 left, 4 right, 5 enter, 6 escape. True when handled.
  fn key(&self, code: i32, ctrl: bool) -> bool {
    if self.st.borrow().power_open {
      self.power_key(code);
      return true;
    }
    let (n, cur, tiles) = {
      let st = self.st.borrow();
      (st.entries.len(), st.sel, st.tile_count)
    };
    match code {
      1 | 2 => {
        if n > 0 {
          self.select(if code == 2 { (cur + 1) % n } else { (cur + n - 1) % n });
        }
        true
      }
      3 | 4 => {
        if cur < tiles {
          self.select(if code == 4 { (cur + 1) % tiles } else { (cur + tiles - 1) % tiles });
          true
        } else {
          false
        }
      }
      5 => {
        self.activate(cur, ctrl);
        true
      }
      6 => {
        self.escape();
        true
      }
      _ => false,
    }
  }

  fn escape(&self) {
    let (power, query) = {
      let st = self.st.borrow();
      (st.power_open, !st.query.is_empty())
    };
    if power {
      self.set_power(false);
    } else if query {
      {
        let mut st = self.st.borrow_mut();
        st.query.clear();
        st.sel = 0;
      }
      self.file_gen.set(self.file_gen.get() + 1);
      self.file_timer.stop();
      if let Some(win) = self.win() {
        win.set_query("".into());
      }
      self.apply(true);
    } else {
      crate::popups::hide_all(false);
    }
  }

  /// Records the launch, runs the action on a worker and hides the launcher.
  fn activate(&self, idx: usize, ctrl: bool) {
    // Ctrl on an app: show its program in Explorer (resolved here, it is quick). A Store app
    // has no file: nothing happens, rather than opening the app the user did not ask for.
    let app_target = {
      let st = self.st.borrow();
      st.entries.get(idx).and_then(|e| match (&e.action, &e.usage_id) {
        (Action::Launch(t), Some(id)) if ctrl && e.file.is_none() && (id.starts_with("app:") || id.starts_with("pin:")) => {
          Some(t.clone())
        }
        _ => None,
      })
    };
    let reveal_app = match app_target {
      Some(t) => match choc_core::launcher::file_location(&t) {
        Some(p) => Some(file_action(&p, true)),
        None => {
          self.select(idx);
          return;
        }
      },
      None => None,
    };
    let (action, history) = {
      let mut st = self.st.borrow_mut();
      let Some(e) = st.entries.get(idx).cloned() else { return };
      st.sel = idx;
      let action = match (&e.file, ctrl, reveal_app) {
        (_, _, Some(a)) => a,
        (Some(p), true, None) => file_action(p, true),
        _ => e.action.clone(),
      };
      let mut history = None;
      if let Some(id) = &e.usage_id {
        let q = st.query.trim().to_string();
        st.history.record_at(id, &q, now_ms());
        history = Some(st.history.clone());
      }
      (action, history)
    };
    // Hide first: the give-back of the foreground must happen before the new app's window shows.
    crate::popups::hide_all(false);
    run_async(action, history);
  }

  /// Opens or closes the power menu (nothing highlighted until a key or the pointer picks a row).
  fn set_power(&self, open: bool) {
    {
      let mut st = self.st.borrow_mut();
      if st.power_open == open {
        return;
      }
      st.power_open = open;
      st.power_active = false;
      if open {
        // Two registry reads: cheap enough on the UI thread, and fresh each time it opens.
        st.power_items = power_menu_items(choc_core::launcher::updates_pending());
      }
      let n = st.power_items.len();
      st.power_nav.set_count(n);
      st.power_nav.set_sel(0);
    }
    if let Some(win) = self.win() {
      if open {
        win.set_power_items(ctx_items(&self.st.borrow().power_items));
      }
      win.set_power_sel(-1);
      win.set_power_open(open);
    }
  }

  fn push_power_sel(&self) {
    let sel = {
      let st = self.st.borrow();
      if st.power_active { st.power_nav.sel() as i32 } else { -1 }
    };
    if let Some(win) = self.win() {
      win.set_power_sel(sel);
    }
  }

  /// Launcher key codes (1 up, 2 down, 5 enter, 6 escape) while the power menu is open.
  fn power_key(&self, code: i32) {
    let key = match code {
      1 => Key::Up,
      2 => Key::Down,
      5 => Key::Enter,
      6 => Key::Escape,
      _ => return,
    };
    let out = {
      let mut st = self.st.borrow_mut();
      let st = &mut *st;
      crate::context_menu::press(&mut st.power_nav, &mut st.power_active, key)
    };
    match out {
      Out::Moved(_) => self.push_power_sel(),
      Out::Activate(i) => self.power_chosen(i),
      Out::Close => self.set_power(false),
      Out::None | Out::Delete(_) => {}
    }
  }

  fn power_hovered(&self, i: usize) {
    {
      let mut st = self.st.borrow_mut();
      st.power_nav.set_sel(i);
      st.power_active = true;
    }
    self.push_power_sel();
  }

  /// Runs the power menu's entry `i` (`power_items` order) and hides the launcher.
  fn power_chosen(&self, i: usize) {
    let Some(id) = self.st.borrow().power_items.get(i).map(|&(id, _, _)| id) else { return };
    self.set_power(false);
    crate::popups::hide_all(false);
    run_async(Action::Act(id), None);
  }
}

/// Runs an action off the UI thread (ShellExecute, COM). `history` is saved first.
fn run_async(action: Action, history: Option<History>) {
  spawn("launch", move || {
    if let Some(h) = history {
      h.save();
    }
    match run(&action) {
      Ok(Outcome::Done) => {}
      Ok(Outcome::OpenChocSettings) => {
        let _ = slint::invoke_from_event_loop(crate::settings_view::open);
      }
      Err(e) => log::warn!("[launcher] {action:?} failed: {e}"),
    }
  });
}

/// The rows (sorted by `y`) that overlap `lo..hi`, as an index range.
fn visible_range(rows: &[LRow], lo: f32, hi: f32) -> (usize, usize) {
  let s = rows.partition_point(|r| r.y + r.h < lo);
  let e = rows.partition_point(|r| r.y <= hi).max(s);
  (s, e)
}

// --- Public API (UI thread) ------------------------------------------------------------------------

/// Wires the window's callbacks and starts loading apps. Call once at startup.
pub fn install(win: &LauncherWindow) {
  let model = Rc::new(VecModel::<LRow>::default());
  win.set_rows(ModelRc::from(model.clone()));

  // Icon worker: Shell icon extraction is slow, so it runs on one background thread.
  let (icon_tx, icon_rx) = channel::<(String, u32)>();
  spawn("launcher-icons", move || {
    for (key, px) in icon_rx {
      let loaded = icon_cache::load(&key, px);
      let _ = slint::invoke_from_event_loop(move || {
        with_view(|v| v.icon_loaded(key, px, loaded));
      });
    }
  });

  let view = Rc::new(View {
    win: win.as_weak(),
    model,
    st: RefCell::new(State {
      mode: "search",
      query: String::new(),
      sel: 0,
      power_open: false,
      power_items: power_menu_items(false),
      power_nav: Nav::new(1),
      power_active: false,
      apps: Vec::new(),
      pinned: Vec::new(),
      files: Vec::new(),
      history: History::default(),
      pool: catalog_candidates(),
      base_len: catalog_candidates().len(),
      data_sig: 0,
      entries: Vec::new(),
      geom: Vec::new(),
      tile_count: 0,
      row_keys: Vec::new(),
      content_h: 0.0,
      browse_sig: None,
      all_rows: Vec::new(),
      win: (0, 0),
    }),
    icons: RefCell::new(Lru::new(ICON_CACHE_CAP)),
    pending: RefCell::new(HashSet::new()),
    failed: RefCell::new(HashSet::new()),
    icon_tx,
    icon_px: Cell::new(0),
    open: Cell::new(false),
    file_timer: Timer::default(),
    file_gen: Cell::new(0),
  });
  VIEW.with(|c| *c.borrow_mut() = Some(view));

  win.on_key(|code, ctrl| with_view(|v| v.key(code, ctrl)).unwrap_or(false));
  win.on_query_changed(|text| {
    with_view(|v| v.query_changed(&text));
  });
  win.on_hovered(|i| {
    with_view(|v| v.hover(i.max(0) as usize));
  });
  win.on_scrolled(|| {
    with_view(|v| {
      if let Some(win) = v.win() {
        v.sync_window(&win);
      }
    });
  });
  win.on_activated(|i, ctrl| {
    with_view(|v| v.activate(i.max(0) as usize, ctrl));
  });
  win.set_power_items(ctx_items(&power_menu_items(false)));
  win.on_power_clicked(|| {
    with_view(|v| {
      let open = v.st.borrow().power_open;
      v.set_power(!open);
    });
  });
  win.on_power_dismiss(|| {
    with_view(|v| v.set_power(false));
  });
  win.on_power_hovered(|i| {
    with_view(|v| v.power_hovered(i.max(0) as usize));
  });
  win.on_power_chosen(|i| {
    with_view(|v| v.power_chosen(i.max(0) as usize));
  });
  win.on_settings_clicked(|| {
    crate::popups::hide_all(false);
    run_async(Action::Act(ActionId::Settings), None);
  });

  refresh_data();
}

/// Loads apps and pinned apps on a worker and updates the list when they arrive. The first
/// `list_apps` call enumerates the Apps folder (slow); later ones return a cache.
pub fn refresh_data() {
  spawn("launcher-data", || {
    let apps = core_launcher::list_apps();
    let pinned = pinned::get_pinned();
    let _ = slint::invoke_from_event_loop(move || {
      with_view(|v| v.data_loaded(apps, pinned));
    });
  });
}

/// Resets the state and fills the model for a new show (call before the window is shown).
pub fn prepare(mode: &str) {
  with_view(|v| v.prepare(mode));
}

/// After the window is shown: keyboard focus into the search field and a background data refresh.
pub fn after_show() {
  with_view(|v| {
    if let Some(win) = v.win() {
      win.invoke_focus_input();
    }
  });
  refresh_data();
}

/// The launcher was hidden: late file results are dropped.
pub fn hidden() {
  with_view(|v| v.hidden());
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn visible_range_keeps_rows_overlapping_the_viewport() {
    let row = |y: f32, h: f32| LRow { y, h, ..Default::default() };
    // Three tiles sharing a row, then plain rows every 42 px.
    let mut rows = vec![row(6.0, 73.0), row(6.0, 73.0), row(6.0, 73.0)];
    rows.extend((0..20).map(|i| row(83.0 + i as f32 * 42.0, 42.0)));
    assert_eq!(visible_range(&rows, 0.0, 50.0), (0, 3));
    assert_eq!(visible_range(&rows, 100.0, 200.0), (3, 6));
    assert_eq!(visible_range(&rows, 5000.0, 6000.0), (23, 23));
    assert_eq!(visible_range(&[], 0.0, 100.0), (0, 0));
  }

  #[test]
  fn power_menu_lists_the_five_actions_in_menu_order() {
    let items = power_menu_items(false);
    let labels: Vec<&str> = items.iter().map(|&(_, l, _)| l).collect();
    assert_eq!(labels, ["Bloquear", "Sair da conta", "Suspender", "Reiniciar", "Desligar"]);
    let ids: Vec<ActionId> = items.iter().map(|&(id, _, _)| id).collect();
    assert_eq!(ids, [ActionId::Lock, ActionId::Signout, ActionId::Sleep, ActionId::Restart, ActionId::Shutdown]);
    let glyphs: Vec<&str> = items.iter().map(|&(_, _, g)| g).collect();
    assert_eq!(glyphs, ["lock", "user", "clock", "update", "power"]);
  }

  #[test]
  fn power_menu_offers_both_ways_while_updates_are_pending() {
    let labels: Vec<&str> = power_menu_items(true).into_iter().map(|(_, l, _)| l).collect();
    assert_eq!(
      labels,
      [
        "Bloquear",
        "Sair da conta",
        "Suspender",
        "Atualizar e reiniciar",
        "Reiniciar sem atualizar",
        "Atualizar e desligar",
        "Desligar sem atualizar",
      ]
    );
  }
}
