//! The tray flyout window (the notification-area icons popup). The tray host itself, which
//! owns the icons, lives in `choc_core::tray`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, LogicalSize, Manager, WebviewWindow, WindowEvent};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

use choc_core::tray;

struct FlyoutState {
  /// Screen coordinate (physical) along the bar's axis the flyout is centered on.
  anchor: i32,
  /// Last time the flyout hid because it lost focus.
  blur_hidden_at: Option<Instant>,
}

static FLYOUT: LazyLock<Mutex<FlyoutState>> =
  LazyLock::new(|| Mutex::new(FlyoutState { anchor: 0, blur_hidden_at: None }));
static WATCHING: AtomicBool = AtomicBool::new(false);
/// How long after an icon click a loss of focus is assumed to come from that click.
const CLICK_GRACE: Duration = Duration::from_secs(5);

fn window_pid(h: HWND) -> u32 {
  let mut pid = 0u32;
  unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
  pid
}

/// The foreground window belongs to the clicked icon: a popup menu (class #32768), a window of
/// the icon's process, or a window owned by one.
fn foreground_is_from_click(fg: HWND, pid: u32) -> bool {
  use windows::Win32::UI::WindowsAndMessaging::{GW_OWNER, GetClassNameW, GetWindow};
  if fg.is_invalid() {
    // Nothing in front (transient while a menu opens or closes).
    return true;
  }
  let mut class = [0u16; 16];
  let n = unsafe { GetClassNameW(fg, &mut class) } as usize;
  if String::from_utf16_lossy(&class[..n]) == "#32768" || window_pid(fg) == pid {
    return true;
  }
  unsafe { GetWindow(fg, GW_OWNER) }.is_ok_and(|o| !o.is_invalid() && window_pid(o) == pid)
}

fn blur_hide(w: &WebviewWindow) {
  if w.is_visible().unwrap_or(false) {
    let _ = w.hide();
    FLYOUT.lock().unwrap().blur_hidden_at = Some(Instant::now());
  }
}

/// The flyout lost focus. Right after an icon click the app's menu or window took it: keep the
/// flyout open and hide it only once the foreground moves somewhere else.
fn on_blur(w: &WebviewWindow) {
  let click = tray::last_click();
  let pid = match click {
    Some((t, pid)) if t.elapsed() < CLICK_GRACE => pid,
    _ => return blur_hide(w),
  };
  use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
  if !foreground_is_from_click(unsafe { GetForegroundWindow() }, pid) {
    return blur_hide(w);
  }
  if WATCHING.swap(true, Ordering::SeqCst) {
    return;
  }
  let w = w.clone();
  let own = w.hwnd().map(|h| h.0 as isize).unwrap_or(0);
  let spawned = std::thread::Builder::new().name("choc-tray-watch".into()).spawn(move || {
    loop {
      std::thread::sleep(Duration::from_millis(80));
      if !crate::popups::is_shown(crate::popups::TRAY) {
        break;
      }
      let fg = unsafe { GetForegroundWindow() };
      if fg.0 as isize == own {
        // Focus came back to the flyout: the normal blur handling applies again.
        break;
      }
      // A later click on another icon changes the process to follow.
      let pid = tray::last_click().map_or(pid, |(_, p)| p);
      if !foreground_is_from_click(fg, pid) {
        blur_hide(&w);
        break;
      }
    }
    WATCHING.store(false, Ordering::SeqCst);
  });
  if spawned.is_err() {
    WATCHING.store(false, Ordering::SeqCst);
  }
}

pub fn setup_flyout(win: &WebviewWindow) -> Result<(), Box<dyn std::error::Error>> {
  let h = HWND(win.hwnd()?.0);
  unsafe {
    let pref = DWMWCP_ROUND;
    let _ = DwmSetWindowAttribute(
      h,
      DWMWA_WINDOW_CORNER_PREFERENCE,
      &pref as *const _ as *const _,
      size_of_val(&pref) as u32,
    );
  }
  let w = win.clone();
  win.on_window_event(move |e| match e {
    WindowEvent::Focused(false) => on_blur(&w),
    WindowEvent::CloseRequested { api, .. } => {
      api.prevent_close();
      let _ = w.hide();
    }
    _ => {}
  });
  Ok(())
}

/// Places the flyout next to the bar it was opened from, centered on its anchor.
fn position_flyout(tray: &WebviewWindow) -> tauri::Result<()> {
  let Some(g) = crate::appbar::geom(&crate::popups::owner()) else { return Ok(()) };
  let size = tray.outer_size()?;
  let anchor = FLYOUT.lock().unwrap().anchor;
  let pos = crate::popups::next_to_bar(&g, size.width as i32, size.height as i32, crate::popups::Along::At(anchor));
  tray.set_position(pos)
}

/// `anchor_x`: logical px along the calling bar's axis (x for a horizontal bar, y for a vertical one).
#[tauri::command]
pub fn toggle_tray_flyout(app: AppHandle, window: WebviewWindow, anchor_x: f64) -> Result<(), String> {
  toggle_flyout_impl(&app, crate::appbar::bar_for_window(&window), anchor_x)
}

/// Shows or hides the flyout next to `bar`; builds it first if needed (see lazy.rs).
fn toggle_flyout_impl(app: &AppHandle, bar: String, anchor_x: f64) -> Result<(), String> {
  let owner = bar.clone();
  let Some(tray) = crate::lazy::get_or_create(app, crate::popups::TRAY, move |app| {
    let _ = toggle_flyout_impl(app, owner, anchor_x);
  }) else {
    return Ok(());
  };
  if crate::popups::toggles_off(&tray, &bar) {
    return crate::popups::hide_returning_focus(&tray).map_err(|e| e.to_string());
  }
  {
    let mut st = FLYOUT.lock().unwrap();
    // The click that toggles the flyout may already have hidden it via blur: don't reopen.
    if st.blur_hidden_at.take().is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
      return Ok(());
    }
    let g = crate::appbar::geom(&bar).ok_or("missing bar window")?;
    st.anchor = crate::popups::anchor_on_bar(&g, if anchor_x.is_finite() { anchor_x } else { 0.0 });
    tray::clear_last_click();
  }
  crate::popups::hide_others(app, crate::popups::TRAY);
  crate::popups::set_owner(&bar);
  position_flyout(&tray).map_err(|e| e.to_string())?;
  crate::lazy::normal(&tray);
  crate::material::sync_affinity(&tray);
  tray.show().map_err(|e| e.to_string())?;
  crate::backdrop::refresh_soon();
  let _ = tray.set_focus();
  if let Ok(h) = tray.hwnd() {
    crate::windows_list::force_foreground(HWND(h.0));
  }
  Ok(())
}

#[tauri::command]
pub fn resize_tray_flyout(app: AppHandle, width: f64, height: f64) -> Result<(), String> {
  let tray = app.get_webview_window("tray").ok_or("missing tray window")?;
  tray.set_size(LogicalSize::new(width, height)).map_err(|e| e.to_string())?;
  crate::backdrop::refresh_soon();
  position_flyout(&tray).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn hide_tray_flyout(app: AppHandle) -> Result<(), String> {
  match app.get_webview_window("tray") {
    Some(t) => crate::popups::hide_returning_focus(&t).map_err(|e| e.to_string()),
    None => Ok(()),
  }
}
