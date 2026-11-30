//! App icons as `slint::Image`: decoded off the UI thread from the core's PNG data URLs,
//! scaled to the size they are drawn at, and kept in a small LRU cache. No PNG data URLs ever
//! reach the UI.

use std::collections::HashMap;
use std::io::Cursor;

use base64::Engine;

/// Least-recently-used cache with a fixed capacity.
pub struct Lru<V> {
  cap: usize,
  tick: u64,
  map: HashMap<String, (V, u64)>,
}

impl<V> Lru<V> {
  pub fn new(cap: usize) -> Self {
    Self { cap: cap.max(1), tick: 0, map: HashMap::new() }
  }

  pub fn get(&mut self, key: &str) -> Option<&V> {
    self.tick += 1;
    let tick = self.tick;
    self.map.get_mut(key).map(|(v, t)| {
      *t = tick;
      &*v
    })
  }

  #[cfg(test)]
  pub fn contains(&self, key: &str) -> bool {
    self.map.contains_key(key)
  }

  pub fn clear(&mut self) {
    self.map.clear();
  }

  pub fn insert(&mut self, key: String, value: V) {
    self.tick += 1;
    if !self.map.contains_key(&key)
      && self.map.len() >= self.cap
      && let Some(oldest) = self.map.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| k.clone())
    {
      self.map.remove(&oldest);
    }
    self.map.insert(key, (value, self.tick));
  }

  #[cfg(test)]
  pub fn len(&self) -> usize {
    self.map.len()
  }
}

/// A decoded icon: straight-alpha RGBA, `size` x `size`.
pub struct IconPixels {
  pub size: u32,
  pub rgba: Vec<u8>,
}

/// Decodes `data:image/png;base64,...` (what `choc_core::icons::get_icon` returns) to RGBA.
pub fn decode_data_url(url: &str) -> Option<(u32, u32, Vec<u8>)> {
  let b64 = url.strip_prefix("data:image/png;base64,")?;
  let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
  let mut decoder = png::Decoder::new(Cursor::new(bytes));
  decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
  let mut reader = decoder.read_info().ok()?;
  let mut buf = vec![0; reader.output_buffer_size()?];
  let info = reader.next_frame(&mut buf).ok()?;
  buf.truncate(info.buffer_size());
  let rgba = match info.color_type {
    png::ColorType::Rgba => buf,
    png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
    png::ColorType::GrayscaleAlpha => buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
    png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
    png::ColorType::Indexed => return None,
  };
  Some((info.width, info.height, rgba))
}

/// Area-average (box filter) resize of a straight-alpha RGBA image to `dst` x `dst`, averaging in
/// premultiplied space so transparent pixels don't bleed their colour. Upscales by nearest
/// neighbour (icons are always drawn smaller than the 64 px source).
pub fn resize_square(src_w: u32, src_h: u32, rgba: &[u8], dst: u32) -> Vec<u8> {
  let (sw, sh, d) = (src_w as usize, src_h as usize, dst as usize);
  let mut out = vec![0u8; d * d * 4];
  if sw == 0 || sh == 0 || d == 0 || rgba.len() < sw * sh * 4 {
    return out;
  }
  for oy in 0..d {
    let (y0, y1) = (oy as f32 * sh as f32 / d as f32, (oy + 1) as f32 * sh as f32 / d as f32);
    for ox in 0..d {
      let (x0, x1) = (ox as f32 * sw as f32 / d as f32, (ox + 1) as f32 * sw as f32 / d as f32);
      let (mut r, mut g, mut b, mut a, mut wsum) = (0f32, 0f32, 0f32, 0f32, 0f32);
      for sy in (y0.floor() as usize)..(y1.ceil() as usize).min(sh) {
        let wy = (y1.min(sy as f32 + 1.0) - y0.max(sy as f32)).max(0.0);
        for sx in (x0.floor() as usize)..(x1.ceil() as usize).min(sw) {
          let wx = (x1.min(sx as f32 + 1.0) - x0.max(sx as f32)).max(0.0);
          let w = wx * wy;
          let i = (sy * sw + sx) * 4;
          let pa = rgba[i + 3] as f32 / 255.0;
          r += rgba[i] as f32 * pa * w;
          g += rgba[i + 1] as f32 * pa * w;
          b += rgba[i + 2] as f32 * pa * w;
          a += pa * w;
          wsum += w;
        }
      }
      let o = (oy * d + ox) * 4;
      if wsum > 0.0 && a > 0.0 {
        out[o] = (r / a).round().clamp(0.0, 255.0) as u8;
        out[o + 1] = (g / a).round().clamp(0.0, 255.0) as u8;
        out[o + 2] = (b / a).round().clamp(0.0, 255.0) as u8;
        out[o + 3] = (a / wsum * 255.0).round().clamp(0.0, 255.0) as u8;
      }
    }
  }
  out
}

/// Loads and scales the icon behind `icon_key`. Blocking (Shell calls): run it on a worker.
pub fn load(icon_key: &str, px: u32) -> Option<IconPixels> {
  let url = choc_core::icons::get_icon(icon_key.to_string())?;
  let (w, h, rgba) = decode_data_url(&url)?;
  Some(IconPixels { size: px, rgba: resize_square(w, h, &rgba, px) })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn lru_evicts_the_least_recently_used() {
    let mut c = Lru::new(2);
    c.insert("a".into(), 1);
    c.insert("b".into(), 2);
    assert_eq!(c.get("a"), Some(&1)); // a is now newer than b
    c.insert("c".into(), 3);
    assert!(c.contains("a") && c.contains("c") && !c.contains("b"));
    assert_eq!(c.len(), 2);
  }

  #[test]
  fn lru_reinserting_a_key_does_not_evict() {
    let mut c = Lru::new(2);
    c.insert("a".into(), 1);
    c.insert("b".into(), 2);
    c.insert("a".into(), 3);
    assert_eq!(c.len(), 2);
    assert_eq!(c.get("a"), Some(&3));
    assert!(c.contains("b"));
  }

  #[test]
  fn resize_keeps_a_flat_colour_and_ignores_transparent_pixels() {
    let mut src = Vec::new();
    for i in 0..64 * 64 {
      // left half opaque red, right half fully transparent black
      if i % 64 < 32 { src.extend([200, 10, 20, 255]) } else { src.extend([0, 0, 0, 0]) }
    }
    let out = resize_square(64, 64, &src, 16);
    assert_eq!(out.len(), 16 * 16 * 4);
    assert_eq!(&out[0..4], &[200, 10, 20, 255]);
    let right = (15 * 4) as usize;
    assert_eq!(out[right + 3], 0);
    // a pixel straddling the edge stays red, not darkened by the transparent side
    let mid = ((16 / 2 - 1) * 4) as usize;
    assert_eq!(&out[mid..mid + 4], &[200, 10, 20, 255]);
  }

  #[test]
  fn decodes_a_png_data_url() {
    let mut png_bytes = Vec::new();
    {
      let mut enc = png::Encoder::new(&mut png_bytes, 2, 2);
      enc.set_color(png::ColorType::Rgba);
      enc.set_depth(png::BitDepth::Eight);
      let mut w = enc.write_header().unwrap();
      w.write_image_data(&[1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 128, 10, 11, 12, 0]).unwrap();
      w.finish().unwrap();
    }
    let url = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png_bytes));
    let (w, h, px) = decode_data_url(&url).unwrap();
    assert_eq!((w, h), (2, 2));
    assert_eq!(&px[8..12], &[7, 8, 9, 128]);
    assert!(decode_data_url("data:image/jpeg;base64,AAAA").is_none());
  }
}
