//! The gel's capture thread: a GDI `BitBlt` of each visible gel window's client area from the
//! screen DC into a reused DIB section, box-downscaled, filtered (filter.rs) and handed to the
//! UI thread as a pixel buffer. Gel windows carry `WDA_EXCLUDEFROMCAPTURE`, which `BitBlt`
//! honours like desktop duplication does, so the copy is the desktop *under* them.
//!
//! Why GDI and not DXGI desktop duplication (the web version's backdrop.rs): the pixels are
//! identical, but a D3D11 device costs ~50 MB of private memory in the driver and does not give
//! it back when released, while a DIB costs the size of the window. GDI has no dirty rects, so
//! each window is polled at its frame interval; a frame whose downscaled pixels hash the same as
//! the last one is not filtered or sent, and a window whose backdrop stays still is polled
//! less often until it changes. A window whose previous frame the UI has not taken yet is
//! skipped, so frames never pile up in the event loop.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
  BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, ClientToScreen, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
  DeleteDC, DeleteObject, GdiFlush, GetDC, GetMonitorInfoW, HBITMAP, HDC, MONITOR_DEFAULTTONEAREST, MONITORINFO,
  MonitorFromWindow, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsIconic, IsWindowVisible};

use super::filter::{self, Filter, Params};
use super::region::{self, Rect};
use super::{Kind, Target};

/// Time between two polls of a bar (~30 fps) and of a popup or the settings window (~15 fps:
/// a frame repaints the whole window in the software renderer).
const BAR_INTERVAL: Duration = Duration::from_millis(33);
const PANEL_INTERVAL: Duration = Duration::from_millis(66);
/// After this many polls in a row without a change, a window is polled `BACKOFF` times less
/// often (bar 100 ms, panels 200 ms) until its backdrop changes again.
const STATIC_POLLS: u32 = 15;
const BACKOFF: u32 = 3;
/// Box-downscale of the capture before filtering: popups are big and blurred harder, so a
/// coarser buffer looks the same once stretched.
const BAR_DOWNSCALE: u32 = 2;
const PANEL_DOWNSCALE: u32 = 3;
/// Longest sleep of the loop: bounds how late a window being shown or moved is noticed.
const TICK: Duration = Duration::from_millis(16);
/// Wait before retrying a failed copy (secure desktop, mode change in progress).
const RETRY_DELAY: Duration = Duration::from_millis(500);

static ENABLED: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static REFRESH: AtomicBool = AtomicBool::new(false);
/// Recording mode: filter from a still snapshot of the desktop instead of the live screen.
static SNAPSHOT: AtomicBool = AtomicBool::new(false);
static TARGETS: LazyLock<Mutex<Vec<Target>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static PARAMS: Mutex<Params> = Mutex::new(Params { refraction: 0.6, blur: 0.3 });

fn interval(kind: Kind) -> Duration {
  match kind {
    Kind::Bar => BAR_INTERVAL,
    Kind::Panel => PANEL_INTERVAL,
  }
}

fn downscale_of(kind: Kind) -> u32 {
  match kind {
    Kind::Bar => BAR_DOWNSCALE,
    Kind::Panel => PANEL_DOWNSCALE,
  }
}

/// New slider values: every window gets a fresh frame.
pub fn set_params(p: Params) {
  let mut cur = PARAMS.lock().unwrap();
  if *cur != p {
    *cur = p;
    REFRESH.store(true, Ordering::SeqCst);
  }
}

/// Replaces the window list (bars created or removed, the settings window created).
pub fn set_targets(t: Vec<Target>) {
  *TARGETS.lock().unwrap() = t;
  REFRESH.store(true, Ordering::SeqCst);
}

/// Takes a snapshot of the desktop and filters from it (`on`), or drops it and goes back to the
/// live screen. The thread takes it at its next turn and then calls `super::snapshot_ready`.
pub fn set_snapshot(on: bool) {
  SNAPSHOT.store(on, Ordering::SeqCst);
  REFRESH.store(true, Ordering::SeqCst);
}

/// Starts (or keeps) the capture thread.
pub fn start(t: Vec<Target>) {
  set_targets(t);
  ENABLED.store(true, Ordering::SeqCst);
  if !RUNNING.swap(true, Ordering::SeqCst) {
    let spawned = std::thread::Builder::new().name("choc-gel".into()).spawn(run);
    if let Err(e) = spawned {
      RUNNING.store(false, Ordering::SeqCst);
      log::warn!("[gel] capture thread failed to start: {e}");
    }
  }
}

/// Stops the capture thread (it exits within a tick, releasing every buffer).
pub fn stop() {
  ENABLED.store(false, Ordering::SeqCst);
}

/// The capture thread, for `wake`.
static THREAD: Mutex<Option<std::thread::Thread>> = Mutex::new(None);

/// Cuts the loop's current sleep short (a window was just shown: its first frame should not wait
/// for the next tick).
pub fn wake() {
  if let Some(t) = THREAD.lock().unwrap().as_ref() {
    t.unpark();
  }
}

fn run() {
  *THREAD.lock().unwrap() = Some(std::thread::current());
  loop {
    capture_loop();
    RUNNING.store(false, Ordering::SeqCst);
    // `start` may have run between the loop seeing ENABLED == false and RUNNING going false.
    if !ENABLED.load(Ordering::SeqCst) || RUNNING.swap(true, Ordering::SeqCst) {
      return;
    }
  }
}

#[derive(Default)]
struct TargetState {
  visible: bool,
  /// Client rect in desktop coordinates (physical px).
  rect: Rect,
  /// Send the next frame even if its pixels hash the same as the last one.
  force: bool,
  next_poll: Option<Instant>,
  /// Polls in a row whose pixels did not change.
  unchanged: u32,
  hash: u64,
  /// Buffers, kept while the window is visible.
  dib: Option<Dib>,
  filter: Option<Box<Filter>>,
  /// The UI thread has not taken the last frame yet.
  in_flight: Arc<AtomicBool>,
}

/// Client rect (desktop px), DPI scale and monitor rect (desktop px) of a visible window.
type Placement = (Rect, f64, Rect);

/// Filter time statistics, logged with `--diag` (and in debug builds).
#[derive(Default)]
struct Stats {
  frames: u32,
  total: Duration,
  worst: Duration,
}

fn capture_loop() {
  let Some(screen) = Screen::new() else {
    log::warn!("[gel] no screen DC; gel disabled");
    while ENABLED.load(Ordering::SeqCst) {
      std::thread::sleep(Duration::from_millis(100));
    }
    return;
  };
  let mut states: HashMap<isize, TargetState> = HashMap::new();
  let mut stats: HashMap<Kind, Stats> = HashMap::new();
  let mut scratch = Vec::new();
  let mut failing = false;
  let log_stats = cfg!(debug_assertions) || crate::diag::enabled();
  let mut snap: Option<Snapshot> = None;

  while ENABLED.load(Ordering::SeqCst) {
    // Recording mode: the snapshot is taken while Choc's windows are still excluded from capture
    // (they become capturable only once `snapshot_ready` runs), so it is the bare desktop.
    let want_snap = SNAPSHOT.load(Ordering::SeqCst);
    if want_snap && snap.is_none() {
      snap = Snapshot::take(&screen);
      if snap.is_some() {
        REFRESH.store(true, Ordering::SeqCst);
        let _ = slint::invoke_from_event_loop(super::snapshot_ready);
      }
    } else if !want_snap && snap.is_some() {
      snap = None;
      REFRESH.store(true, Ordering::SeqCst);
    }
    let targets = TARGETS.lock().unwrap().clone();
    let force = REFRESH.swap(false, Ordering::SeqCst);
    let params = *PARAMS.lock().unwrap();
    let now = Instant::now();
    let mut wake = now + TICK;
    states.retain(|h, _| targets.iter().any(|t| t.hwnd == *h));
    for target in targets {
      let st = states.entry(target.hwnd).or_default();
      let Some((rect, scale, monitor)) = geometry(target.hwnd) else {
        if st.visible {
          // Hidden: free its buffers (they come back on the next show).
          *st = TargetState::default();
        }
        continue;
      };
      if !st.visible || st.rect != rect || force {
        st.visible = true;
        st.rect = rect;
        st.force = true;
        st.unchanged = 0;
        st.next_poll = None;
      }
      if st.next_poll.is_some_and(|t| now < t) || st.in_flight.load(Ordering::SeqCst) {
        continue;
      }
      let n = downscale_of(target.kind);
      let f = st.filter.get_or_insert_with(Default::default);
      // Still waiting for the snapshot: no frame from the live screen, which may show Choc.
      if want_snap && snap.is_none() {
        continue;
      }
      if !screen.capture_into(snap.as_ref(), &rect, &monitor, n, &mut st.dib, f, &mut scratch) {
        if !failing {
          log::warn!("[gel] screen copy failed (secure desktop or mode change); retrying");
          failing = true;
        }
        st.next_poll = Some(now + RETRY_DELAY);
        continue;
      }
      if failing {
        log::info!("[gel] screen copy recovered");
        failing = false;
      }
      let hash = hash(f.src());
      if hash == st.hash && !st.force {
        st.unchanged = st.unchanged.saturating_add(1);
        let backoff = if st.unchanged >= STATIC_POLLS { BACKOFF } else { 1 };
        let next = now + interval(target.kind) * backoff;
        st.next_poll = Some(next);
        wake = wake.min(next);
        continue;
      }
      st.hash = hash;
      st.force = false;
      st.unchanged = 0;
      let next = now + interval(target.kind);
      st.next_poll = Some(next);
      wake = wake.min(next);
      let t0 = Instant::now();
      let buf = f.run(region::px_per_css(scale, n), params);
      let spent = t0.elapsed();
      if log_stats {
        let s = stats.entry(target.kind).or_default();
        s.frames += 1;
        s.total += spent;
        s.worst = s.worst.max(spent);
        if s.frames == 150 {
          let (w, h) = f.size();
          log::debug!(
            "[gel] {:?} {w}x{h}: filter avg {:.2} ms, worst {:.2} ms over {} frames",
            target.kind,
            s.total.as_secs_f64() * 1000.0 / s.frames as f64,
            s.worst.as_secs_f64() * 1000.0,
            s.frames
          );
          *s = Stats::default();
        }
      }
      st.in_flight.store(true, Ordering::SeqCst);
      let flag = st.in_flight.clone();
      let hwnd = target.hwnd;
      let sent = slint::invoke_from_event_loop(move || {
        flag.store(false, Ordering::SeqCst);
        super::deliver(hwnd, buf);
      });
      if sent.is_err() {
        st.in_flight.store(false, Ordering::SeqCst);
      }
    }
    // `wake` (a popup was just shown) unparks early; a spurious wake-up only polls sooner.
    std::thread::park_timeout(wake.saturating_duration_since(Instant::now()));
  }
}

/// A fast hash of the downscaled capture (skips frames whose pixels did not change).
fn hash(bytes: &[u8]) -> u64 {
  let mut h: u64 = 0xcbf2_9ce4_8422_2325;
  let (chunks, rest) = bytes.as_chunks::<8>();
  for c in chunks {
    h = (h ^ u64::from_le_bytes(*c)).wrapping_mul(0x0000_0100_0000_01b3).rotate_left(29);
  }
  for &b in rest {
    h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
  }
  h
}

/// Client rect, DPI scale and monitor rect of a visible window; None when hidden.
fn geometry(h: isize) -> Option<Placement> {
  let hwnd = HWND(h as *mut _);
  unsafe {
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
      return None;
    }
    let mut rc = RECT::default();
    GetClientRect(hwnd, &mut rc).ok()?;
    let mut origin = POINT::default();
    if !ClientToScreen(hwnd, &mut origin).as_bool() || rc.right <= 0 || rc.bottom <= 0 {
      return None;
    }
    let dpi = GetDpiForWindow(hwnd);
    let scale = if dpi == 0 { 1.0 } else { dpi as f64 / 96.0 };
    let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(mon, &mut info).as_bool() {
      return None;
    }
    Some((
      Rect { left: origin.x, top: origin.y, right: origin.x + rc.right, bottom: origin.y + rc.bottom },
      scale,
      Rect::from(info.rcMonitor),
    ))
  }
}

/// The screen DC (the whole virtual desktop, as composed by DWM) and a memory DC to copy into.
struct Screen {
  screen: HDC,
  mem: HDC,
}

impl Screen {
  fn new() -> Option<Self> {
    unsafe {
      let screen = GetDC(None);
      if screen.is_invalid() {
        return None;
      }
      let mem = CreateCompatibleDC(Some(screen));
      if mem.is_invalid() {
        ReleaseDC(None, screen);
        return None;
      }
      Some(Self { screen, mem })
    }
  }

  /// Copies `r` (desktop px), cropped to its monitor, from the screen or from `snap`,
  /// box-downscales it by `n` and writes it as RGBA into the filter's input (resized to fit).
  /// `dib` is reused while the size holds.
  #[allow(clippy::too_many_arguments)]
  fn capture_into(
    &self,
    snap: Option<&Snapshot>,
    r: &Rect,
    monitor: &Rect,
    n: u32,
    dib: &mut Option<Dib>,
    f: &mut Filter,
    scratch: &mut Vec<u32>,
  ) -> bool {
    let local = region::to_local(r, (monitor.left, monitor.top));
    let Some(c) = region::crop(&local, monitor.width() as u32, monitor.height() as u32) else { return false };
    let (w, h) = (c.width() as u32, c.height() as u32);
    if dib.as_ref().is_none_or(|d| (d.w, d.h) != (w, h)) {
      *dib = None;
      *dib = Dib::new(self.mem, w, h);
    }
    let Some(d) = dib.as_ref() else { return false };
    unsafe {
      let old = SelectObject(self.mem, d.bmp.into());
      let (src, ox, oy) = snap.map_or((self.screen, 0, 0), |s| (s.dc, s.x, s.y));
      let (sx, sy) = (monitor.left + c.left - ox, monitor.top + c.top - oy);
      let ok = BitBlt(self.mem, 0, 0, w as i32, h as i32, Some(src), sx, sy, SRCCOPY).is_ok();
      SelectObject(self.mem, old);
      let _ = GdiFlush();
      if !ok {
        return false;
      }
      let (ow, oh) = region::downscaled(w, h, n);
      f.resize(ow, oh);
      let pitch = w as usize * 4;
      let src = std::slice::from_raw_parts(d.bits, pitch * h as usize);
      filter::downscale_bgra(src, pitch, w, h, n, f.src_mut(), scratch);
    }
    true
  }
}

impl Drop for Screen {
  fn drop(&mut self) {
    unsafe {
      let _ = DeleteDC(self.mem);
      ReleaseDC(None, self.screen);
    }
  }
}

/// A still copy of the whole virtual desktop (recording mode), selected into its own memory DC.
/// `x`, `y`: the virtual desktop's origin (desktop px, negative with a monitor left of or above
/// the primary one).
struct Snapshot {
  dc: HDC,
  old: windows::Win32::Graphics::Gdi::HGDIOBJ,
  _dib: Dib,
  x: i32,
  y: i32,
}

impl Snapshot {
  fn take(screen: &Screen) -> Option<Self> {
    use windows::Win32::UI::WindowsAndMessaging::{
      GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    unsafe {
      let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
      let (w, h) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
      if w <= 0 || h <= 0 {
        return None;
      }
      let dc = CreateCompatibleDC(Some(screen.screen));
      if dc.is_invalid() {
        return None;
      }
      let Some(dib) = Dib::new(dc, w as u32, h as u32) else {
        let _ = DeleteDC(dc);
        return None;
      };
      let old = SelectObject(dc, dib.bmp.into());
      if BitBlt(dc, 0, 0, w, h, Some(screen.screen), x, y, SRCCOPY).is_err() {
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        return None;
      }
      let _ = GdiFlush();
      Some(Self { dc, old, _dib: dib, x, y })
    }
  }
}

impl Drop for Snapshot {
  fn drop(&mut self) {
    unsafe {
      SelectObject(self.dc, self.old);
      let _ = DeleteDC(self.dc);
    }
  }
}

/// A top-down 32-bit DIB section (BGRA rows, `w * 4` bytes apart).
struct Dib {
  bmp: HBITMAP,
  bits: *const u8,
  w: u32,
  h: u32,
}

// The bitmap is owned by the capture thread's state and only used there.
unsafe impl Send for Dib {}

impl Dib {
  fn new(dc: HDC, w: u32, h: u32) -> Option<Self> {
    let bi = BITMAPINFO {
      bmiHeader: BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: -(h as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
      },
      ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let bmp = unsafe { CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
      unsafe {
        let _ = DeleteObject(bmp.into());
      }
      return None;
    }
    Some(Self { bmp, bits: bits as *const u8, w, h })
  }
}

impl Drop for Dib {
  fn drop(&mut self) {
    unsafe {
      let _ = DeleteObject(self.bmp.into());
    }
  }
}

#[cfg(test)]
mod tests {
  #[test]
  fn hash_tells_frames_apart() {
    let a = vec![7u8; 4003];
    let mut b = a.clone();
    assert_eq!(super::hash(&a), super::hash(&b));
    b[2001] = 8;
    assert_ne!(super::hash(&a), super::hash(&b));
    b[2001] = 7;
    b[4002] = 9;
    assert_ne!(super::hash(&a), super::hash(&b));
  }
}
