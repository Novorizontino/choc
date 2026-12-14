//! The notification center (src/center/*): notification cards grouped by app, the now-playing
//! card, the volume row and the month calendar.
//!
//! State lives here (`State`), the window only shows it. The core's events keep it current
//! (`on_event`, called by the bar controller); `refresh` re-reads everything every time the popup
//! opens. Every call that can block (WinRT notifications, media, volume writes) and every costly
//! image decode runs on a worker thread and comes back through `slint::invoke_from_event_loop` to
//! the thread-local `View`, which holds a `Weak` window handle.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use choc_core::media::{self, MediaInfo, VolumeInfo};
use choc_core::notifications::{self, Notification};
use choc_core::quiet_hours;
use choc_core::Event;
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel};

use crate::clock::{self, LocalTime};
use crate::icon_cache::{decode_data_url, resize_square};
use crate::popups::{self, OpenCtx, PopupKind};
use crate::quick_view::{Throttle, percent, slider_level};
use crate::{CalCell, CenterWindow, NRow, status};

/// A change coming from the core within this long after the user moved the slider is an echo of
/// that change: it would make the thumb jump back, so it is ignored.
const ECHO_WINDOW: Duration = Duration::from_millis(500);
/// Minimum gap between two volume writes.
const WRITE_GAP: Duration = Duration::from_millis(60);
/// How often the relative times ("há 5 min") and the date are refreshed while the popup is open.
const TICK: Duration = Duration::from_secs(30);
/// How long a dismissed card slides out before it leaves the list (the web waits 220 ms).
const EXIT: Duration = Duration::from_millis(220);
/// Gap between two cards leaving on "Limpar tudo", and how many cards get their own step: the rest
/// leave together with the last one, so a long list doesn't drag on.
const CLEAR_STEP_MS: u32 = 25;
const CLEAR_STAGGER_CARDS: usize = 6;

/// How long a leave animation lasts: nothing when Windows animations are off.
fn exit_time() -> Duration {
  if crate::motion::enabled() { EXIT } else { Duration::ZERO }
}

/// Delay (ms) before each of `n` cards starts leaving: 25 ms apart for the first six, then all
/// together with the sixth. Zero for everyone when motion is off.
fn clear_schedule(n: usize, motion: bool) -> Vec<u32> {
  (0..n).map(|i| if motion { i.min(CLEAR_STAGGER_CARDS - 1) as u32 * CLEAR_STEP_MS } else { 0 }).collect()
}
/// App icon side in pixels (drawn at 16 logical px).
const ICON_PX: u32 = 32;
/// Album art side in pixels (drawn at 52 logical px).
const ART_PX: u32 = 104;

// --- Pure logic: dates ----------------------------------------------------------------------------------

const WEEKDAYS: [&str; 7] =
  ["domingo", "segunda-feira", "terça-feira", "quarta-feira", "quinta-feira", "sexta-feira", "sábado"];
const MONTHS: [&str; 12] = [
  "janeiro",
  "fevereiro",
  "março",
  "abril",
  "maio",
  "junho",
  "julho",
  "agosto",
  "setembro",
  "outubro",
  "novembro",
  "dezembro",
];

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
  let y = if m <= 2 { y - 1 } else { y };
  let era = y.div_euclid(400);
  let yoe = y - era * 400;
  let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
  let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
  era * 146_097 + doe - 719_468
}

/// 0 = Sunday .. 6 = Saturday.
pub fn weekday(y: i32, m: u32, d: u32) -> u32 {
  (days_from_civil(y as i64, m as i64, d as i64) + 4).rem_euclid(7) as u32
}

/// One day of the calendar grid, as the window draws it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
  pub week: i64,
  pub col: i32,
  pub day: i32,
  /// `year * 12 + month - 1`.
  pub month: i32,
  pub today: bool,
}

/// Rows that stay below the top one, so the 6 visible weeks and the one being scrolled in are covered.
const ROWS_KEPT: i64 = 8;
/// The calendar shows this many week rows.
const ROWS_SHOWN: i64 = 6;

/// The calendar week of a day (days since 1970-01-01). Week 0 starts on Sunday 1969-12-28.
pub fn week_of_day(days: i64) -> i64 {
  (days + 4).div_euclid(7)
}

/// The Sunday that opens `week`, as days since 1970-01-01.
pub fn week_first_day(week: i64) -> i64 {
  week * 7 - 4
}

/// The days of `count` weeks from `first`, marking `today`.
pub fn week_rows(first: i64, count: i64, today: (i32, u32, u32)) -> Vec<Cell> {
  let mut out = Vec::with_capacity((count.max(0) * 7) as usize);
  for week in first..first + count {
    for col in 0..7 {
      let (y, m, d) = civil_from_days(week_first_day(week) + col);
      let (y, m, d) = (y as i32, m as u32, d as u32);
      out.push(Cell { week, col: col as i32, day: d as i32, month: y * 12 + m as i32 - 1, today: (y, m, d) == today });
    }
  }
  out
}

/// The month that fills most of the 6 weeks starting at `top_week` (a tie goes to the later month).
pub fn dominant_month(top_week: i64) -> (i32, u32) {
  let mut counts: Vec<(i32, u32, u32)> = Vec::with_capacity(3);
  for i in 0..ROWS_SHOWN * 7 {
    let (y, m, _) = civil_from_days(week_first_day(top_week) + i);
    let (y, m) = (y as i32, m as u32);
    match counts.iter_mut().find(|c| c.0 == y && c.1 == m) {
      Some(c) => c.2 += 1,
      None => counts.push((y, m, 1)),
    }
  }
  let best = counts.iter().fold(counts[0], |b, c| if c.2 >= b.2 { *c } else { b });
  (best.0, best.1)
}

/// The scroll target that puts the week of the 1st of `(y, m)` on the top row.
pub fn month_target(y: i32, m: u32) -> i64 {
  week_of_day(days_from_civil(y as i64, m as i64, 1))
}

/// The month `n` months away from `(y, m)`.
pub fn shift_month(y: i32, m: u32, n: i32) -> (i32, u32) {
  let total = y * 12 + (m as i32 - 1) + n;
  (total.div_euclid(12), total.rem_euclid(12) as u32 + 1)
}

/// "Novembro De 2026": the web capitalizes every word of `month year` (CSS `capitalize`).
pub fn month_title(y: i32, m: u32) -> String {
  format!("{} De {y}", capitalize(MONTHS[(m as usize - 1) % 12]))
}

fn capitalize(s: &str) -> String {
  let mut c = s.chars();
  match c.next() {
    Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
    None => String::new(),
  }
}

/// The header: "segunda-feira, 30 de novembro".
pub fn full_date(t: &LocalTime) -> String {
  let wd = weekday(t.year as i32, t.month as u32, t.day as u32) as usize;
  format!("{}, {} de {}", WEEKDAYS[wd], t.day, MONTHS[(t.month as usize - 1) % 12])
}

/// Seconds since the epoch of `YYYY-MM-DDTHH:MM:SS[.mmm]Z` (what the core sends).
pub fn parse_iso_utc(s: &str) -> Option<i64> {
  let b = s.as_bytes();
  if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
    return None;
  }
  let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
  let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
  let (h, mi, se) = (n(11..13)?, n(14..16)?, n(17..19)?);
  if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
    return None;
  }
  Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se)
}

/// Seconds since the epoch of a local time as if it were UTC.
fn local_secs(t: &LocalTime) -> i64 {
  days_from_civil(t.year as i64, t.month as i64, t.day as i64) * 86_400
    + t.hour as i64 * 3600
    + t.minute as i64 * 60
    + t.second as i64
}

/// The local offset from UTC in seconds, from the local clock against the system time (rounded to
/// 15 min, so the delay between the two reads doesn't matter).
fn utc_offset(local: &LocalTime, utc_now: i64) -> i64 {
  let diff = local_secs(local) - utc_now;
  (diff as f64 / 900.0).round() as i64 * 900
}

fn utc_now() -> i64 {
  SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// The notification's age, as src/center/time.ts: "agora", "há 5 min", "às 14:03", "ontem às
/// 14:03", "28/11 às 14:03". All in epoch seconds, `offset` is the local offset from UTC.
pub fn relative_time(t: i64, now: i64, offset: i64) -> String {
  let min = (now - t).div_euclid(60);
  if min < 1 {
    return "agora".into();
  }
  if min < 60 {
    return format!("há {min} min");
  }
  let (lt, ln) = (t + offset, now + offset);
  let (dt, dn) = (lt.div_euclid(86_400), ln.div_euclid(86_400));
  let sod = lt.rem_euclid(86_400);
  let hm = format!("{:02}:{:02}", sod / 3600, sod % 3600 / 60);
  if dt == dn {
    format!("às {hm}")
  } else if dt == dn - 1 {
    format!("ontem às {hm}")
  } else {
    let (_, m, d) = civil_from_days(dt);
    format!("{d:02}/{m:02} às {hm}")
  }
}

pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
  let z = days + 719_468;
  let era = z.div_euclid(146_097);
  let doe = z - era * 146_097;
  let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
  let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
  let mp = (5 * doy + 2) / 153;
  let d = doy - (153 * mp + 2) / 5 + 1;
  let m = if mp < 10 { mp + 3 } else { mp - 9 };
  (yoe + era * 400 + i64::from(m <= 2), m, d)
}

// --- Pure logic: grouping and images --------------------------------------------------------------------

/// Indexes of the notifications grouped by app, in order of first appearance (newest first).
pub fn group_by_app(list: &[Notification]) -> Vec<(String, Vec<usize>)> {
  let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
  for (i, n) in list.iter().enumerate() {
    match groups.iter_mut().find(|(app, _)| *app == n.app_name) {
      Some((_, v)) => v.push(i),
      None => groups.push((n.app_name.clone(), vec![i])),
    }
  }
  groups
}

/// Centered square crop (`object-fit: cover`) of an RGBA image: its side and pixels.
pub fn crop_square(w: u32, h: u32, rgba: &[u8]) -> (u32, Vec<u8>) {
  let side = w.min(h);
  if side == 0 || rgba.len() < (w * h * 4) as usize {
    return (0, Vec::new());
  }
  let (x0, y0) = ((w - side) / 2, (h - side) / 2);
  let mut out = Vec::with_capacity((side * side * 4) as usize);
  for y in 0..side {
    let start = (((y0 + y) * w + x0) * 4) as usize;
    out.extend_from_slice(&rgba[start..start + (side * 4) as usize]);
  }
  (side, out)
}

/// Decodes a PNG or JPEG data URL (what the core sends for thumbnails) to RGBA.
pub fn decode_image(url: &str) -> Option<(u32, u32, Vec<u8>)> {
  if url.starts_with("data:image/png;base64,") {
    return decode_data_url(url);
  }
  let (_, b64) = url.split_once(";base64,")?;
  let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
  if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
    return decode_data_url(&format!("data:image/png;base64,{b64}"));
  }
  if bytes.starts_with(&[0xFF, 0xD8]) {
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(&bytes), opts);
    let pixels = dec.decode().ok()?;
    let info = dec.info()?;
    return Some((info.width as u32, info.height as u32, pixels));
  }
  None
}

fn image_from_rgba(rgba: &[u8], side: u32) -> Image {
  Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba, side, side))
}

/// What the window's access state is: 0 allowed, 1 permission needed, 2 unavailable.
pub fn access_code(access: &str) -> i32 {
  match access {
    "allowed" => 0,
    "unavailable" => 2,
    _ => 1,
  }
}

// --- State ----------------------------------------------------------------------------------------------

struct State {
  /// -1 until the first read.
  access: i32,
  notifs: Vec<Notification>,
  /// Ids of the cards already shown since the popup opened (only new ones play the entry), and
  /// the ones sliding out after a dismiss.
  shown: HashSet<i32>,
  leaving: HashSet<i32>,
  /// "Limpar tudo" in progress: each card id with its delay (ms), and the time elapsed since it began.
  clearing: Vec<(i32, u32)>,
  clear_ms: u32,
  /// Decoded app icons by app name, and the ones already sent to a worker.
  icons: HashMap<String, Image>,
  icons_requested: HashSet<String>,
  media: Option<MediaInfo>,
  art: Option<Image>,
  /// The thumbnail `art` was made from, and a counter that drops stale decodes.
  art_src: Option<String>,
  art_gen: u32,
  vol: VolumeInfo,
  vol_local: Option<Instant>,
  /// The first week row the window holds.
  top: i64,
  /// The month the header shows.
  cal: (i32, u32),
}

struct View {
  win: slint::Weak<CenterWindow>,
  rows: Rc<VecModel<NRow>>,
  cells: Rc<VecModel<CalCell>>,
  st: RefCell<State>,
  vol_throttle: Throttle,
  tick: Timer,
  /// Drives "Limpar tudo": steps every 25 ms, then waits out the last exit once.
  clear_timer: Timer,
}

thread_local! {
  static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}

fn with_view<R>(f: impl FnOnce(&Rc<View>) -> R) -> Option<R> {
  VIEW.with(|v| v.borrow().clone()).map(|v| f(&v))
}

fn on_ui(f: impl FnOnce(&Rc<View>) + Send + 'static) {
  let _ = slint::invoke_from_event_loop(move || {
    with_view(f);
  });
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
  if let Err(e) = std::thread::Builder::new().name(format!("choc-center-{name}")).spawn(f) {
    log::warn!("[center] could not start {name}: {e}");
  }
}

fn recent(t: Option<Instant>) -> bool {
  t.is_some_and(|t| t.elapsed() < ECHO_WINDOW)
}

fn write_volume(level: f32) {
  let _ = media::set_volume(level);
}

impl View {
  fn push_header(&self) {
    let Some(win) = self.win.upgrade() else { return };
    win.set_date_text(full_date(&clock::now()).into());
  }

  /// Rebuilds the notification rows (groups and cards) from the state.
  /// `fresh` rebuilds the cards (a new open: they all play the entry); otherwise the cards of an
  /// unchanged list are updated in place, so a running animation is not interrupted.
  fn push_notifs(&self, fresh: bool) {
    let Some(win) = self.win.upgrade() else { return };
    let mut st = self.st.borrow_mut();
    if fresh {
      st.shown.clear();
    }
    let local = clock::now();
    let now = utc_now();
    let offset = utc_offset(&local, now);
    let mut rows = Vec::with_capacity(st.notifs.len() * 2);
    for (app, idx) in group_by_app(&st.notifs) {
      let icon = st.icons.get(&app).cloned();
      rows.push(NRow {
        kind: 0,
        id: 0,
        app: app.as_str().into(),
        has_icon: icon.is_some(),
        icon: icon.unwrap_or_default(),
        title: SharedString::new(),
        body: SharedString::new(),
        time: SharedString::new(),
        enter: false,
        leaving: false,
      });
      for i in idx {
        let n = &st.notifs[i];
        let time = parse_iso_utc(&n.time).map(|t| relative_time(t, now, offset)).unwrap_or_default();
        rows.push(NRow {
          kind: 1,
          id: n.id as i32,
          app: app.as_str().into(),
          has_icon: false,
          icon: Image::default(),
          title: n.title.as_str().into(),
          body: n.body.as_str().into(),
          time: time.into(),
          enter: !st.shown.contains(&(n.id as i32)),
          leaving: st.leaving.contains(&(n.id as i32)),
        });
      }
    }
    st.shown = st.notifs.iter().map(|n| n.id as i32).collect();
    let same = !fresh
      && self.rows.row_count() == rows.len()
      && rows.iter().enumerate().all(|(i, r)| self.rows.row_data(i).is_some_and(|o| o.kind == r.kind && o.id == r.id && o.app == r.app));
    if same {
      for (i, mut r) in rows.into_iter().enumerate() {
        if let Some(old) = self.rows.row_data(i) {
          r.enter = old.enter;
          if old != r {
            self.rows.set_row_data(i, r);
          }
        }
      }
    } else {
      self.rows.set_vec(rows);
    }
    win.set_access(st.access);
    win.set_can_clear(st.access == 0 && !st.notifs.is_empty());
  }

  fn push_media(&self) {
    let Some(win) = self.win.upgrade() else { return };
    let st = self.st.borrow();
    match &st.media {
      Some(m) => {
        win.set_has_media(true);
        win.set_media_title(m.title.as_str().into());
        win.set_media_artist(m.artist.as_str().into());
        win.set_media_app(m.app.as_str().into());
        win.set_media_playing(m.playing);
        win.set_has_art(st.art.is_some());
        win.set_media_art(st.art.clone().unwrap_or_default());
      }
      None => win.set_has_media(false),
    }
  }

  fn push_volume(&self) {
    let Some(win) = self.win.upgrade() else { return };
    let st = self.st.borrow();
    win.set_volume(st.vol.level);
    win.set_vol_muted(st.vol.muted);
    win.set_vol_waves(status::volume_waves(percent(st.vol.level) as u32));
  }

  /// Rebuilds the rows around the scroll position and the header.
  fn push_calendar(&self) {
    let Some(win) = self.win.upgrade() else { return };
    let (top, y, m) = {
      let st = self.st.borrow();
      (st.top, st.cal.0, st.cal.1)
    };
    let t = clock::now();
    let today = (t.year as i32, t.month as u32, t.day as u32);
    let cells: Vec<CalCell> = week_rows(top, ROWS_KEPT, today)
      .into_iter()
      .map(|c| CalCell { week: c.week as i32, col: c.col, day: c.day, month: c.month, today: c.today })
      .collect();
    self.cells.set_vec(cells);
    win.set_cal_title(month_title(y, m).into());
    win.set_cal_month(y * 12 + m as i32 - 1);
  }

  /// The scroll position moved (animation frames too): keep the rows and the header up to date.
  fn calendar_moved(&self, pos: f32) {
    let top = pos.floor() as i64;
    let month = dominant_month(pos.round() as i64);
    let (rows, header) = {
      let mut st = self.st.borrow_mut();
      let r = st.top != top;
      let h = st.cal != month;
      st.top = top;
      st.cal = month;
      (r, h)
    };
    if rows || header {
      self.push_calendar();
    }
  }

  /// Sends the icons of the apps we have not decoded yet to a worker.
  fn decode_icons(&self) {
    let todo: Vec<(String, String)> = {
      let mut st = self.st.borrow_mut();
      let mut todo = Vec::new();
      for n in &st.notifs {
        if let Some(url) = &n.app_icon
          && !st.icons.contains_key(&n.app_name)
          && !st.icons_requested.contains(&n.app_name)
          && !todo.iter().any(|(a, _): &(String, String)| *a == n.app_name)
        {
          todo.push((n.app_name.clone(), url.clone()));
        }
      }
      st.icons_requested.extend(todo.iter().map(|(a, _)| a.clone()));
      todo
    };
    if todo.is_empty() {
      return;
    }
    spawn("icons", move || {
      let done: Vec<(String, Vec<u8>)> = todo
        .into_iter()
        .filter_map(|(app, url)| {
          let (w, h, rgba) = decode_image(&url)?;
          let (side, sq) = crop_square(w, h, &rgba);
          (side > 0).then(|| (app, resize_square(side, side, &sq, ICON_PX)))
        })
        .collect();
      on_ui(move |v| {
        {
          let mut st = v.st.borrow_mut();
          for (app, px) in done {
            st.icons.insert(app, image_from_rgba(&px, ICON_PX));
          }
        }
        v.push_notifs(false);
      });
    });
  }

  /// Decodes the album art when the thumbnail changed.
  fn decode_art(&self) {
    let url = {
      let mut st = self.st.borrow_mut();
      let new = st.media.as_ref().and_then(|m| m.thumbnail.clone());
      if new == st.art_src {
        return;
      }
      st.art_src = new.clone();
      st.art_gen += 1;
      st.art = None;
      new
    };
    let Some(url) = url else { return };
    let gen_now = self.st.borrow().art_gen;
    spawn("art", move || {
      let px = decode_image(&url).and_then(|(w, h, rgba)| {
        let (side, sq) = crop_square(w, h, &rgba);
        (side > 0).then(|| resize_square(side, side, &sq, ART_PX))
      });
      on_ui(move |v| {
        if v.st.borrow().art_gen != gen_now {
          return;
        }
        v.st.borrow_mut().art = px.map(|px| image_from_rgba(&px, ART_PX));
        v.push_media();
      });
    });
  }

  fn set_notifs(&self, list: Vec<Notification>) {
    {
      let mut st = self.st.borrow_mut();
      st.notifs = list;
      if st.access < 0 {
        st.access = 0;
      }
    }
    self.push_notifs(false);
    self.decode_icons();
  }

  fn set_media(&self, m: Option<MediaInfo>) {
    self.st.borrow_mut().media = m;
    self.decode_art();
    self.push_media();
  }

  fn event(&self, ev: &Event) {
    match ev {
      Event::NotificationsChanged(l) => self.set_notifs(l.clone()),
      Event::MediaChanged(m) => self.set_media(m.clone()),
      Event::VolumeChanged(v) => {
        {
          let mut st = self.st.borrow_mut();
          if recent(st.vol_local) {
            return;
          }
          st.vol = *v;
        }
        self.push_volume();
      }
      _ => {}
    }
  }

  // --- Actions ------------------------------------------------------------------------------------

  /// Starts the slide-out of a card; the row leaves the list (and the core is told) when it ends.
  fn dismiss(&self, id: i32) {
    self.st.borrow_mut().leaving.insert(id);
    self.push_notifs(false);
    Timer::single_shot(exit_time(), move || {
      with_view(|v| v.finish_dismiss(id));
    });
  }

  /// The exit animation is over. The list may have changed meanwhile: the id is looked up again.
  fn finish_dismiss(&self, id: i32) {
    {
      let mut st = self.st.borrow_mut();
      st.leaving.remove(&id);
      st.notifs.retain(|n| n.id as i32 != id);
    }
    self.push_notifs(false);
    spawn("dismiss", move || {
      if let Err(e) = notifications::dismiss_notification(id as u32) {
        log::warn!("[center] dismiss: {e}");
      }
    });
  }

  /// "Limpar tudo": the cards leave one after another (see `clear_schedule`), then the list is
  /// emptied once and the core told. A second click while it runs is ignored.
  fn clear_all(&self) {
    {
      let mut st = self.st.borrow_mut();
      if !st.clearing.is_empty() {
        return;
      }
      // Display order (grouped by app), so the stagger runs top to bottom on screen.
      let order: Vec<i32> = group_by_app(&st.notifs).into_iter().flat_map(|(_, idx)| idx).map(|i| st.notifs[i].id as i32).collect();
      if order.is_empty() {
        return;
      }
      let delays = clear_schedule(order.len(), crate::motion::enabled());
      st.clearing = order.into_iter().zip(delays).collect();
      st.clear_ms = 0;
    }
    self.clear_step();
  }

  /// Starts the cards whose turn has come; once the last one started, waits its exit and finishes.
  fn clear_step(&self) {
    let last = {
      let mut st = self.st.borrow_mut();
      let ms = st.clear_ms;
      let due: Vec<i32> = st.clearing.iter().filter(|(_, d)| *d <= ms).map(|(id, _)| *id).collect();
      st.leaving.extend(due);
      st.clear_ms += CLEAR_STEP_MS;
      st.clearing.iter().all(|(_, d)| *d <= ms)
    };
    self.push_notifs(false);
    if last {
      self.clear_timer.start(TimerMode::SingleShot, exit_time(), || {
        with_view(|v| v.finish_clear());
      });
    } else {
      self.clear_timer.start(TimerMode::SingleShot, Duration::from_millis(CLEAR_STEP_MS as u64), || {
        with_view(|v| v.clear_step());
      });
    }
  }

  fn finish_clear(&self) {
    {
      let mut st = self.st.borrow_mut();
      let gone: HashSet<i32> = st.clearing.drain(..).map(|(id, _)| id).collect();
      st.leaving.retain(|id| !gone.contains(id));
      st.notifs.retain(|n| !gone.contains(&(n.id as i32)));
    }
    self.push_notifs(false);
    spawn("clear", || {
      if let Err(e) = notifications::clear_notifications() {
        log::warn!("[center] clear: {e}");
      }
    });
  }

  /// Flips "Não perturbe" at once, then shows what Windows reports (the old state on failure).
  fn toggle_dnd(&self) {
    let Some(win) = self.win.upgrade() else { return };
    let was = win.get_dnd();
    if was < 0 {
      return;
    }
    let on = was != 1;
    win.set_dnd(on as i32);
    spawn("dnd", move || {
      let now = match quiet_hours::set_dnd(on) {
        Ok(now) => now as i32,
        Err(e) => {
          log::warn!("[center] dnd: {e}");
          quiet_hours::get_dnd().map_or(was, |b| b as i32)
        }
      };
      on_ui(move |v| {
        if let Some(win) = v.win.upgrade() {
          win.set_dnd(now);
        }
      });
    });
  }

  fn request_access(&self) {
    spawn("access", || {
      let status = notifications::request_notification_access(|f| slint::invoke_from_event_loop(f).is_ok());
      let code = access_code(&status);
      on_ui(move |v| {
        v.st.borrow_mut().access = code;
        v.push_notifs(false);
        if code == 0 {
          refresh();
        }
      });
    });
  }

  fn media_control(&self, action: &'static str) {
    if action == "playpause" {
      if let Some(m) = self.st.borrow_mut().media.as_mut() {
        m.playing = !m.playing;
      }
      self.push_media();
    }
    spawn("media", move || {
      if let Err(e) = media::media_control(action.to_string()) {
        log::warn!("[center] media: {e}");
      }
    });
  }

  fn volume_changed(&self, v: f32) {
    let level = slider_level(v);
    {
      let mut st = self.st.borrow_mut();
      st.vol.level = level;
      st.vol_local = Some(Instant::now());
    }
    self.push_volume();
    self.vol_throttle.send(level);
  }

  fn toggle_mute(&self) {
    let muted = {
      let mut st = self.st.borrow_mut();
      st.vol.muted = !st.vol.muted;
      st.vol_local = Some(Instant::now());
      st.vol.muted
    };
    self.push_volume();
    spawn("mute", move || {
      let _ = media::set_muted(muted);
    });
  }

  /// The arrows: a month away from the month at the scroll target, animated.
  fn shift_calendar(&self, n: i32) {
    let Some(win) = self.win.upgrade() else { return };
    let (y, m) = dominant_month(win.get_cal_target().round() as i64);
    let (y, m) = shift_month(y, m, n);
    win.set_cal_target(month_target(y, m) as f32);
  }

  fn calendar_today(&self) {
    let Some(win) = self.win.upgrade() else { return };
    let t = clock::now();
    win.set_cal_target(month_target(t.year as i32, t.month as u32) as f32);
  }
}

/// Re-reads everything the popup shows, off the UI thread.
fn refresh() {
  spawn("refresh", || {
    let access = access_code(&notifications::get_notification_access());
    let list = if access == 0 { notifications::get_notifications() } else { Vec::new() };
    let media = media::get_media();
    let vol = media::get_volume();
    let dnd = quiet_hours::get_dnd().map_or(-1, |b| b as i32);
    notifications::refresh_soon();
    on_ui(move |v| {
      if let Some(win) = v.win.upgrade() {
        win.set_dnd(dnd);
      }
      {
        let mut st = v.st.borrow_mut();
        st.access = access;
        if !recent(st.vol_local) {
          st.vol = vol;
        }
      }
      v.set_notifs(list);
      v.set_media(media);
      v.push_volume();
    });
  });
}

// --- Wiring ---------------------------------------------------------------------------------------------

pub fn install(win: &CenterWindow) {
  let rows = Rc::new(VecModel::<NRow>::default());
  let cells = Rc::new(VecModel::<CalCell>::default());
  win.set_rows(ModelRc::from(rows.clone()));
  win.set_cal_cells(ModelRc::from(cells.clone()));
  let now = clock::now();
  let view = Rc::new(View {
    win: win.as_weak(),
    rows,
    cells,
    st: RefCell::new(State {
      access: -1,
      notifs: Vec::new(),
      shown: HashSet::new(),
      leaving: HashSet::new(),
      clearing: Vec::new(),
      clear_ms: 0,
      icons: HashMap::new(),
      icons_requested: HashSet::new(),
      media: None,
      art: None,
      art_src: None,
      art_gen: 0,
      vol: VolumeInfo::default(),
      vol_local: None,
      top: month_target(now.year as i32, now.month as u32),
      cal: (now.year as i32, now.month as u32),
    }),
    vol_throttle: Throttle::new(WRITE_GAP, write_volume),
    tick: Timer::default(),
    clear_timer: Timer::default(),
  });
  VIEW.with(|c| *c.borrow_mut() = Some(view));

  win.on_dismiss(|id| {
    with_view(|v| v.dismiss(id));
  });
  win.on_clear_all(|| {
    with_view(|v| v.clear_all());
  });
  win.on_toggle_dnd(|| {
    with_view(|v| v.toggle_dnd());
  });
  win.on_request_access(|| {
    with_view(|v| v.request_access());
  });
  win.on_open_settings(|| {
    popups::hide(PopupKind::Center, false);
    crate::settings_view::open();
  });
  win.on_media_prev(|| {
    with_view(|v| v.media_control("previous"));
  });
  win.on_media_playpause(|| {
    with_view(|v| v.media_control("playpause"));
  });
  win.on_media_next(|| {
    with_view(|v| v.media_control("next"));
  });
  win.on_volume_changed(|x| {
    with_view(|v| v.volume_changed(x));
  });
  win.on_toggle_mute(|| {
    with_view(|v| v.toggle_mute());
  });
  win.on_shift_month(|n| {
    with_view(|v| v.shift_calendar(n));
  });
  win.on_cal_moved(|pos| {
    with_view(|v| v.calendar_moved(pos));
  });
  win.on_cal_today(|| {
    with_view(|v| v.calendar_today());
  });
  win.on_escape(|| popups::hide(PopupKind::Center, false));
}

/// Forwards the core's events (the bar controller calls it for every one).
pub fn on_event(ev: &Event) {
  if matches!(ev, Event::NotificationsChanged(_) | Event::MediaChanged(_) | Event::VolumeChanged(_)) {
    with_view(|v| v.event(ev));
  }
}

/// Share of the work area's height the center takes.
const HEIGHT_FRAC: f32 = 0.9;
/// The shortest the center gets (logical px), unless the work area itself is shorter.
const MIN_H: f32 = 600.0;

/// The center's logical height on a work area `work_h` logical px tall: `HEIGHT_FRAC` of it, at
/// least `MIN_H`, and never more than the work area minus the flyout margins.
fn panel_height(work_h: f32) -> f32 {
  (work_h * HEIGHT_FRAC).max(MIN_H).min(work_h - 16.0).max(200.0)
}

pub fn prepare(ctx: &OpenCtx) {
  with_view(|v| {
    if let Some(win) = v.win.upgrade() {
      win.set_content_h(panel_height(ctx.work_h));
    }
    let now = clock::now();
    let target = month_target(now.year as i32, now.month as u32);
    {
      let mut st = v.st.borrow_mut();
      st.cal = (now.year as i32, now.month as u32);
      st.top = target;
    }
    if let Some(win) = v.win.upgrade() {
      // Back on the current month at once; the animation comes back once the popup is up.
      win.set_cal_animated(false);
      win.set_cal_target(target as f32);
    }
    v.push_header();
    v.push_notifs(true);
    v.push_media();
    v.push_volume();
    v.push_calendar();
  });
}

pub fn after_show() {
  with_view(|v| {
    if let Some(win) = v.win.upgrade() {
      win.invoke_focus_panel();
    }
    Timer::single_shot(Duration::from_millis(120), || {
      with_view(|v| {
        if let Some(win) = v.win.upgrade() {
          win.set_cal_animated(true);
        }
      });
    });
    let weak = Rc::downgrade(v);
    v.tick.start(TimerMode::Repeated, TICK, move || {
      if let Some(v) = weak.upgrade() {
        v.push_header();
        v.push_notifs(false);
        v.push_calendar();
      }
    });
  });
  refresh();
}

pub fn hidden() {
  with_view(|v| v.tick.stop());
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn clear_schedule_staggers_six_then_together() {
    assert_eq!(clear_schedule(8, true), vec![0, 25, 50, 75, 100, 125, 125, 125]);
    assert_eq!(clear_schedule(2, true), vec![0, 25]);
    assert_eq!(clear_schedule(3, false), vec![0, 0, 0]);
    assert!(clear_schedule(0, true).is_empty());
  }

  fn lt(year: u16, month: u16, day: u16) -> LocalTime {
    LocalTime { year, month, day, hour: 0, minute: 0, second: 0, millis: 0 }
  }

  fn notif(id: u32, app: &str) -> Notification {
    Notification {
      id,
      app_name: app.into(),
      app_icon: None,
      title: format!("t{id}"),
      body: String::new(),
      time: "2026-11-30T12:00:00.000Z".into(),
    }
  }

  #[test]
  fn weekdays_and_month_lengths() {
    assert_eq!(weekday(1970, 1, 1), 4);
    assert_eq!(weekday(2026, 11, 30), 1);
    assert_eq!(weekday(2024, 2, 29), 4);
  }

  #[test]
  fn civil_dates_round_trip() {
    for d in [-800_000i64, -4, 0, 59, 11_016, 20_817, 100_000] {
      let (y, m, dd) = civil_from_days(d);
      assert_eq!(days_from_civil(y, m, dd), d);
    }
    assert_eq!(civil_from_days(0), (1970, 1, 1));
    assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
  }

  #[test]
  fn weeks_start_on_sunday() {
    assert_eq!(week_first_day(0), -4);
    assert_eq!(weekday_of_week_start(0), 0);
    assert_eq!(week_of_day(-4), 0);
    assert_eq!(week_of_day(2), 0);
    assert_eq!(week_of_day(3), 1);
    assert_eq!(week_of_day(-5), -1);
    // 2026-11-01 is a Sunday: it opens its own week.
    let nov1 = days_from_civil(2026, 11, 1);
    assert_eq!(week_first_day(week_of_day(nov1)), nov1);
  }

  fn weekday_of_week_start(w: i64) -> u32 {
    (week_first_day(w) + 4).rem_euclid(7) as u32
  }

  #[test]
  fn rows_are_whole_weeks_with_neighbour_days() {
    // August 2026 starts on a Saturday: its first week starts on Sunday July 26.
    let w = month_target(2026, 8);
    let rows = week_rows(w, 2, (2026, 8, 3));
    assert_eq!(rows.len(), 14);
    assert_eq!(rows[0].day, 26);
    assert_eq!(rows[0].month, 2026 * 12 + 6);
    assert_eq!(rows[6].day, 1);
    assert_eq!(rows[6].month, 2026 * 12 + 7);
    assert_eq!(rows[7].col, 0);
    assert_eq!(rows[7].week, w + 1);
    assert_eq!(rows[7].day, 2);
    // Only Monday August 3 is today.
    assert_eq!(rows.iter().filter(|c| c.today).count(), 1);
    assert!(rows[8].today && rows[8].day == 3);
    assert!(week_rows(w, 0, (2026, 8, 3)).is_empty());
  }

  #[test]
  fn the_month_with_most_days_in_view_owns_the_header() {
    // Scrolled to a month's first week, that month owns the view.
    for (y, m) in [(2026, 11), (2026, 8), (2026, 2), (2026, 1), (2024, 2)] {
      assert_eq!(dominant_month(month_target(y, m)), (y, m));
    }
    // Two weeks later November has 28 of 42 days left: December 2026 takes over from the 5th week on.
    let nov = month_target(2026, 11);
    assert_eq!(dominant_month(nov + 1), (2026, 11));
    assert_eq!(dominant_month(nov + 3), (2026, 12));
    // Across a year boundary.
    assert_eq!(dominant_month(month_target(2026, 12) + 3), (2027, 1));
    // Weeks before the epoch work too.
    assert_eq!(dominant_month(month_target(1969, 6)), (1969, 6));
  }

  #[test]
  fn arrows_target_the_first_week_of_the_next_month() {
    let (y, m) = dominant_month(month_target(2026, 11) + 1);
    let (y, m) = shift_month(y, m, 1);
    assert_eq!(month_target(y, m), month_target(2026, 12));
    assert!(month_target(2026, 12) > month_target(2026, 11));
    // The 1st is in the target week, and the week before ends in the previous month.
    let t = month_target(2026, 9);
    let first = week_first_day(t);
    assert!(first <= days_from_civil(2026, 9, 1) && days_from_civil(2026, 9, 1) < first + 7);
  }

  #[test]
  fn months_shift_across_years() {
    assert_eq!(shift_month(2026, 12, 1), (2027, 1));
    assert_eq!(shift_month(2026, 1, -1), (2025, 12));
    assert_eq!(shift_month(2026, 6, 0), (2026, 6));
    assert_eq!(shift_month(2026, 3, -15), (2024, 12));
  }

  #[test]
  fn portuguese_titles() {
    assert_eq!(month_title(2026, 11), "Novembro De 2026");
    assert_eq!(month_title(2026, 3), "Março De 2026");
    assert_eq!(full_date(&lt(2026, 11, 30)), "segunda-feira, 30 de novembro");
    assert_eq!(full_date(&lt(2026, 3, 8)), "domingo, 8 de março");
  }

  #[test]
  fn parses_the_core_timestamps() {
    assert_eq!(parse_iso_utc("1970-01-01T00:00:00.000Z"), Some(0));
    assert_eq!(parse_iso_utc("2024-03-01T12:34:56.789Z"), Some(1_709_296_496));
    assert_eq!(parse_iso_utc("nonsense"), None);
    assert_eq!(parse_iso_utc("2024-13-01T12:34:56Z"), None);
  }

  #[test]
  fn offset_is_rounded_to_the_quarter_hour() {
    let local = LocalTime { year: 2026, month: 11, day: 30, hour: 9, minute: 0, second: 2, millis: 0 };
    let utc = days_from_civil(2026, 11, 30) * 86_400 + 12 * 3600;
    assert_eq!(utc_offset(&local, utc), -3 * 3600);
    assert_eq!(utc_offset(&local, utc - 5), -3 * 3600);
  }

  #[test]
  fn relative_times() {
    let base = parse_iso_utc("2026-11-30T15:00:00Z").unwrap();
    let off = -3 * 3600; // local 12:00 on the 30th
    assert_eq!(relative_time(base, base + 10, off), "agora");
    assert_eq!(relative_time(base, base - 30, off), "agora");
    assert_eq!(relative_time(base, base + 5 * 60, off), "há 5 min");
    assert_eq!(relative_time(base, base + 59 * 60 + 59, off), "há 59 min");
    assert_eq!(relative_time(base, base + 3 * 3600, off), "às 12:00");
    // Earlier the same local day, and just across midnight local (UTC day differs).
    assert_eq!(relative_time(base - 3 * 3600, base, off), "às 09:00");
    assert_eq!(relative_time(base - 13 * 3600, base, off), "ontem às 23:00");
    assert_eq!(relative_time(base - 2 * 86_400, base, off), "28/11 às 12:00");
  }

  #[test]
  fn groups_keep_first_appearance_order() {
    let l = vec![notif(1, "Mail"), notif(2, "Chat"), notif(3, "Mail"), notif(4, "Chat"), notif(5, "Zap")];
    let g = group_by_app(&l);
    assert_eq!(g, vec![("Mail".into(), vec![0, 2]), ("Chat".into(), vec![1, 3]), ("Zap".into(), vec![4])]);
    assert!(group_by_app(&[]).is_empty());
  }

  #[test]
  fn panel_takes_most_of_the_work_area() {
    assert_eq!(panel_height(1000.0), 900.0);
    // Never shorter than 600 px, but always inside a short work area.
    assert_eq!(panel_height(650.0), 600.0);
    assert_eq!(panel_height(500.0), 484.0);
  }

  #[test]
  fn square_crop_is_centered() {
    // 4x2 image, pixel value = column.
    let rgba: Vec<u8> = (0..2).flat_map(|_| (0..4u8).flat_map(|x| [x, 0, 0, 255])).collect();
    let (side, out) = crop_square(4, 2, &rgba);
    assert_eq!(side, 2);
    assert_eq!(out.iter().step_by(4).copied().collect::<Vec<_>>(), vec![1, 2, 1, 2]);
    assert_eq!(crop_square(0, 0, &[]).0, 0);
  }

  #[test]
  fn access_states() {
    assert_eq!(access_code("allowed"), 0);
    assert_eq!(access_code("unavailable"), 2);
    assert_eq!(access_code("unspecified"), 1);
    assert_eq!(access_code("denied"), 1);
  }

  #[test]
  fn decode_rejects_junk() {
    assert!(decode_image("data:image/png;base64,AAAA").is_none());
    assert!(decode_image("data:image/jpeg;base64,AAAA").is_none());
    assert!(decode_image("nothing").is_none());
  }
}
