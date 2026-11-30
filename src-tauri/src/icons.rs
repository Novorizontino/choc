//! Icon extraction to PNG data URLs.
//!
//! iconKey format: one or more sources separated by `|`, tried in order:
//!   `path:<file>`   exe, dll, lnk or any shell-parsable path (no shortcut arrow)
//!   `aumid:<id>`    an app in shell:AppsFolder (UWP / packaged / AUMID shortcuts)
//!   `hwnd:<n>`      the icon a window reports (WM_GETICON / class icon)
//! e.g. `aumid:Microsoft.WindowsTerminal_8wekyb3d8bbwe!App|hwnd:1234`.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use base64::Engine;
use windows::Win32::Foundation::{LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
  BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP,
  HGDIOBJ, ReleaseDC,
};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY};
use windows::Win32::UI::WindowsAndMessaging::{
  GCLP_HICON, GCLP_HICONSM, GetClassLongPtrW, GetIconInfo, HICON, ICON_BIG, ICON_SMALL2, ICONINFO, SMTO_ABORTIFHUNG,
  SendMessageTimeoutW, WM_GETICON,
};
use windows::core::PCWSTR;

use crate::{com_init, hwnd, wide};

const ICON_SIZE: i32 = 64;
/// Most icons kept in the backend cache (each a ~5-15 KB data URL).
const CACHE_MAX: usize = 300;

static CACHE: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

#[tauri::command]
pub async fn get_icon(icon_key: String) -> Option<String> {
  if let Some(hit) = CACHE.lock().unwrap().get(&icon_key) {
    return hit.clone();
  }
  let key = icon_key.clone();
  let result = tauri::async_runtime::spawn_blocking(move || resolve(&key)).await.ok().flatten();
  // Window icons are not cached: a window can change its icon and handles get reused.
  if !icon_key.starts_with("hwnd:") {
    let mut cache = CACHE.lock().unwrap();
    // Bounded: every webview keeps its own copy of the icons it shows anyway.
    if cache.len() >= CACHE_MAX {
      cache.clear();
    }
    cache.insert(icon_key, result.clone());
  }
  result
}

fn resolve(key: &str) -> Option<String> {
  com_init();
  key.split('|').find_map(|part| {
    let (kind, value) = part.split_once(':')?;
    match kind {
      "path" => shell_image(value),
      "aumid" => shell_image(&format!("shell:AppsFolder\\{value}")),
      "hwnd" => value.parse::<isize>().ok().and_then(window_icon),
      "self" => Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(include_bytes!("../icons/128x128.png"))
      )),
      _ => None,
    }
  })
}

/// Shell icon of a parsing name at 64px, without the shortcut overlay.
fn shell_image(parsing_name: &str) -> Option<String> {
  unsafe {
    let w = wide(parsing_name);
    let factory: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None).ok()?;
    let bmp = factory.GetImage(SIZE { cx: ICON_SIZE, cy: ICON_SIZE }, SIIGBF_ICONONLY).ok()?;
    let out = read_bitmap(bmp).map(|(w, h, mut px)| {
      unpremultiply(&mut px);
      encode_png(w, h, &px)
    });
    let _ = DeleteObject(HGDIOBJ(bmp.0));
    out.flatten()
  }
}

/// Icon a foreign window reports. The handle is owned by the window: never destroyed here.
fn window_icon(h: isize) -> Option<String> {
  unsafe {
    let w = hwnd(h);
    for kind in [ICON_BIG, ICON_SMALL2] {
      let mut res = 0usize;
      SendMessageTimeoutW(w, WM_GETICON, WPARAM(kind as usize), LPARAM(0), SMTO_ABORTIFHUNG, 100, Some(&mut res));
      if res != 0
        && let Some(png) = hicon_to_data_url(HICON(res as *mut _)) {
          return Some(png);
        }
    }
    for idx in [GCLP_HICON, GCLP_HICONSM] {
      let res = GetClassLongPtrW(w, idx);
      if res != 0
        && let Some(png) = hicon_to_data_url(HICON(res as *mut _)) {
          return Some(png);
        }
    }
    None
  }
}

/// Converts an HICON to a PNG data URL. Does not destroy the icon.
pub fn hicon_to_data_url(icon: HICON) -> Option<String> {
  unsafe {
    let mut info = ICONINFO::default();
    GetIconInfo(icon, &mut info).ok()?;
    let color = info.hbmColor;
    let mask = info.hbmMask;
    let result = (|| {
      if color.is_invalid() {
        return None; // monochrome icon: not worth supporting
      }
      let (w, h, mut px) = read_bitmap(color)?;
      let has_alpha = px.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
      if !has_alpha {
        // Old-style icon: alpha comes from the AND mask (white = transparent).
        let (mw, mh, mpx) = read_bitmap(mask)?;
        if mw != w || mh < h {
          px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
        } else {
          for (p, m) in px.as_chunks_mut::<4>().0.iter_mut().zip(mpx.chunks_exact(4)) {
            p[3] = if m[0] == 0 { 255 } else { 0 };
          }
        }
      }
      encode_png(w, h, &px)
    })();
    if !color.is_invalid() {
      let _ = DeleteObject(HGDIOBJ(color.0));
    }
    if !mask.is_invalid() {
      let _ = DeleteObject(HGDIOBJ(mask.0));
    }
    result
  }
}

/// Reads a bitmap as top-down 32bpp BGRA.
fn read_bitmap(bmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
  unsafe {
    let mut bm = BITMAP::default();
    if GetObjectW(HGDIOBJ(bmp.0), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
      return None;
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
    if w <= 0 || h <= 0 || w > 1024 || h > 1024 {
      return None;
    }
    let mut bi = BITMAPINFO {
      bmiHeader: BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
      },
      ..Default::default()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    let dc = GetDC(None);
    let lines = GetDIBits(dc, bmp, 0, h as u32, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
    ReleaseDC(None, dc);
    (lines == h).then_some((w as u32, h as u32, px))
  }
}

/// BGRA premultiplied -> BGRA straight. Bitmaps without any alpha are treated as opaque.
fn unpremultiply(px: &mut [u8]) {
  if !px.as_chunks::<4>().0.iter().any(|p| p[3] != 0) {
    px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
    return;
  }
  for p in px.as_chunks_mut::<4>().0 {
    let a = p[3] as u32;
    if a != 0 && a != 255 {
      for c in &mut p[..3] {
        *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
      }
    }
  }
}

/// BGRA straight alpha -> PNG data URL.
pub(crate) fn encode_png(w: u32, h: u32, bgra: &[u8]) -> Option<String> {
  let mut rgba = bgra.to_vec();
  rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
  let mut out = Vec::new();
  {
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().ok()?;
    writer.write_image_data(&rgba).ok()?;
    writer.finish().ok()?;
  }
  Some(format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(out)))
}
