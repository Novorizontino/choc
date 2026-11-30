//! The gel's capture thread: DXGI Desktop Duplication (ported from src-tauri/src/backdrop.rs,
//! minus the JPEG round trip). One session per output that shows a visible gel window; a session
//! is dropped a few seconds after its output has nothing left to serve, and the whole thread
//! exits when the material changes. Gel windows carry `WDA_EXCLUDEFROMCAPTURE`, so the
//! duplicated image is the desktop *under* them.
//!
//! `AcquireNextFrame` blocks until the screen changes (or a short timeout used to notice windows
//! being shown or moved); dirty rects tell which windows are affected, and only those regions
//! are copied to small CPU staging textures, box-downscaled, filtered (filter.rs) and handed to
//! the UI thread as a pixel buffer. A window whose previous frame the UI has not taken yet is
//! skipped (it stays dirty), so frames never pile up in the event loop.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HMODULE, HWND, POINT, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
  D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
  D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device,
  ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
  DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_MODE_ROTATION_IDENTITY,
  DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
  CreateDXGIFactory1, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT, IDXGIFactory1,
  IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{ClientToScreen, HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsIconic, IsWindowVisible};
use windows::core::Interface;

use super::filter::{self, Filter, Params};
use super::region::{self, Rect};
use super::{Kind, Target};

/// Minimum time between two frames for a bar (~30 fps) and for a popup or the settings window
/// (~15 fps: a frame repaints the whole window in the software renderer).
const BAR_INTERVAL: Duration = Duration::from_millis(33);
const PANEL_INTERVAL: Duration = Duration::from_millis(66);
/// Box-downscale of the capture before filtering: popups are big and blurred harder, so a
/// coarser buffer looks the same once stretched.
const BAR_DOWNSCALE: u32 = 2;
const PANEL_DOWNSCALE: u32 = 3;
/// Longest wait for a new desktop frame: bounds how late a window being shown or moved is
/// noticed (20 cheap wakeups per second when nothing changes).
const IDLE_TIMEOUT_MS: u32 = 50;
/// Wait before re-creating a duplication that failed (secure desktop, fullscreen exclusive app,
/// mode change in progress).
const RETRY_DELAY: Duration = Duration::from_millis(500);
/// How long a duplication session is kept after its output stopped showing any gel window.
const IDLE_OUTPUT_GRACE: Duration = Duration::from_secs(3);

static ENABLED: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static REFRESH: AtomicBool = AtomicBool::new(false);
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

/// Starts (or keeps) the capture thread.
pub fn start(t: Vec<Target>) {
  set_targets(t);
  ENABLED.store(true, Ordering::SeqCst);
  if !RUNNING.swap(true, Ordering::SeqCst) {
    let spawned = std::thread::Builder::new().name("choc-gel".into()).spawn(run);
    if let Err(e) = spawned {
      RUNNING.store(false, Ordering::SeqCst);
      eprintln!("[gel] capture thread failed to start: {e}");
    }
  }
}

/// Stops the capture thread (it exits within ~50 ms, releasing D3D and every buffer).
pub fn stop() {
  ENABLED.store(false, Ordering::SeqCst);
}

fn run() {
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
  /// The area under it changed since the last frame sent.
  dirty: bool,
  /// Send the next frame even if its pixels hash the same as the last one.
  force: bool,
  last_sent: Option<Instant>,
  hash: u64,
  /// Buffers, kept while the window is visible.
  filter: Option<Box<Filter>>,
  /// The UI thread has not taken the last frame yet.
  in_flight: Arc<AtomicBool>,
}

/// Client rect (desktop px), DPI scale and monitor of a visible window.
type Placement = (Rect, f64, isize);

struct Output {
  dup: Option<Duplication>,
  retry_at: Instant,
  failing: bool,
  /// Last time a visible target was on this output.
  used_at: Instant,
  /// Changed areas of the last acquired frame (output coordinates).
  dirty: Vec<Rect>,
  /// The session was (re)created: every target on it needs a frame.
  fresh: bool,
}

/// Filter time statistics, logged with `--diag` (and in debug builds).
#[derive(Default)]
struct Stats {
  frames: u32,
  total: Duration,
  worst: Duration,
}

fn capture_loop() {
  let mut states: HashMap<isize, TargetState> = HashMap::new();
  let mut outputs: HashMap<isize, Output> = HashMap::new();
  // One D3D device per adapter, shared by the sessions of its outputs.
  let mut devices: HashMap<i64, (ID3D11Device, ID3D11DeviceContext)> = HashMap::new();
  let mut stats: HashMap<Kind, Stats> = HashMap::new();
  let log_stats = cfg!(debug_assertions) || crate::diag::enabled();

  while ENABLED.load(Ordering::SeqCst) {
    let targets = TARGETS.lock().unwrap().clone();
    let now = Instant::now();
    let placed: Vec<(Target, Option<Placement>)> = targets.into_iter().map(|t| (t, geometry(t.hwnd))).collect();
    for (_, g) in &placed {
      if let Some((_, _, mon)) = g {
        outputs
          .entry(*mon)
          .or_insert_with(|| Output {
            dup: None,
            retry_at: now,
            failing: false,
            used_at: now,
            dirty: Vec::new(),
            fresh: false,
          })
          .used_at = now;
      }
    }
    outputs.retain(|_, o| now - o.used_at < IDLE_OUTPUT_GRACE);
    if outputs.is_empty() {
      devices.clear();
    }

    for (&mon, o) in outputs.iter_mut() {
      if o.dup.is_some() || now < o.retry_at {
        continue;
      }
      match Duplication::open(mon, &mut devices) {
        Ok(d) => {
          if o.failing {
            eprintln!("[gel] desktop duplication recovered");
          }
          o.failing = false;
          o.fresh = true;
          o.dup = Some(d);
        }
        Err(e) => {
          if !o.failing {
            eprintln!("[gel] desktop duplication unavailable: {e}");
          }
          o.failing = true;
          o.retry_at = now + RETRY_DELAY;
        }
      }
    }
    let open = outputs.values().filter(|o| o.dup.is_some()).count();
    if open == 0 {
      states.clear();
      std::thread::sleep(Duration::from_millis(100));
      continue;
    }

    // Wake early when a throttled target waits for its next slot. With several outputs the
    // wait is split between them (each blocks in AcquireNextFrame).
    let timeout = placed
      .iter()
      .filter_map(|(t, _)| {
        let s = states.get(&t.hwnd)?;
        (s.visible && s.dirty).then_some(())?;
        s.last_sent.map(|at| interval(t.kind).saturating_sub(now - at))
      })
      .map(|left| left.as_millis() as u32)
      .fold(IDLE_TIMEOUT_MS, u32::min)
      .max(1);
    let per_output = (timeout / open as u32).max(1);

    for o in outputs.values_mut() {
      o.dirty.clear();
      let Some(d) = o.dup.as_mut() else { continue };
      if let Err(e) = d.acquire(per_output, &mut o.dirty) {
        // DXGI_ERROR_ACCESS_LOST (mode change, secure desktop, fullscreen switch) or worse.
        eprintln!("[gel] duplication lost ({e}); re-creating");
        o.dup = None;
        o.failing = true;
        o.retry_at = Instant::now() + Duration::from_millis(200);
      }
    }

    let force = REFRESH.swap(false, Ordering::SeqCst);
    let params = *PARAMS.lock().unwrap();
    let now = Instant::now();
    states.retain(|h, _| placed.iter().any(|(t, _)| t.hwnd == *h));
    for (target, g) in placed {
      let st = states.entry(target.hwnd).or_default();
      let Some((rect, scale, mon)) = g else {
        if st.visible {
          // Hidden: free its buffers (they come back on the next show).
          *st = TargetState::default();
        }
        continue;
      };
      let Some(o) = outputs.get_mut(&mon) else { continue };
      if !st.visible || st.rect != rect || force || o.fresh {
        st.visible = true;
        st.rect = rect;
        st.dirty = true;
        st.force = true;
      }
      let Some(d) = o.dup.as_mut() else { continue };
      let local = region::to_local(&rect, d.origin);
      if !st.dirty {
        st.dirty = o.dirty.iter().any(|r| r.intersects(&local));
      }
      if !st.dirty || !d.has_frame || st.in_flight.load(Ordering::SeqCst) {
        continue;
      }
      if st.last_sent.is_some_and(|t| now - t < interval(target.kind)) {
        continue;
      }
      st.dirty = false;
      let n = downscale_of(target.kind);
      let f = st.filter.get_or_insert_with(Default::default);
      if !d.capture_into(&local, n, f) {
        continue;
      }
      let hash = hash(f.src());
      if hash == st.hash && !st.force {
        continue;
      }
      st.hash = hash;
      st.force = false;
      st.last_sent = Some(now);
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
          eprintln!(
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
    for o in outputs.values_mut() {
      if o.dup.as_ref().is_some_and(|d| d.has_frame) {
        o.fresh = false;
      }
    }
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

/// Client rect (desktop px), DPI scale and monitor of a visible window; None when hidden.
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
    Some((
      Rect { left: origin.x, top: origin.y, right: origin.x + rc.right, bottom: origin.y + rc.bottom },
      scale,
      mon.0 as isize,
    ))
  }
}

/// One duplication session of an output, with a GPU copy of the latest desktop image (so a
/// window that appears while the screen is static still gets a frame).
struct Duplication {
  device: ID3D11Device,
  ctx: ID3D11DeviceContext,
  dup: IDXGIOutputDuplication,
  /// Top-left of the output in desktop coordinates.
  origin: (i32, i32),
  width: u32,
  height: u32,
  format: DXGI_FORMAT,
  /// Rotated outputs are not handled: frames are released but nothing is sent.
  rotated: bool,
  desk: Option<ID3D11Texture2D>,
  has_frame: bool,
  /// CPU-readable staging textures by size, reused across frames.
  staging: HashMap<(u32, u32), ID3D11Texture2D>,
  moves: Vec<DXGI_OUTDUPL_MOVE_RECT>,
  rects: Vec<RECT>,
  /// Row accumulators of the downscale.
  scratch: Vec<u32>,
}

impl Duplication {
  /// Duplicates one monitor's output, on the adapter that owns it (hybrid GPU laptops:
  /// duplicating through another adapter fails).
  fn open(
    monitor: isize,
    devices: &mut HashMap<i64, (ID3D11Device, ID3D11DeviceContext)>,
  ) -> windows::core::Result<Self> {
    unsafe {
      let target = HMONITOR(monitor as *mut _);
      let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
      let mut i = 0;
      while let Ok(adapter) = factory.EnumAdapters1(i) {
        i += 1;
        let mut j = 0;
        while let Ok(output) = adapter.EnumOutputs(j) {
          j += 1;
          let desc = output.GetDesc()?;
          if desc.Monitor != target {
            continue;
          }
          let luid = adapter.GetDesc1()?.AdapterLuid;
          let key = ((luid.HighPart as i64) << 32) | luid.LowPart as i64;
          let (device, ctx) = match devices.get(&key) {
            Some(pair) => pair.clone(),
            None => {
              let mut device = None;
              let mut ctx = None;
              D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
              )?;
              let (Some(device), Some(ctx)) = (device, ctx) else { return Err(windows::core::Error::empty()) };
              devices.insert(key, (device.clone(), ctx.clone()));
              (device, ctx)
            }
          };
          // DuplicateOutput1 asks for 8-bit BGRA even on an HDR desktop (DXGI tone-maps).
          let dup = match output.cast::<IDXGIOutput5>() {
            Ok(o5) => match o5.DuplicateOutput1(&device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) {
              Ok(d) => d,
              Err(_) => output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?,
            },
            Err(_) => output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?,
          };
          let dd = dup.GetDesc();
          let rc = desc.DesktopCoordinates;
          return Ok(Self {
            device,
            ctx,
            dup,
            origin: (rc.left, rc.top),
            width: dd.ModeDesc.Width,
            height: dd.ModeDesc.Height,
            format: dd.ModeDesc.Format,
            rotated: dd.Rotation != DXGI_MODE_ROTATION_IDENTITY && dd.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED,
            desk: None,
            has_frame: false,
            staging: HashMap::new(),
            moves: Vec::new(),
            rects: Vec::new(),
            scratch: Vec::new(),
          });
        }
      }
      Err(windows::core::Error::empty())
    }
  }

  /// Waits up to `timeout` ms for a desktop update. On an image update, refreshes the GPU copy
  /// and appends the changed areas (output coordinates) to `dirty`. A timeout is Ok.
  fn acquire(&mut self, timeout: u32, dirty: &mut Vec<Rect>) -> windows::core::Result<()> {
    let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
    let mut resource: Option<IDXGIResource> = None;
    match unsafe { self.dup.AcquireNextFrame(timeout, &mut info, &mut resource) } {
      Ok(()) => {}
      Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(()),
      Err(e) => return Err(e),
    }
    let result = self.take_frame(&info, resource, dirty);
    let released = unsafe { self.dup.ReleaseFrame() };
    result.and(released)
  }

  fn take_frame(
    &mut self,
    info: &DXGI_OUTDUPL_FRAME_INFO,
    resource: Option<IDXGIResource>,
    dirty: &mut Vec<Rect>,
  ) -> windows::core::Result<()> {
    // LastPresentTime == 0: only the mouse pointer changed (not part of the image).
    if info.LastPresentTime == 0 || info.AccumulatedFrames == 0 {
      return Ok(());
    }
    let Some(resource) = resource else { return Ok(()) };
    let tex: ID3D11Texture2D = resource.cast()?;
    unsafe {
      if self.desk.is_none() {
        let desc = D3D11_TEXTURE2D_DESC {
          Width: self.width,
          Height: self.height,
          MipLevels: 1,
          ArraySize: 1,
          Format: self.format,
          SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
          Usage: D3D11_USAGE_DEFAULT,
          BindFlags: 0,
          CPUAccessFlags: 0,
          MiscFlags: 0,
        };
        let mut t = None;
        self.device.CreateTexture2D(&desc, None, Some(&mut t))?;
        self.desk = t;
      }
      let Some(desk) = self.desk.as_ref() else { return Ok(()) };
      self.ctx.CopyResource(desk, &tex);
    }
    let full = Rect { left: 0, top: 0, right: self.width as i32, bottom: self.height as i32 };
    if !self.has_frame {
      self.has_frame = true;
      dirty.push(full);
      return Ok(());
    }
    if !self.read_metadata(info.TotalMetadataBufferSize, dirty) {
      dirty.push(full);
    }
    Ok(())
  }

  /// Appends move destinations and dirty rects. False if the metadata could not be read.
  fn read_metadata(&mut self, total: u32, dirty: &mut Vec<Rect>) -> bool {
    if total == 0 {
      return true;
    }
    let mv = size_of::<DXGI_OUTDUPL_MOVE_RECT>();
    let rc = size_of::<RECT>();
    self.moves.resize(total as usize / mv + 1, DXGI_OUTDUPL_MOVE_RECT::default());
    self.rects.resize(total as usize / rc + 1, RECT::default());
    let mut needed = 0u32;
    unsafe {
      if self.dup.GetFrameMoveRects((self.moves.len() * mv) as u32, self.moves.as_mut_ptr(), &mut needed).is_err() {
        return false;
      }
      dirty.extend(self.moves[..needed as usize / mv].iter().map(|m| Rect::from(m.DestinationRect)));
      needed = 0;
      if self.dup.GetFrameDirtyRects((self.rects.len() * rc) as u32, self.rects.as_mut_ptr(), &mut needed).is_err() {
        return false;
      }
    }
    dirty.extend(self.rects[..needed as usize / rc].iter().map(|&r| Rect::from(r)));
    true
  }

  /// Crops `r` (output coordinates) from the latest desktop image, box-downscales it by `n` and
  /// writes it as RGBA into the filter's input (resized to fit). False when there is nothing.
  fn capture_into(&mut self, r: &Rect, n: u32, f: &mut Filter) -> bool {
    if self.rotated || !self.has_frame {
      return false;
    }
    if self.format != DXGI_FORMAT_B8G8R8A8_UNORM && self.format != DXGI_FORMAT_B8G8R8A8_UNORM_SRGB {
      return false;
    }
    let Some(c) = region::crop(r, self.width, self.height) else { return false };
    let (w, h) = (c.width() as u32, c.height() as u32);
    let Some(desk) = self.desk.clone() else { return false };
    if self.staging.len() > 8 && !self.staging.contains_key(&(w, h)) {
      self.staging.clear();
    }
    let staging = match self.staging.get(&(w, h)) {
      Some(t) => t.clone(),
      None => {
        let desc = D3D11_TEXTURE2D_DESC {
          Width: w,
          Height: h,
          MipLevels: 1,
          ArraySize: 1,
          Format: self.format,
          SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
          Usage: D3D11_USAGE_STAGING,
          BindFlags: 0,
          CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
          MiscFlags: 0,
        };
        let mut t = None;
        if unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut t)) }.is_err() {
          return false;
        }
        let Some(t) = t else { return false };
        self.staging.insert((w, h), t.clone());
        t
      }
    };
    let bx = D3D11_BOX { left: c.left as u32, top: c.top as u32, front: 0, right: c.right as u32, bottom: c.bottom as u32, back: 1 };
    let (ow, oh) = region::downscaled(w, h, n);
    f.resize(ow, oh);
    unsafe {
      self.ctx.CopySubresourceRegion(&staging, 0, 0, 0, 0, &desk, 0, Some(&bx));
      let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
      if self.ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).is_err() {
        return false;
      }
      let pitch = mapped.RowPitch as usize;
      let src = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h as usize);
      filter::downscale_bgra(src, pitch, w, h, n, f.src_mut(), &mut self.scratch);
      self.ctx.Unmap(&staging, 0);
    }
    true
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
