//! The launcher, notification center, quick settings, Win+P/K/V/X menus and settings windows: native setup (rounded corners,
//! hide on blur, close-to-hide), placement and show/hide toggles.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, AtomicIsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, WebviewWindow, WindowEvent};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};

pub const LAUNCHER: &str = "launcher";
pub const CENTER: &str = "center";
pub const SETTINGS: &str = "settings";
pub const QUICK: &str = "quick";
pub const TRAY: &str = "tray";
pub const PROJECT: &str = "project";
pub const CAST: &str = "cast";
pub const CLIPBOARD: &str = "clipboard";
pub const POWERMENU: &str = "powermenu";

/// The Win+P / Win+K / Win+V / Win+X menus.
pub const MENUS: [&str; 4] = [PROJECT, CAST, CLIPBOARD, POWERMENU];

/// Screen coordinate (physical) along the bar's axis the quick settings window is centered on.
static QUICK_ANCHOR: AtomicI32 = AtomicI32::new(0);

/// Label of the bar the open popup was opened from (or for, with hotkeys): popups are placed
/// next to it and keep it revealed while auto-hide is on.
static OWNER: LazyLock<Mutex<String>> = LazyLock::new(|| Mutex::new(crate::appbar::MAIN_LABEL.to_string()));

pub fn owner() -> String {
  OWNER.lock().unwrap().clone()
}

pub fn set_owner(bar: &str) {
  *OWNER.lock().unwrap() = bar.to_string();
}

/// Every transient popup that opens from a bar.
const TRANSIENT: [&str; 8] = [TRAY, LAUNCHER, CENTER, QUICK, PROJECT, CAST, CLIPBOARD, POWERMENU];

/// A popup opened from `bar` is visible. Win32 checks plus one short lock; any thread.
pub fn bar_has_open_popup(bar: &str) -> bool {
  owner() == bar && TRANSIENT.iter().any(|l| is_shown(l))
}

/// Where a popup goes along the bar's axis.
#[derive(Clone, Copy)]
pub enum Along {
  /// Start of the axis (left / top).
  Start,
  /// End of the axis (right / bottom).
  End,
  /// Centered on a screen coordinate along the axis (physical px).
  At(i32),
}

/// Top-left (physical) of a `w` x `h` popup next to a bar: below a top bar, above a bottom bar,
/// right of a left bar, left of a right bar; clamped inside the bar's monitor work area.
pub fn next_to_bar(g: &crate::appbar::BarGeom, w: i32, h: i32, along: Along) -> PhysicalPosition<i32> {
  use crate::settings::{EDGE_BOTTOM, EDGE_RIGHT};
  let gap = (6.0 * g.scale).round() as i32;
  let margin = (8.0 * g.scale).round() as i32;
  let a = g.avail;
  let clamp = |v: i32, lo: i32, hi: i32| v.clamp(lo, hi.max(lo));
  if g.vertical() {
    let x = if g.edge == EDGE_RIGHT { g.bar.left - gap - w } else { g.bar.right + gap };
    let y = match along {
      Along::Start => a.top + margin,
      Along::End => a.bottom - h - margin,
      Along::At(c) => c - h / 2,
    };
    PhysicalPosition::new(clamp(x, a.left, a.right - w), clamp(y, a.top + margin, a.bottom - h - margin))
  } else {
    let y = if g.edge == EDGE_BOTTOM { g.bar.top - gap - h } else { g.bar.bottom + gap };
    let x = match along {
      Along::Start => a.left + margin,
      Along::End => a.right - w - margin,
      Along::At(c) => c - w / 2,
    };
    PhysicalPosition::new(clamp(x, a.left + margin, a.right - w - margin), clamp(y, a.top, a.bottom - h))
  }
}

/// Geometry of the bar that owns the popups.
fn owner_geom() -> Option<crate::appbar::BarGeom> {
  crate::appbar::geom(&owner())
}

/// Converts a logical offset along a bar's axis into a screen coordinate.
pub fn anchor_on_bar(g: &crate::appbar::BarGeom, logical: f64) -> i32 {
  let origin = if g.vertical() { g.bar.top } else { g.bar.left };
  origin + (logical * g.scale).round() as i32
}

/// Length of the bar's axis in logical px.
pub fn bar_length(g: &crate::appbar::BarGeom) -> f64 {
  let px = if g.vertical() { g.bar.bottom - g.bar.top } else { g.bar.right - g.bar.left };
  px as f64 / g.scale
}

/// Whether a toggle must hide a visible popup: only when it was opened from the same bar;
/// from another bar it moves there instead.
pub fn toggles_off(win: &WebviewWindow, bar: &str) -> bool {
  win.is_visible().unwrap_or(false) && owner() == bar
}

/// When each popup last hid because it lost focus. A click on the bar button that opens a
/// popup may first blur it; without this the same click would reopen it at once.
static BLUR_HIDDEN: LazyLock<Mutex<HashMap<&'static str, Instant>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

static SETTINGS_HWND: AtomicIsize = AtomicIsize::new(0);

/// HWND of the settings window (0 before setup). Lock-free, callable from any thread.
pub fn settings_hwnd() -> isize {
  SETTINGS_HWND.load(Ordering::SeqCst)
}

pub fn round_corners(win: &WebviewWindow) {
  if let Ok(h) = win.hwnd() {
    let pref = DWMWCP_ROUND;
    unsafe {
      let _ = DwmSetWindowAttribute(
        HWND(h.0),
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &pref as *const _ as *const _,
        size_of_val(&pref) as u32,
      );
    }
  }
}

/// Wires a popup window right after it is built (see lazy.rs): rounded corners, hide on blur,
/// close-to-hide. The launcher is built at startup (tauri.conf.json) and wired in `setup`.
pub fn setup_window(win: &WebviewWindow, label: &'static str) {
  round_corners(win);
  let w = win.clone();
  if label == SETTINGS {
    if let Ok(h) = win.hwnd() {
      SETTINGS_HWND.store(h.0 as isize, Ordering::SeqCst);
    }
    win.on_window_event(move |e| {
      if let WindowEvent::CloseRequested { api, .. } = e {
        api.prevent_close();
        let _ = w.hide();
      }
    });
    return;
  }
  win.on_window_event(move |e| match e {
    WindowEvent::Focused(false) => {
      if w.is_visible().unwrap_or(false) {
        let _ = w.hide();
        BLUR_HIDDEN.lock().unwrap().insert(label, Instant::now());
      }
    }
    WindowEvent::CloseRequested { api, .. } => {
      api.prevent_close();
      let _ = hide_returning_focus(&w);
    }
    _ => {}
  });
}

/// The settings window is about to be destroyed.
pub fn forget_settings_hwnd() {
  SETTINGS_HWND.store(0, Ordering::SeqCst);
}

/// Wires the windows built at startup (the launcher). Must run in setup.
pub fn setup(app: &AppHandle) {
  match app.get_webview_window(LAUNCHER) {
    Some(win) => setup_window(&win, LAUNCHER),
    None => log::warn!("missing `{LAUNCHER}` window"),
  }
}

/// Hides every transient popup (tray flyout, launcher, notification center, quick settings,
/// the Win+P/K/V/X menus) except `keep`.
pub fn hide_others(app: &AppHandle, keep: &str) {
  for label in TRANSIENT {
    if label != keep
      && let Some(w) = app.get_webview_window(label)
      && w.is_visible().unwrap_or(false)
    {
      let _ = w.hide();
    }
  }
}

/// Hides a popup, first handing the foreground back to the app the user was in. If the popup
/// is the foreground window and is simply hidden, Windows picks the next window itself, and
/// that can be the cloaked Start menu host, which then opens (seen with a fullscreen game).
pub fn hide_returning_focus(win: &WebviewWindow) -> tauri::Result<()> {
  use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindow, SetForegroundWindow};
  if let Ok(h) = win.hwnd() {
    unsafe {
      if GetForegroundWindow() == HWND(h.0) {
        let prev = HWND(crate::windows_list::last_foreground() as *mut _);
        if !prev.is_invalid() && IsWindow(Some(prev)).as_bool() && !IsIconic(prev).as_bool() && prev != HWND(h.0) {
          let _ = SetForegroundWindow(prev);
        }
      }
    }
  }
  win.hide()
}

fn just_blur_hidden(label: &'static str) -> bool {
  BLUR_HIDDEN.lock().unwrap().remove(label).is_some_and(|t| t.elapsed() < Duration::from_millis(300))
}

/// Brings a popup to the front with keyboard focus inside its webview.
fn show_focused(win: &WebviewWindow) -> tauri::Result<()> {
  crate::lazy::normal(win);
  crate::material::sync_affinity(win);
  win.show()?;
  crate::backdrop::refresh_soon();
  if let Ok(h) = win.hwnd() {
    crate::windows_list::force_foreground(HWND(h.0));
  }
  // WM_SETFOCUS makes wry move focus into the WebView2 controller.
  win.set_focus()
}

/// Free area of the owner bar's monitor (work area minus the bar, physical) and its scale.
fn owner_area() -> Option<(PhysicalPosition<i32>, PhysicalSize<u32>, f64)> {
  let g = owner_geom()?;
  let a = g.avail;
  Some((
    PhysicalPosition::new(a.left, a.top),
    PhysicalSize::new((a.right - a.left).max(1) as u32, (a.bottom - a.top).max(1) as u32),
    g.scale,
  ))
}

fn place(win: &WebviewWindow, pos: PhysicalPosition<i32>, size: PhysicalSize<u32>) -> tauri::Result<()> {
  // Move first so a DPI change between monitors does not rescale the size we set afterwards.
  win.set_position(pos)?;
  win.set_size(size)?;
  win.set_position(pos)
}

fn position_launcher(win: &WebviewWindow) -> tauri::Result<()> {
  let Some((wp, ws, scale)) = owner_area() else { return Ok(()) };
  let w = ((680.0 * scale).round() as u32).min(ws.width);
  let h = ((460.0 * scale).round() as u32).min(ws.height);
  let x = wp.x + (ws.width as i32 - w as i32) / 2;
  // Slightly above the middle, like Start.
  let y = wp.y + ((ws.height as i32 - h as i32) as f64 * 0.4).round() as i32;
  place(win, PhysicalPosition::new(x, y), PhysicalSize::new(w, h))
}

/// Full-height panel at the end of a horizontal bar (right), next to a vertical one.
fn position_center(win: &WebviewWindow) -> tauri::Result<()> {
  let Some(g) = owner_geom() else { return Ok(()) };
  let a = g.avail;
  let gap = (8.0 * g.scale).round() as i32;
  let w = ((380.0 * g.scale).round() as i32).min(a.right - a.left - 2 * gap).max(100);
  let h = (a.bottom - a.top - 2 * gap).max(100);
  let x = if g.edge == crate::settings::EDGE_LEFT { a.left + gap } else { a.right - w - gap };
  let y = a.top + gap;
  place(win, PhysicalPosition::new(x, y), PhysicalSize::new(w as u32, h as u32))
}

/// Shows the launcher in `mode` on `bar`'s monitor, or hides it. Callable from any thread.
pub fn toggle_launcher_impl(app: &AppHandle, bar: &str, mode: &str) -> Result<(), String> {
  let win = app.get_webview_window(LAUNCHER).ok_or("missing launcher window")?;
  if toggles_off(&win, bar) {
    return hide_returning_focus(&win).map_err(|e| e.to_string());
  }
  if just_blur_hidden(LAUNCHER) {
    return Ok(());
  }
  let mode = if mode == "search" { "search" } else { "apps" };
  hide_others(app, LAUNCHER);
  set_owner(bar);
  position_launcher(&win).map_err(|e| e.to_string())?;
  show_focused(&win).map_err(|e| e.to_string())?;
  let _ = app.emit_to(LAUNCHER, "launcher-shown", mode);
  Ok(())
}

/// Shows or hides the notification center next to `bar`. Callable from any thread.
pub fn toggle_center_impl(app: &AppHandle, bar: &str) -> Result<(), String> {
  let owner = bar.to_string();
  let Some(win) = crate::lazy::get_or_create(app, CENTER, move |app| {
    let _ = toggle_center_impl(app, &owner);
  }) else {
    return Ok(());
  };
  if toggles_off(&win, bar) {
    return hide_returning_focus(&win).map_err(|e| e.to_string());
  }
  if just_blur_hidden(CENTER) {
    return Ok(());
  }
  hide_others(app, CENTER);
  set_owner(bar);
  position_center(&win).map_err(|e| e.to_string())?;
  show_focused(&win).map_err(|e| e.to_string())?;
  crate::notifications::refresh_soon();
  Ok(())
}

/// Places quick settings next to the owner bar, centered on its anchor, inside the monitor.
fn position_quick(win: &WebviewWindow) -> tauri::Result<()> {
  let Some(g) = owner_geom() else { return Ok(()) };
  let size = win.outer_size()?;
  let pos = next_to_bar(&g, size.width as i32, size.height as i32, Along::At(QUICK_ANCHOR.load(Ordering::SeqCst)));
  win.set_position(pos)
}

/// Shows or hides quick settings next to `bar`. `anchor` is logical px along that bar's axis;
/// `None` anchors it near the end of the bar. Callable from any thread.
pub fn toggle_quick_impl(app: &AppHandle, bar: &str, anchor: Option<f64>) -> Result<(), String> {
  let owner = bar.to_string();
  let Some(win) = crate::lazy::get_or_create(app, QUICK, move |app| {
    let _ = toggle_quick_impl(app, &owner, anchor);
  }) else {
    return Ok(());
  };
  if toggles_off(&win, bar) {
    return hide_returning_focus(&win).map_err(|e| e.to_string());
  }
  if just_blur_hidden(QUICK) {
    return Ok(());
  }
  let g = crate::appbar::geom(bar).ok_or("missing bar window")?;
  let anchor = match anchor {
    Some(a) if a.is_finite() => a,
    _ => (bar_length(&g) - 140.0).max(0.0),
  };
  QUICK_ANCHOR.store(anchor_on_bar(&g, anchor), Ordering::SeqCst);
  hide_others(app, QUICK);
  set_owner(bar);
  position_quick(&win).map_err(|e| e.to_string())?;
  show_focused(&win).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn toggle_quick_settings(app: AppHandle, window: WebviewWindow, anchor_x: f64) -> Result<(), String> {
  toggle_quick_impl(&app, &crate::appbar::bar_for_window(&window), Some(anchor_x))
}

#[tauri::command]
pub fn resize_quick_settings(app: AppHandle, width: f64, height: f64) -> Result<(), String> {
  let win = app.get_webview_window(QUICK).ok_or("missing quick settings window")?;
  if !(width.is_finite() && height.is_finite()) {
    return Err("invalid size".into());
  }
  win.set_size(LogicalSize::new(width.clamp(200.0, 800.0), height.clamp(100.0, 1200.0))).map_err(|e| e.to_string())?;
  crate::backdrop::refresh_soon();
  position_quick(&win).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn hide_quick_settings(app: AppHandle) -> Result<(), String> {
  hide(&app, QUICK)
}

pub(crate) fn hide(app: &AppHandle, label: &str) -> Result<(), String> {
  match app.get_webview_window(label) {
    Some(w) => hide_returning_focus(&w).map_err(|e| e.to_string()),
    None => Ok(()),
  }
}

#[tauri::command]
pub fn toggle_launcher(app: AppHandle, window: WebviewWindow, mode: String) -> Result<(), String> {
  toggle_launcher_impl(&app, &crate::appbar::bar_for_window(&window), &mode)
}

#[tauri::command]
pub fn hide_launcher(app: AppHandle) -> Result<(), String> {
  hide(&app, LAUNCHER)
}

#[tauri::command]
pub fn toggle_notification_center(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
  toggle_center_impl(&app, &crate::appbar::bar_for_window(&window))
}

#[tauri::command]
pub fn hide_notification_center(app: AppHandle) -> Result<(), String> {
  hide(&app, CENTER)
}

/// Whether a Choc window is visible. Lock-free Win32 check, callable from any thread.
pub fn is_shown(label: &str) -> bool {
  use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
  let Some(win) = crate::app().and_then(|a| a.get_webview_window(label)) else { return false };
  win.hwnd().is_ok_and(|h| unsafe { IsWindowVisible(HWND(h.0)) }.as_bool())
}

/// Logical size of each menu window.
fn menu_size(label: &str) -> (f64, f64) {
  match label {
    PROJECT => (360.0, 300.0),
    CAST => (380.0, 460.0),
    CLIPBOARD => (400.0, 520.0),
    _ => (280.0, 560.0),
  }
}

/// Project and cast sit at the end of the bar (like quick settings), the power menu at its
/// start (next to Start), clipboard history centered in the upper third of the free area.
fn position_menu(win: &WebviewWindow, label: &str) -> tauri::Result<()> {
  let (lw, lh) = menu_size(label);
  if label == CLIPBOARD {
    let Some((wp, ws, scale)) = owner_area() else { return Ok(()) };
    let w = ((lw * scale).round() as u32).min(ws.width);
    let h = ((lh * scale).round() as u32).min(ws.height);
    let x = wp.x + (ws.width as i32 - w as i32) / 2;
    let y = wp.y + (ws.height as i32 - h as i32).max(0) / 3;
    return place(win, PhysicalPosition::new(x, y), PhysicalSize::new(w, h));
  }
  let Some(g) = owner_geom() else { return Ok(()) };
  let a = g.avail;
  let w = ((lw * g.scale).round() as i32).min(a.right - a.left).max(1);
  let h = ((lh * g.scale).round() as i32).min(a.bottom - a.top).max(1);
  let pos = next_to_bar(&g, w, h, if label == POWERMENU { Along::Start } else { Along::End });
  place(win, pos, PhysicalSize::new(w as u32, h as u32))
}

/// Shows one of the Win+P/K/V/X menus next to `bar`, or hides it if it is open. Callable from
/// any thread.
pub fn toggle_menu_impl(app: &AppHandle, bar: &str, label: &'static str) -> Result<(), String> {
  let owner = bar.to_string();
  let Some(win) = crate::lazy::get_or_create(app, label, move |app| {
    let _ = toggle_menu_impl(app, &owner, label);
  }) else {
    return Ok(());
  };
  if toggles_off(&win, bar) {
    return hide_returning_focus(&win).map_err(|e| e.to_string());
  }
  if just_blur_hidden(label) {
    return Ok(());
  }
  hide_others(app, label);
  set_owner(bar);
  position_menu(&win, label).map_err(|e| e.to_string())?;
  show_focused(&win).map_err(|e| e.to_string())?;
  let _ = app.emit_to(label, "menu-shown", ());
  if label == CAST {
    crate::cast::start_discovery();
  } else if label == CLIPBOARD {
    crate::clipboard::refresh();
  }
  Ok(())
}

#[tauri::command]
pub fn hide_menu(app: AppHandle, label: String) -> Result<(), String> {
  let label = MENUS.iter().find(|&&m| m == label).ok_or("unknown menu")?;
  hide(&app, label)
}
