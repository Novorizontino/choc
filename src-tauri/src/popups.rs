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

/// Screen x (physical) the quick settings window is centered on.
static QUICK_ANCHOR: AtomicI32 = AtomicI32::new(0);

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

/// Wires the popup windows. Must run in setup.
pub fn setup(app: &AppHandle) {
  for label in [LAUNCHER, CENTER, QUICK, PROJECT, CAST, CLIPBOARD, POWERMENU] {
    let Some(win) = app.get_webview_window(label) else {
      log::warn!("missing `{label}` window");
      continue;
    };
    round_corners(&win);
    let w = win.clone();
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
  if let Some(win) = app.get_webview_window(SETTINGS) {
    if let Ok(h) = win.hwnd() {
      SETTINGS_HWND.store(h.0 as isize, Ordering::SeqCst);
    }
    round_corners(&win);
    let w = win.clone();
    win.on_window_event(move |e| {
      if let WindowEvent::CloseRequested { api, .. } = e {
        api.prevent_close();
        let _ = w.hide();
      }
    });
  }
}

/// Hides every transient popup (tray flyout, launcher, notification center, quick settings,
/// the Win+P/K/V/X menus) except `keep`.
pub fn hide_others(app: &AppHandle, keep: &str) {
  for label in [TRAY, LAUNCHER, CENTER, QUICK, PROJECT, CAST, CLIPBOARD, POWERMENU] {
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
  crate::settings::sync_affinity(win);
  win.show()?;
  crate::backdrop::refresh_soon();
  if let Ok(h) = win.hwnd() {
    crate::windows_list::force_foreground(HWND(h.0));
  }
  // WM_SETFOCUS makes wry move focus into the WebView2 controller.
  win.set_focus()
}

/// Primary monitor work area (physical) and its scale factor.
fn primary_work_area(app: &AppHandle) -> Option<(PhysicalPosition<i32>, PhysicalSize<u32>, f64)> {
  let mon = app.primary_monitor().ok().flatten()?;
  let wa = mon.work_area();
  Some((wa.position, wa.size, mon.scale_factor()))
}

fn place(win: &WebviewWindow, pos: PhysicalPosition<i32>, size: PhysicalSize<u32>) -> tauri::Result<()> {
  // Move first so a DPI change between monitors does not rescale the size we set afterwards.
  win.set_position(pos)?;
  win.set_size(size)?;
  win.set_position(pos)
}

fn position_launcher(app: &AppHandle, win: &WebviewWindow) -> tauri::Result<()> {
  let Some((wp, ws, scale)) = primary_work_area(app) else { return Ok(()) };
  let w = ((680.0 * scale).round() as u32).min(ws.width);
  let h = ((460.0 * scale).round() as u32).min(ws.height);
  let x = wp.x + (ws.width as i32 - w as i32) / 2;
  // Slightly above the middle, like Start.
  let y = wp.y + ((ws.height as i32 - h as i32) as f64 * 0.4).round() as i32;
  place(win, PhysicalPosition::new(x, y), PhysicalSize::new(w, h))
}

fn position_center(app: &AppHandle, win: &WebviewWindow) -> tauri::Result<()> {
  let Some((wp, ws, scale)) = primary_work_area(app) else { return Ok(()) };
  let gap = (8.0 * scale).round() as i32;
  let w = (380.0 * scale).round() as i32;
  let h = (ws.height as i32 - 2 * gap).max(100);
  let x = wp.x + ws.width as i32 - w - gap;
  let y = wp.y + gap;
  place(win, PhysicalPosition::new(x, y), PhysicalSize::new(w as u32, h as u32))
}

/// Shows the launcher in `mode` or hides it. Callable from any thread.
pub fn toggle_launcher_impl(app: &AppHandle, mode: &str) -> Result<(), String> {
  let win = app.get_webview_window(LAUNCHER).ok_or("missing launcher window")?;
  if win.is_visible().unwrap_or(false) {
    return hide_returning_focus(&win).map_err(|e| e.to_string());
  }
  if just_blur_hidden(LAUNCHER) {
    return Ok(());
  }
  let mode = if mode == "search" { "search" } else { "apps" };
  hide_others(app, LAUNCHER);
  position_launcher(app, &win).map_err(|e| e.to_string())?;
  show_focused(&win).map_err(|e| e.to_string())?;
  let _ = app.emit_to(LAUNCHER, "launcher-shown", mode);
  Ok(())
}

/// Shows or hides the notification center. Callable from any thread.
pub fn toggle_center_impl(app: &AppHandle) -> Result<(), String> {
  let win = app.get_webview_window(CENTER).ok_or("missing center window")?;
  if win.is_visible().unwrap_or(false) {
    return hide_returning_focus(&win).map_err(|e| e.to_string());
  }
  if just_blur_hidden(CENTER) {
    return Ok(());
  }
  hide_others(app, CENTER);
  position_center(app, &win).map_err(|e| e.to_string())?;
  show_focused(&win).map_err(|e| e.to_string())?;
  crate::notifications::refresh_soon();
  Ok(())
}

/// Places quick settings under the bar, centered on its anchor, inside the bar's monitor.
fn position_quick(app: &AppHandle, win: &WebviewWindow) -> tauri::Result<()> {
  let Some(bar) = app.get_webview_window("bar") else { return Ok(()) };
  let bar_pos = bar.outer_position()?;
  let bar_size = bar.outer_size()?;
  let scale = bar.scale_factor()?;
  let size = win.outer_size()?;
  let gap = (6.0 * scale).round() as i32;
  let margin = (8.0 * scale).round() as i32;
  let mut x = QUICK_ANCHOR.load(Ordering::SeqCst) - size.width as i32 / 2;
  let y = bar_pos.y + bar_size.height as i32 + gap;
  if let Some(mon) = bar.current_monitor()? {
    let (mx, mw) = (mon.position().x, mon.size().width as i32);
    x = x.clamp(mx + margin, (mx + mw - size.width as i32 - margin).max(mx + margin));
  }
  win.set_position(PhysicalPosition::new(x, y))
}

/// Shows or hides quick settings. `anchor_x` is logical px relative to the bar window; `None`
/// anchors it near the right end of the bar. Callable from any thread.
pub fn toggle_quick_impl(app: &AppHandle, anchor_x: Option<f64>) -> Result<(), String> {
  let win = app.get_webview_window(QUICK).ok_or("missing quick settings window")?;
  if win.is_visible().unwrap_or(false) {
    return hide_returning_focus(&win).map_err(|e| e.to_string());
  }
  if just_blur_hidden(QUICK) {
    return Ok(());
  }
  let bar = app.get_webview_window("bar").ok_or("missing bar window")?;
  let pos = bar.outer_position().map_err(|e| e.to_string())?;
  let scale = bar.scale_factor().map_err(|e| e.to_string())?;
  let anchor = match anchor_x {
    Some(a) if a.is_finite() => a,
    _ => {
      let width = bar.outer_size().map_err(|e| e.to_string())?.width as f64 / scale;
      (width - 140.0).max(0.0)
    }
  };
  QUICK_ANCHOR.store(pos.x + (anchor * scale).round() as i32, Ordering::SeqCst);
  hide_others(app, QUICK);
  position_quick(app, &win).map_err(|e| e.to_string())?;
  show_focused(&win).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn toggle_quick_settings(app: AppHandle, anchor_x: f64) -> Result<(), String> {
  toggle_quick_impl(&app, Some(anchor_x))
}

#[tauri::command]
pub fn resize_quick_settings(app: AppHandle, width: f64, height: f64) -> Result<(), String> {
  let win = app.get_webview_window(QUICK).ok_or("missing quick settings window")?;
  if !(width.is_finite() && height.is_finite()) {
    return Err("invalid size".into());
  }
  win.set_size(LogicalSize::new(width.clamp(200.0, 800.0), height.clamp(100.0, 1200.0))).map_err(|e| e.to_string())?;
  crate::backdrop::refresh_soon();
  position_quick(&app, &win).map_err(|e| e.to_string())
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
pub fn toggle_launcher(app: AppHandle, mode: String) -> Result<(), String> {
  toggle_launcher_impl(&app, &mode)
}

#[tauri::command]
pub fn hide_launcher(app: AppHandle) -> Result<(), String> {
  hide(&app, LAUNCHER)
}

#[tauri::command]
pub fn toggle_notification_center(app: AppHandle) -> Result<(), String> {
  toggle_center_impl(&app)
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

/// The bar's bottom edge, its monitor's x range and scale (physical px).
fn under_bar(app: &AppHandle) -> Option<(i32, i32, i32, f64)> {
  let bar = app.get_webview_window("bar")?;
  let pos = bar.outer_position().ok()?;
  let size = bar.outer_size().ok()?;
  let scale = bar.scale_factor().ok()?;
  let (mx, mw) = match bar.current_monitor().ok().flatten() {
    Some(m) => (m.position().x, m.size().width as i32),
    None => (pos.x, size.width as i32),
  };
  Some((pos.y + size.height as i32, mx, mw, scale))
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

/// Project and cast sit at the right end under the bar (like quick settings), the power menu
/// at the left end (under Start), clipboard history centered in the upper third.
fn position_menu(app: &AppHandle, win: &WebviewWindow, label: &str) -> tauri::Result<()> {
  let (lw, lh) = menu_size(label);
  if label == CLIPBOARD {
    let Some((wp, ws, scale)) = primary_work_area(app) else { return Ok(()) };
    let w = ((lw * scale).round() as u32).min(ws.width);
    let h = ((lh * scale).round() as u32).min(ws.height);
    let x = wp.x + (ws.width as i32 - w as i32) / 2;
    let y = wp.y + (ws.height as i32 - h as i32).max(0) / 3;
    return place(win, PhysicalPosition::new(x, y), PhysicalSize::new(w, h));
  }
  let Some((bottom, mx, mw, scale)) = under_bar(app) else { return Ok(()) };
  let gap = (6.0 * scale).round() as i32;
  let margin = (8.0 * scale).round() as i32;
  let w = (lw * scale).round() as i32;
  let h = (lh * scale).round() as i32;
  let x = if label == POWERMENU { mx + margin } else { mx + mw - w - margin };
  place(win, PhysicalPosition::new(x, bottom + gap), PhysicalSize::new(w as u32, h as u32))
}

/// Shows one of the Win+P/K/V/X menus, or hides it if it is open. Callable from any thread.
pub fn toggle_menu_impl(app: &AppHandle, label: &'static str) -> Result<(), String> {
  let win = app.get_webview_window(label).ok_or_else(|| format!("missing {label} window"))?;
  if win.is_visible().unwrap_or(false) {
    return hide_returning_focus(&win).map_err(|e| e.to_string());
  }
  if just_blur_hidden(label) {
    return Ok(());
  }
  hide_others(app, label);
  position_menu(app, &win, label).map_err(|e| e.to_string())?;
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
