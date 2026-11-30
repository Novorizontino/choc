//! Gel material: streams what is behind each visible Choc window to that window as a small JPEG
//! (`backdrop` event, see `Backdrop` in src/shell.ts). The UI refracts and blurs it in CSS.
//!
//! Capture uses DXGI Desktop Duplication, one session per output that currently shows a visible
//! Choc window (secondary bars, popups opened on another monitor); a session is dropped a few
//! seconds after its output has nothing left to serve. While 'gel' is on, Choc windows carry `WDA_EXCLUDEFROMCAPTURE` (settings.rs), so the
//! duplicated image shows the desktop *under* them (Windows 10 2004+).
//!
//! Everything D3D/DXGI lives on one capture thread. `AcquireNextFrame` blocks until the screen
//! changes (or a short timeout used to notice windows being shown or moved), dirty rects tell
//! which targets are affected, and only those regions are copied to small CPU staging textures.
//!
//! Rough cost (1920x1080 at 100 %, 40 px bar): a bar frame is a 1920x40 crop, box-downscaled to
//! 960x20 RGB (57 KB), JPEG q70 ≈ 3-6 KB, ≈ 4-8 KB as a base64 data URL; encoding takes well
//! under 1 ms. At the 30 fps cap that is at most ~250 KB/s of IPC while the area under the bar
//! keeps changing (video behind it), and nothing at all while it is static: dirty rects that miss
//! every target cost one GPU CopyResource and a few rect tests. The notification center
//! (380x~1000) is ≈ 190x500 → ≈ 10-20 KB per frame, capped at 20 fps.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use windows::Win32::Foundation::{HMODULE, POINT, RECT};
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

/// Minimum time between two frames sent to the bar (~30 fps) and to a popup (~15 fps).
const BAR_INTERVAL: Duration = Duration::from_millis(33);
const POPUP_INTERVAL: Duration = Duration::from_millis(66);
/// Box-downscale factor of the captures: popups are big and blurred harder, so a coarser
/// frame looks the same and costs less to encode, send, decode and keep.
const BAR_DOWNSCALE: u32 = 2;
const POPUP_DOWNSCALE: u32 = 3;
/// Longest wait for a new desktop frame. Bounds how late we notice a window being shown, moved
/// or a `refresh_soon` request: 20 cheap wakeups per second when nothing changes.
const IDLE_TIMEOUT_MS: u32 = 50;
/// Wait before re-creating the duplication after it failed (secure desktop, fullscreen
/// exclusive app, mode change in progress).
const RETRY_DELAY: Duration = Duration::from_millis(500);
const JPEG_QUALITY: u8 = 70;

#[derive(Serialize, Clone)]
struct Backdrop {
  image: String,
  width: f64,
  height: f64,
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static REFRESH: AtomicBool = AtomicBool::new(false);
/// How long a duplication session is kept after its output stopped showing any Choc window.
const IDLE_OUTPUT_GRACE: Duration = Duration::from_secs(3);
/// (label, HWND) of every Choc window that may get a backdrop.
static TARGETS: LazyLock<Mutex<Vec<(String, isize)>>> = LazyLock::new(|| Mutex::new(Vec::new()));

fn collect_targets(app: &AppHandle) -> Vec<(String, isize)> {
  crate::settings::glass_windows(app)
    .into_iter()
    .filter_map(|w| Some((w.label().to_string(), w.hwnd().ok()?.0 as isize)))
    .collect()
}

/// Re-reads the window list (secondary bars created or destroyed). Cheap; main thread.
pub fn update_targets(app: &AppHandle) {
  *TARGETS.lock().unwrap() = collect_targets(app);
  REFRESH.store(true, Ordering::SeqCst);
}

/// Starts (or keeps) the capture service. Call with the gel material on.
pub fn start(app: &AppHandle) {
  *TARGETS.lock().unwrap() = collect_targets(app);
  REFRESH.store(true, Ordering::SeqCst);
  ENABLED.store(true, Ordering::SeqCst);
  if !RUNNING.swap(true, Ordering::SeqCst) {
    let spawned = std::thread::Builder::new().name("choc-backdrop".into()).spawn(run);
    if let Err(e) = spawned {
      RUNNING.store(false, Ordering::SeqCst);
      log::warn!("backdrop thread failed to start: {e}");
    }
  }
}

/// Stops the capture service (the thread exits within ~50 ms, releasing D3D).
pub fn stop() {
  ENABLED.store(false, Ordering::SeqCst);
}

/// Sends a fresh frame to every visible target soon, even if the pixels did not change (a window
/// was just shown, moved, resized, or the UI may have reset). Cheap; callable from any thread.
pub fn refresh_soon() {
  REFRESH.store(true, Ordering::SeqCst);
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
  /// Client rect in screen coordinates (physical px).
  rect: RECT,
  /// The area under it changed since the last frame sent.
  dirty: bool,
  /// Send the next frame even if its pixels hash the same as the last one.
  force: bool,
  last_sent: Option<Instant>,
  hash: u64,
}

fn interval(label: &str) -> Duration {
  if crate::appbar::is_bar_label(label) { BAR_INTERVAL } else { POPUP_INTERVAL }
}

fn downscale_of(label: &str) -> u32 {
  if crate::appbar::is_bar_label(label) { BAR_DOWNSCALE } else { POPUP_DOWNSCALE }
}

/// Client rect (screen px), DPI scale and monitor of a visible target.
type Placement = (RECT, f64, isize);

/// One output being duplicated (or waiting to be retried).
struct Output {
  dup: Option<Duplication>,
  retry_at: Instant,
  failing: bool,
  /// Last time a visible target was on this output.
  used_at: Instant,
  /// Changed areas of the last acquired frame (output coordinates).
  dirty: Vec<RECT>,
  /// The session was (re)created: every target on it needs a frame.
  fresh: bool,
}

fn capture_loop() {
  let mut states: HashMap<String, TargetState> = HashMap::new();
  let mut outputs: HashMap<isize, Output> = HashMap::new();
  // One D3D device per adapter, shared by the sessions of its outputs (a device costs MBs of
  // driver memory in our process).
  let mut devices: HashMap<i64, (ID3D11Device, ID3D11DeviceContext)> = HashMap::new();

  while ENABLED.load(Ordering::SeqCst) {
    // Where every visible target is, and which outputs that needs.
    let targets = TARGETS.lock().unwrap().clone();
    let now = Instant::now();
    let placed: Vec<(String, Option<Placement>)> =
      targets.into_iter().map(|(label, h)| (label, geometry(h))).collect();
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

    // (Re)open sessions that are due.
    for (&mon, o) in outputs.iter_mut() {
      if o.dup.is_some() || now < o.retry_at {
        continue;
      }
      match Duplication::open(mon, &mut devices) {
        Ok(d) => {
          if o.failing {
            log::info!("backdrop: desktop duplication recovered");
          }
          o.failing = false;
          o.fresh = true;
          o.dup = Some(d);
        }
        Err(e) => {
          if !o.failing {
            log::warn!("backdrop: desktop duplication unavailable: {e}");
          }
          o.failing = true;
          o.retry_at = now + RETRY_DELAY;
        }
      }
    }
    let open = outputs.values().filter(|o| o.dup.is_some()).count();
    if open == 0 {
      std::thread::sleep(Duration::from_millis(100));
      continue;
    }

    // Wake early when a throttled target is waiting for its next slot. With several outputs
    // the wait is split between them (each blocks in AcquireNextFrame).
    let timeout = states
      .iter()
      .filter(|(_, s)| s.visible && s.dirty)
      .filter_map(|(label, s)| s.last_sent.map(|t| interval(label).saturating_sub(now - t)))
      .map(|left| left.as_millis() as u32)
      .fold(IDLE_TIMEOUT_MS, u32::min)
      .max(1);
    let per_output = (timeout / open as u32).max(1);

    for o in outputs.values_mut() {
      o.dirty.clear();
      let Some(d) = o.dup.as_mut() else { continue };
      if let Err(e) = d.acquire(per_output, &mut o.dirty) {
        // DXGI_ERROR_ACCESS_LOST (mode change, secure desktop, fullscreen switch) or worse:
        // drop this session and re-create it after a short delay.
        log::info!("backdrop: duplication lost ({e}); re-creating");
        o.dup = None;
        o.failing = true;
        o.retry_at = Instant::now() + Duration::from_millis(200);
      }
    }

    let force = REFRESH.swap(false, Ordering::SeqCst);
    let now = Instant::now();
    states.retain(|label, _| placed.iter().any(|(l, _)| l == label));
    for (label, g) in placed {
      let st = states.entry(label.clone()).or_default();
      let Some((rect, scale, mon)) = g else {
        if st.visible {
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
      if !st.dirty {
        let local = d.to_local(&rect);
        st.dirty = o.dirty.iter().any(|r| intersects(r, &local));
      }
      if !st.dirty || !d.has_frame {
        continue;
      }
      if st.last_sent.is_some_and(|t| now - t < interval(&label)) {
        continue;
      }
      st.dirty = false;
      let Some((rgb, w, hgt)) = d.capture(&d.to_local(&rect), downscale_of(&label)) else { continue };
      let mut hasher = std::collections::hash_map::DefaultHasher::new();
      rgb.hash(&mut hasher);
      let hash = hasher.finish();
      if hash == st.hash && !st.force {
        continue;
      }
      st.hash = hash;
      st.force = false;
      st.last_sent = Some(now);
      let mut jpeg = Vec::with_capacity(8 * 1024);
      let encoder = jpeg_encoder::Encoder::new(&mut jpeg, JPEG_QUALITY);
      if let Err(e) = encoder.encode(&rgb, w as u16, hgt as u16, jpeg_encoder::ColorType::Rgb) {
        log::warn!("backdrop: jpeg encode failed: {e}");
        continue;
      }
      let image = format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(&jpeg));
      let payload = Backdrop {
        image,
        width: (rect.right - rect.left) as f64 / scale,
        height: (rect.bottom - rect.top) as f64 / scale,
      };
      if let Some(app) = crate::app() {
        let _ = app.emit_to(label.as_str(), "backdrop", payload);
      }
    }
    for o in outputs.values_mut() {
      // Only clear `fresh` once the session has a frame to serve.
      if o.dup.as_ref().is_some_and(|d| d.has_frame) {
        o.fresh = false;
      }
    }
  }
}

/// Client rect (screen, physical px), DPI scale and monitor of a visible window; None when hidden.
fn geometry(h: isize) -> Option<Placement> {
  let hwnd = crate::hwnd(h);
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
      RECT { left: origin.x, top: origin.y, right: origin.x + rc.right, bottom: origin.y + rc.bottom },
      scale,
      mon.0 as isize,
    ))
  }
}

fn intersects(a: &RECT, b: &RECT) -> bool {
  a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// One duplication session of an output, with a GPU copy of the latest desktop image
/// (so a window that appears while the screen is static still gets a frame).
struct Duplication {
  device: ID3D11Device,
  ctx: ID3D11DeviceContext,
  dup: IDXGIOutputDuplication,
  /// Top-left of the output in desktop coordinates.
  origin: (i32, i32),
  width: u32,
  height: u32,
  format: DXGI_FORMAT,
  /// Rotated outputs are not handled: we keep releasing frames but send nothing.
  rotated: bool,
  desk: Option<ID3D11Texture2D>,
  has_frame: bool,
  /// CPU-readable staging textures by size, reused across frames.
  staging: HashMap<(u32, u32), ID3D11Texture2D>,
  moves: Vec<DXGI_OUTDUPL_MOVE_RECT>,
  rects: Vec<RECT>,
}

impl Duplication {
  /// Duplicates one monitor's output, on the adapter that owns it (matters on hybrid GPU
  /// laptops: duplicating through another adapter fails).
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
          // DuplicateOutput1 asks DXGI for 8-bit BGRA even on an HDR desktop (it tone-maps);
          // plain DuplicateOutput would hand us FP16 there.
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
          });
        }
      }
      Err(windows::core::Error::empty())
    }
  }

  fn to_local(&self, r: &RECT) -> RECT {
    RECT {
      left: r.left - self.origin.0,
      top: r.top - self.origin.1,
      right: r.right - self.origin.0,
      bottom: r.bottom - self.origin.1,
    }
  }

  /// Waits up to `timeout` ms for a desktop update. On an image update, refreshes the GPU copy
  /// and appends the changed areas (output coordinates) to `dirty`. A timeout is Ok.
  fn acquire(&mut self, timeout: u32, dirty: &mut Vec<RECT>) -> windows::core::Result<()> {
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
    dirty: &mut Vec<RECT>,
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
    let full = RECT { left: 0, top: 0, right: self.width as i32, bottom: self.height as i32 };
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
  fn read_metadata(&mut self, total: u32, dirty: &mut Vec<RECT>) -> bool {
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
      dirty.extend(self.moves[..needed as usize / mv].iter().map(|m| m.DestinationRect));
      needed = 0;
      if self.dup.GetFrameDirtyRects((self.rects.len() * rc) as u32, self.rects.as_mut_ptr(), &mut needed).is_err() {
        return false;
      }
    }
    dirty.extend_from_slice(&self.rects[..needed as usize / rc]);
    true
  }

  /// Crops `r` (output coordinates) from the latest desktop image and box-downscales it by `n`.
  /// Returns RGB bytes and their size.
  fn capture(&mut self, r: &RECT, n: u32) -> Option<(Vec<u8>, u32, u32)> {
    if self.rotated || !self.has_frame {
      return None;
    }
    if self.format != DXGI_FORMAT_B8G8R8A8_UNORM && self.format != DXGI_FORMAT_B8G8R8A8_UNORM_SRGB {
      return None;
    }
    let left = r.left.clamp(0, self.width as i32) as u32;
    let top = r.top.clamp(0, self.height as i32) as u32;
    let right = r.right.clamp(0, self.width as i32) as u32;
    let bottom = r.bottom.clamp(0, self.height as i32) as u32;
    if right <= left || bottom <= top {
      return None;
    }
    let (w, h) = (right - left, bottom - top);
    let desk = self.desk.clone()?;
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
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut t)) }.ok()?;
        let t = t?;
        self.staging.insert((w, h), t.clone());
        t
      }
    };
    let bx = D3D11_BOX { left, top, front: 0, right, bottom, back: 1 };
    unsafe {
      self.ctx.CopySubresourceRegion(&staging, 0, 0, 0, 0, &desk, 0, Some(&bx));
      let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
      self.ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).ok()?;
      let pitch = mapped.RowPitch as usize;
      let src = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h as usize);
      let out = downscale(src, pitch, w, h, n);
      self.ctx.Unmap(&staging, 0);
      Some(out)
    }
  }
}

/// `n`x box downscale of BGRA rows into packed RGB (at least 1x1; a partial last block
/// averages the pixels it has).
fn downscale(src: &[u8], pitch: usize, w: u32, h: u32, n: u32) -> (Vec<u8>, u32, u32) {
  let n = n.max(1);
  let (ow, oh) = (w.div_ceil(n).max(1), h.div_ceil(n).max(1));
  let mut out = Vec::with_capacity((ow * oh * 3) as usize);
  let mut row = vec![0u32; ow as usize * 3];
  let mut counts = vec![0u32; ow as usize];
  for oy in 0..oh {
    row.iter_mut().for_each(|v| *v = 0);
    counts.iter_mut().for_each(|v| *v = 0);
    for y in (oy * n)..((oy + 1) * n).min(h) {
      let line = &src[y as usize * pitch..];
      for x in 0..w {
        let o = (x / n) as usize;
        let p = x as usize * 4;
        row[o * 3] += line[p + 2] as u32;
        row[o * 3 + 1] += line[p + 1] as u32;
        row[o * 3 + 2] += line[p] as u32;
        counts[o] += 1;
      }
    }
    for (o, &c) in counts.iter().enumerate() {
      let c = c.max(1);
      for k in 0..3 {
        out.push(((row[o * 3 + k] + c / 2) / c) as u8);
      }
    }
  }
  (out, ow, oh)
}
