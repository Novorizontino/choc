//! The gel image filter, a CPU port of the web's `#choc-gel-layer` SVG filter
//! (src/GelBackdrop.tsx), run on the downscaled capture:
//!
//! ```text
//! feGaussianBlur σ = gelBlur * 3                      (pre)
//! feTurbulence fractalNoise 0.006 0.009, 2 octaves, seed 11
//! feDisplacementMap scale = gelRefraction * 60, R → x, G → y
//! feGaussianBlur σ = gelBlur * 14                     (post)
//! feColorMatrix saturate 1.9
//! ```
//!
//! Parameters are in CSS px, as on the web; `px` (buffer px per CSS px) converts them. Blurs are
//! three box blurs (the approximation browsers use too), edges duplicated (`edgeMode="duplicate"`).
//! The displacement is a precomputed index map (rebuilt only when the size, scale or a slider
//! changes), so a frame is: pre blur, one gather, post blur, saturate into the output buffer.
//! The noise's own `feGaussianBlur σ=3` is left out: at 111-166 px per noise cycle it changes
//! the field by well under a pixel of displacement. Every buffer is reused between frames.

use slint::{Rgba8Pixel, SharedPixelBuffer};

use super::noise;

/// Displacement in CSS px at gelRefraction = 1 (MAX_SCALE in GelBackdrop.tsx).
pub const MAX_SCALE: f32 = 60.0;
/// Gaussian σ in CSS px at gelBlur = 1, before and after the displacement.
pub const PRE_BLUR: f32 = 3.0;
pub const POST_BLUR: f32 = 14.0;
/// `feColorMatrix type="saturate"`.
pub const SATURATION: f32 = 1.9;
/// feTurbulence of the web filter.
pub const NOISE_FREQ: (f64, f64) = (0.006, 0.009);
pub const NOISE_OCTAVES: u32 = 2;

/// The two gel sliders (0..1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
  pub refraction: f32,
  pub blur: f32,
}

impl Params {
  fn clamped(self) -> Self {
    Params { refraction: self.refraction.clamp(0.0, 1.0), blur: self.blur.clamp(0.0, 1.0) }
  }
  /// The web layer reaches past the window by this much (CSS px), which shifts the noise.
  fn pad(self) -> f32 {
    let scale = self.refraction * MAX_SCALE;
    (scale / 2.0 + 3.0 * self.blur * (PRE_BLUR + POST_BLUR)).ceil() + 16.0
  }
}

/// Per-window filter state: the input (written by the capture), scratch, the displacement map
/// and two output buffers used in turn (the UI holds one while the next is written).
pub struct Filter {
  w: usize,
  h: usize,
  /// RGBA input, `w * h * 4`. Alpha is ignored.
  src: Vec<u8>,
  work: Vec<u8>,
  acc: Vec<u32>,
  map: Vec<u32>,
  map_key: Option<(usize, usize, u32, u32, u32)>,
  outs: Vec<SharedPixelBuffer<Rgba8Pixel>>,
  next: usize,
}

impl Default for Filter {
  fn default() -> Self {
    Self::new()
  }
}

impl Filter {
  pub fn new() -> Self {
    Filter {
      w: 0,
      h: 0,
      src: Vec::new(),
      work: Vec::new(),
      acc: Vec::new(),
      map: Vec::new(),
      map_key: None,
      outs: Vec::new(),
      next: 0,
    }
  }

  /// Sets the buffer size; reallocates only when it changes.
  pub fn resize(&mut self, w: u32, h: u32) {
    let (w, h) = (w.max(1) as usize, h.max(1) as usize);
    if (w, h) == (self.w, self.h) {
      return;
    }
    self.w = w;
    self.h = h;
    self.src = vec![0; w * h * 4];
    self.work = vec![0; w * h * 4];
    self.acc = vec![0; w * 3];
    self.map_key = None;
    self.outs = (0..2).map(|_| SharedPixelBuffer::new(w as u32, h as u32)).collect();
    self.next = 0;
  }

  pub fn size(&self) -> (u32, u32) {
    (self.w as u32, self.h as u32)
  }

  /// The RGBA input to fill (after `resize`).
  pub fn src_mut(&mut self) -> &mut [u8] {
    &mut self.src
  }

  pub fn src(&self) -> &[u8] {
    &self.src
  }

  /// Filters the input with `p` at `px` buffer px per CSS px. Returns the output (a cheap
  /// handle to one of the two reused buffers). The input is consumed (used as scratch).
  pub fn run(&mut self, px: f32, p: Params) -> SharedPixelBuffer<Rgba8Pixel> {
    let p = p.clamped();
    let (w, h) = (self.w, self.h);
    let key = (w, h, px.to_bits(), p.refraction.to_bits(), p.blur.to_bits());
    if self.map_key != Some(key) {
      build_map(&mut self.map, w, h, px, p.refraction * MAX_SCALE, p.pad());
      self.map_key = Some(key);
    }
    gaussian(&mut self.src, &mut self.work, &mut self.acc, w, h, p.blur * PRE_BLUR * px);
    for (i, &s) in self.map.iter().enumerate() {
      let s = s as usize * 4;
      self.work[i * 4..i * 4 + 4].copy_from_slice(&self.src[s..s + 4]);
    }
    gaussian(&mut self.work, &mut self.src, &mut self.acc, w, h, p.blur * POST_BLUR * px);
    let i = self.next;
    self.next = (i + 1) % self.outs.len();
    let out = &mut self.outs[i];
    // Copy-on-write: if the UI still holds this buffer (it should not: it got the other one
    // since), this allocates once instead of racing.
    saturate(&self.work, out.make_mut_bytes(), SATURATION);
    out.clone()
  }
}

/// `n`x box downscale of BGRA rows (`pitch` bytes apart) into packed RGBA; `scratch` is reused.
/// `dst` must hold `downscaled(w, h, n)` pixels.
pub fn downscale_bgra(src: &[u8], pitch: usize, w: u32, h: u32, n: u32, dst: &mut [u8], scratch: &mut Vec<u32>) {
  let n = n.max(1) as usize;
  let (w, h) = (w as usize, h as usize);
  let ow = w.div_ceil(n);
  let oh = h.div_ceil(n);
  scratch.clear();
  scratch.resize(ow * 4, 0);
  for oy in 0..oh {
    scratch.iter_mut().for_each(|v| *v = 0);
    let y0 = oy * n;
    let y1 = ((oy + 1) * n).min(h);
    for y in y0..y1 {
      let line = &src[y * pitch..y * pitch + w * 4];
      for (x, p) in line.as_chunks::<4>().0.iter().enumerate() {
        let o = (x / n) * 4;
        scratch[o] += p[2] as u32;
        scratch[o + 1] += p[1] as u32;
        scratch[o + 2] += p[0] as u32;
        scratch[o + 3] += 1;
      }
    }
    let row = &mut dst[oy * ow * 4..(oy + 1) * ow * 4];
    for (o, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
      let c = scratch[o * 4 + 3].max(1);
      for k in 0..3 {
        px[k] = ((scratch[o * 4 + k] + c / 2) / c) as u8;
      }
      px[3] = 255;
    }
  }
}

/// Box radii of three box blurs whose sum approximates a gaussian of `sigma` (px).
pub fn box_radii(sigma: f32) -> [usize; 3] {
  if sigma < 0.5 {
    return [0; 3];
  }
  let n = 3.0f32;
  let ideal = (12.0 * sigma * sigma / n + 1.0).sqrt();
  let mut wl = ideal.floor() as i32;
  if wl % 2 == 0 {
    wl -= 1;
  }
  let wu = wl + 2;
  let m = ((12.0 * sigma * sigma - n * (wl * wl) as f32 - 4.0 * n * wl as f32 - 3.0 * n) / (-4.0 * wl as f32 - 4.0))
    .round() as i32;
  let mut out = [0; 3];
  for (i, r) in out.iter_mut().enumerate() {
    let size = if (i as i32) < m { wl } else { wu };
    *r = ((size.max(1) - 1) / 2) as usize;
  }
  out
}

/// Gaussian blur of `buf` in place (`scratch` same size, `acc` w * 3).
pub fn gaussian(buf: &mut [u8], scratch: &mut [u8], acc: &mut [u32], w: usize, h: usize, sigma: f32) {
  for r in box_radii(sigma) {
    if r > 0 {
      box_h(buf, scratch, w, h, r);
      box_v(scratch, buf, acc, w, h, r);
    }
  }
}

/// 32.32 fixed-point reciprocal of the box size: `(sum * inv) >> 32` ≈ sum / d, rounded.
fn recip(d: usize) -> u64 {
  ((1u64 << 32) + d as u64 / 2) / d as u64
}

#[inline]
fn div(sum: u32, inv: u64) -> u8 {
  ((sum as u64 * inv + (1 << 31)) >> 32).min(255) as u8
}

/// Horizontal box blur of radius `r`, RGB only (alpha set to 255), edges duplicated.
pub fn box_h(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
  let inv = recip(2 * r + 1);
  let last = w as isize - 1;
  let at = |i: isize| i.clamp(0, last) as usize * 4;
  for y in 0..h {
    let row = &src[y * w * 4..(y + 1) * w * 4];
    let out = &mut dst[y * w * 4..(y + 1) * w * 4];
    let mut s = [0u32; 3];
    for k in -(r as isize)..=(r as isize) {
      let p = at(k);
      for c in 0..3 {
        s[c] += row[p + c] as u32;
      }
    }
    for x in 0..w {
      let o = x * 4;
      for c in 0..3 {
        out[o + c] = div(s[c], inv);
      }
      out[o + 3] = 255;
      let add = at(x as isize + r as isize + 1);
      let sub = at(x as isize - r as isize);
      for c in 0..3 {
        s[c] = s[c] + row[add + c] as u32 - row[sub + c] as u32;
      }
    }
  }
}

/// Vertical box blur of radius `r`, row by row with one running sum per column (cache
/// friendly), edges duplicated.
pub fn box_v(src: &[u8], dst: &mut [u8], acc: &mut [u32], w: usize, h: usize, r: usize) {
  let inv = recip(2 * r + 1);
  let row = |y: usize| &src[y * w * 4..(y + 1) * w * 4];
  let first = row(0);
  for x in 0..w {
    for c in 0..3 {
      acc[x * 3 + c] = (r as u32 + 1) * first[x * 4 + c] as u32;
    }
  }
  for k in 1..=r {
    let line = row(k.min(h - 1));
    for x in 0..w {
      for c in 0..3 {
        acc[x * 3 + c] += line[x * 4 + c] as u32;
      }
    }
  }
  for y in 0..h {
    let out = &mut dst[y * w * 4..(y + 1) * w * 4];
    for x in 0..w {
      for c in 0..3 {
        out[x * 4 + c] = div(acc[x * 3 + c], inv);
      }
      out[x * 4 + 3] = 255;
    }
    let add = row((y + r + 1).min(h - 1));
    let sub = row(y.saturating_sub(r));
    for x in 0..w {
      for c in 0..3 {
        acc[x * 3 + c] = acc[x * 3 + c] + add[x * 4 + c] as u32 - sub[x * 4 + c] as u32;
      }
    }
  }
}

/// `feColorMatrix type="saturate"` coefficients in 20.12 fixed point; each row sums to exactly
/// 4096, so grays stay gray.
pub fn saturate_matrix(s: f32) -> [[i32; 3]; 3] {
  let m = [
    [0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s],
    [0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s],
    [0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s],
  ];
  let mut out = [[0i32; 3]; 3];
  for (i, row) in m.iter().enumerate() {
    let a = (row[0] * 4096.0).round() as i32;
    let b = (row[1] * 4096.0).round() as i32;
    out[i] = [a, b, 4096 - a - b];
  }
  out
}

/// Saturates RGBA `src` into `dst` (opaque).
pub fn saturate(src: &[u8], dst: &mut [u8], s: f32) {
  let m = saturate_matrix(s);
  for (i, o) in src.as_chunks::<4>().0.iter().zip(dst.as_chunks_mut::<4>().0.iter_mut()) {
    let (r, g, b) = (i[0] as i32, i[1] as i32, i[2] as i32);
    for k in 0..3 {
      let v = (m[k][0] * r + m[k][1] * g + m[k][2] * b + 2048) >> 12;
      o[k] = v.clamp(0, 255) as u8;
    }
    o[3] = 255;
  }
}

/// The displacement as a source index per output pixel: `P'(x, y) = P(x + scale * (R - .5),
/// y + scale * (G - .5))` with R, G the noise at the pixel's CSS position (shifted by the web
/// layer's `pad`), clamped to the buffer (edge duplicate).
pub fn build_map(map: &mut Vec<u32>, w: usize, h: usize, px: f32, scale_css: f32, pad_css: f32) {
  map.clear();
  map.reserve(w * h);
  let lattice = noise::web();
  let px = px.max(1e-3) as f64;
  let pad = pad_css as f64;
  let k = scale_css as f64 * px;
  for y in 0..h {
    let cy = (y as f64 + 0.5) / px + pad;
    for x in 0..w {
      if k == 0.0 {
        map.push((y * w + x) as u32);
        continue;
      }
      let cx = (x as f64 + 0.5) / px + pad;
      let r = lattice.fractal(0, cx, cy, NOISE_FREQ, NOISE_OCTAVES);
      let g = lattice.fractal(1, cx, cy, NOISE_FREQ, NOISE_OCTAVES);
      let sx = (x as f64 + k * (r - 0.5)).round().clamp(0.0, (w - 1) as f64) as usize;
      let sy = (y as f64 + k * (g - 0.5)).round().clamp(0.0, (h - 1) as f64) as usize;
      map.push((sy * w + sx) as u32);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn rgba(pixels: &[[u8; 3]]) -> Vec<u8> {
    pixels.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect()
  }

  #[test]
  fn box_h_on_a_small_row() {
    // One row: 0 0 90 0 0, radius 1, edges duplicated.
    let src = rgba(&[[0; 3], [0; 3], [90; 3], [0; 3], [0; 3]]);
    let mut dst = vec![0; src.len()];
    box_h(&src, &mut dst, 5, 1, 1);
    let red: Vec<u8> = dst.chunks(4).map(|p| p[0]).collect();
    assert_eq!(red, vec![0, 30, 30, 30, 0]);
    assert!(dst.chunks(4).all(|p| p[3] == 255));
    // Edge duplication: 60 at the left edge counts twice in its own window.
    let src = rgba(&[[60; 3], [0; 3], [0; 3]]);
    let mut dst = vec![0; src.len()];
    box_h(&src, &mut dst, 3, 1, 1);
    assert_eq!(dst[0], 40);
    assert_eq!(dst[4], 20);
    assert_eq!(dst[8], 0);
  }

  #[test]
  fn box_v_matches_box_h_transposed() {
    let col = rgba(&[[0; 3], [0; 3], [90; 3], [0; 3], [0; 3]]);
    let mut dst = vec![0; col.len()];
    let mut acc = vec![0; 3];
    box_v(&col, &mut dst, &mut acc, 1, 5, 1);
    let red: Vec<u8> = dst.chunks(4).map(|p| p[0]).collect();
    assert_eq!(red, vec![0, 30, 30, 30, 0]);
    // A larger radius than the buffer still works (all edges duplicated).
    box_v(&col, &mut dst, &mut acc, 1, 5, 7);
    assert!(dst.chunks(4).all(|p| p[0] == 6), "{:?}", dst);
  }

  #[test]
  fn gaussian_preserves_flat_and_mass() {
    let (w, h) = (16, 9);
    let mut buf = vec![200u8; w * h * 4];
    let mut scratch = vec![0; w * h * 4];
    let mut acc = vec![0; w * 3];
    gaussian(&mut buf, &mut scratch, &mut acc, w, h, 3.0);
    assert!(buf.iter().all(|&v| v == 200 || v == 255));
    // A bright 5x5 square in the middle spreads symmetrically, peaked at its centre.
    let (w, h) = (31, 31);
    let mut buf = vec![0u8; w * h * 4];
    for y in 13..18 {
      for x in 13..18 {
        buf[(y * w + x) * 4] = 255;
      }
    }
    let mut scratch = vec![0; w * h * 4];
    let mut acc = vec![0; w * 3];
    gaussian(&mut buf, &mut scratch, &mut acc, w, h, 2.0);
    let at = |x: usize, y: usize| buf[(y * w + x) * 4];
    assert!(at(15, 15) >= at(14, 15) && at(14, 15) > at(12, 15) && at(12, 15) > at(10, 15));
    assert!(at(15, 15) < 255 && at(10, 15) > 0);
    assert_eq!(at(13, 15), at(17, 15));
    assert_eq!(at(15, 11), at(15, 19));
    assert_eq!(at(0, 0), 0);
  }

  #[test]
  fn box_radii_approximate_sigma() {
    assert_eq!(box_radii(0.2), [0, 0, 0]);
    for sigma in [1.0f32, 2.5, 4.2, 10.0] {
      let r = box_radii(sigma);
      // Variance of a box of size d is (d² - 1) / 12; the three add up.
      let var: f32 = r.iter().map(|&r| ((2 * r + 1) as f32).powi(2) - 1.0).sum::<f32>() / 12.0;
      assert!((var.sqrt() - sigma).abs() < 0.6, "σ {sigma}: radii {r:?} give {}", var.sqrt());
    }
  }

  #[test]
  fn saturation_math() {
    let m = saturate_matrix(1.0);
    assert_eq!(m, [[4096, 0, 0], [0, 4096, 0], [0, 0, 4096]]);
    let mut out = vec![0; 8];
    // Grays stay gray at any saturation.
    saturate(&rgba(&[[128; 3], [7; 3]]), &mut out, SATURATION);
    assert_eq!(&out[..3], &[128, 128, 128]);
    assert_eq!(&out[4..7], &[7, 7, 7]);
    // saturate 1.9 on (200, 100, 50), by the spec's matrix, clamped.
    saturate(&rgba(&[[200, 100, 50], [0, 0, 255]]), &mut out, SATURATION);
    let s = SATURATION;
    let r = (0.213 + 0.787 * s) * 200.0 + (0.715 - 0.715 * s) * 100.0 + (0.072 - 0.072 * s) * 50.0;
    let g = (0.213 - 0.213 * s) * 200.0 + (0.715 + 0.285 * s) * 100.0 + (0.072 - 0.072 * s) * 50.0;
    let b = (0.213 - 0.213 * s) * 200.0 + (0.715 - 0.715 * s) * 100.0 + (0.072 + 0.928 * s) * 50.0;
    for (got, want) in out[..3].iter().zip([r, g, b]) {
      assert!((*got as f32 - want.clamp(0.0, 255.0)).abs() <= 1.0, "{got} vs {want}");
    }
    assert_eq!(out[3], 255);
    // Pure blue goes past the range: clamped.
    assert_eq!(out[6], 255);
    assert_eq!(out[4], 0);
  }

  #[test]
  fn downscale_averages_and_swaps_channels() {
    // 3x2 BGRA, pitch with padding, 2x downscale -> 2x1.
    let pitch = 16;
    let mut src = vec![0u8; pitch * 2];
    let px = |b: u8, g: u8, r: u8| [b, g, r, 255];
    src[0..12].copy_from_slice(&[px(10, 20, 30), px(30, 40, 50), px(1, 2, 3)].concat());
    src[16..28].copy_from_slice(&[px(10, 20, 30), px(30, 40, 50), px(5, 6, 7)].concat());
    let mut dst = vec![0; 2 * 4];
    let mut scratch = Vec::new();
    downscale_bgra(&src, pitch, 3, 2, 2, &mut dst, &mut scratch);
    assert_eq!(&dst[0..4], &[40, 30, 20, 255]);
    assert_eq!(&dst[4..8], &[5, 4, 3, 255]);
  }

  #[test]
  fn map_is_identity_without_refraction_and_bounded_with_it() {
    let (w, h) = (40, 10);
    let mut map = Vec::new();
    build_map(&mut map, w, h, 0.5, 0.0, 16.0);
    assert!(map.iter().enumerate().all(|(i, &s)| s as usize == i));
    build_map(&mut map, w, h, 0.5, 36.0, 34.0);
    assert_eq!(map.len(), w * h);
    // At most scale/2 CSS px = 9 buffer px away, and inside the buffer.
    for (i, &s) in map.iter().enumerate() {
      let (x, y) = ((i % w) as i32, (i / w) as i32);
      let (sx, sy) = ((s as usize % w) as i32, (s as usize / w) as i32);
      assert!((sx - x).abs() <= 9 && (sy - y).abs() <= 9);
      assert!(s < (w * h) as u32);
    }
    let mut again = Vec::new();
    build_map(&mut again, w, h, 0.5, 36.0, 34.0);
    assert_eq!(map, again);
  }

  /// Filter time per frame for typical regions (run with `--nocapture` to see the numbers;
  /// asserts a generous bound so it also passes in debug builds).
  #[test]
  fn frame_time() {
    use std::time::Instant;
    let p = Params { refraction: 0.6, blur: 0.3 };
    let cases = [
      ("bar 1920x40 @100% /2", 960, 20, 0.5f32),
      ("bar 2880x60 @150% /2", 1440, 30, 0.75),
      ("bar 3840x80 @200% /2", 1920, 40, 1.0),
      ("center 570x1500 @150% /3", 190, 500, 0.5),
      ("settings 1140x840 @150% /3", 380, 280, 0.5),
    ];
    for (name, w, h, px) in cases {
      let mut f = Filter::new();
      f.resize(w, h);
      for (i, v) in f.src_mut().iter_mut().enumerate() {
        *v = (i * 31 % 251) as u8;
      }
      let t0 = Instant::now();
      let _ = f.run(px, p);
      let first = t0.elapsed();
      let n = 20;
      let t1 = Instant::now();
      for _ in 0..n {
        let _ = f.run(px, p);
      }
      let per = t1.elapsed() / n;
      log::debug!("[gel bench] {name}: first (with map) {first:?}, per frame {per:?}");
      assert!(per.as_millis() < 200);
    }
  }
}
