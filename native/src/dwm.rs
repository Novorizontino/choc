//! DWM helpers: system backdrop (acrylic) on a transparent window, rounded corners, cloaking,
//! and bringing a window to the foreground.

use windows::Win32::Foundation::{FALSE, HWND, TRUE};
use windows::Win32::Graphics::Dwm::{
  DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
  DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::UI::Controls::MARGINS;

fn set<T>(h: HWND, attr: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE, value: &T) {
  unsafe {
    if let Err(e) = DwmSetWindowAttribute(h, attr, value as *const T as *const _, size_of::<T>() as u32) {
      log::warn!("[dwm] DwmSetWindowAttribute({}) failed: {e}", attr.0);
    }
  }
}

/// System backdrop behind the (transparent) client area: `material` is the `material` setting
/// (acrylic and blur: acrylic; mica: mica; gel and none: nothing, the gel image is drawn by
/// Slint, see gel/). Also sets the capture affinity of a visible window for the material.
pub fn backdrop(h: HWND, rounded: bool, material: &str, dark: bool) {
  backdrop_as(h, rounded, material, dark, false);
}

/// Same for a normal app window (the settings window): it keeps its taskbar button and can be
/// activated, so the subclass lets `WS_EX_APPWINDOW` through and keeps `WS_EX_TOOLWINDOW` off.
pub fn backdrop_window(h: HWND, material: &str, dark: bool) {
  backdrop_as(h, true, material, dark, true);
}

fn backdrop_as(h: HWND, rounded: bool, material: &str, dark: bool, normal: bool) {
  set(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &if dark { TRUE } else { FALSE });
  unsafe {
    use windows::Win32::UI::Shell::SetWindowSubclass;
    use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongPtrW, SetWindowLongPtrW};
    // Re-applying (a material or theme change) must not stack a second subclass.
    if !SetWindowSubclass(h, Some(frame_subclass), FRAME_SUBCLASS_ID, normal as usize).as_bool() {
      log::warn!("[dwm] SetWindowSubclass failed");
    }
    let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
    SetWindowLongPtrW(h, GWL_STYLE, (style & !CAPTION_STYLES) as isize);
  }
  set_material(h, material);
  if unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(h) }.as_bool() {
    crate::gel::sync_affinity(h);
  }
  set(h, DWMWA_WINDOW_CORNER_PREFERENCE, &if rounded { DWMWCP_ROUND } else { DWMWCP_DONOTROUND });
}

/// Cloaks or uncloaks a window: DWM stops drawing it (content, frame border, shadow) while it
/// stays visible to USER, so it keeps its place and needs no repaint to come back.
pub fn cloak(h: HWND, on: bool) {
  set(h, windows::Win32::Graphics::Dwm::DWMWA_CLOAK, &if on { TRUE } else { FALSE });
}

/// Turns off the 1 px frame border Windows 11 draws around the window (the bars draw their own
/// hairline).
pub fn no_border(h: HWND) {
  set(h, windows::Win32::Graphics::Dwm::DWMWA_BORDER_COLOR, &windows::Win32::Graphics::Dwm::DWMWA_COLOR_NONE);
}

/// Clips the window to `rect` (window coordinates, physical px; empty hides everything), or
/// removes the clip with None. A window with a region also gets no DWM shadow or border.
pub fn clip(h: HWND, rect: Option<(i32, i32, i32, i32)>) {
  use windows::Win32::Graphics::Gdi::{CreateRectRgn, SetWindowRgn};
  unsafe {
    // The system owns the region once it is set.
    let rgn = rect.map(|(l, t, r, b)| CreateRectRgn(l, t, r.max(l), b.max(t)));
    SetWindowRgn(h, rgn, true);
  }
}

/// Clips the window to the union of `rects` (window coordinates, physical px; none hides
/// everything): what is outside is neither drawn nor hit by the pointer.
pub fn clip_rects(h: HWND, rects: &[(i32, i32, i32, i32)]) {
  use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, RGN_OR, SetWindowRgn};
  unsafe {
    let all = CreateRectRgn(0, 0, 0, 0);
    for &(l, t, r, b) in rects {
      let part = CreateRectRgn(l, t, r.max(l), b.max(t));
      CombineRgn(Some(all), Some(all), Some(part), RGN_OR);
      let _ = DeleteObject(part.into());
    }
    // The system owns the region once it is set.
    SetWindowRgn(h, Some(all), true);
  }
}

/// Changes the system backdrop (auto-hide turns it off while a bar is slid out), and with it how
/// the window gets per-pixel alpha (Slint asks winit for no transparency on Windows):
/// - acrylic, blur, mica: the frame extended over the whole client area ("sheet of glass"), which
///   the system backdrop needs.
/// - gel, none: no frame, and blur-behind with an empty region instead (what winit does for a
///   transparent window), which draws nothing. An extended frame without a backdrop is not
///   empty: DWM fills it with a translucent sheet over the whole window, which showed as a band
///   the width of the strip around the capsule styles, behind the transparent style and behind
///   the empty part of a sliding bar.
pub fn set_material(h: HWND, material: &str) {
  let kind = match material {
    "mica" => DWMSBT_MAINWINDOW,
    "none" | "gel" => DWMSBT_NONE,
    _ => DWMSBT_TRANSIENTWINDOW,
  };
  let glass = kind != DWMSBT_NONE;
  // The frame goes first when the backdrop goes, and comes back before it: never a backdrop on a
  // window without a frame for it, nor an extended frame with no backdrop.
  if !glass {
    set(h, DWMWA_SYSTEMBACKDROP_TYPE, &kind);
  }
  frame(h, glass);
  if glass {
    set(h, DWMWA_SYSTEMBACKDROP_TYPE, &kind);
  }
}

/// Extends the frame over the whole client area (`glass`) or removes it; blur-behind with an
/// empty region keeps the per-pixel alpha without a frame.
fn frame(h: HWND, glass: bool) {
  use windows::Win32::Graphics::Dwm::{DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND, DwmEnableBlurBehindWindow};
  use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject};
  let e = if glass { -1 } else { 0 };
  let m = MARGINS { cxLeftWidth: e, cxRightWidth: e, cyTopHeight: e, cyBottomHeight: e };
  unsafe {
    if let Err(e) = DwmExtendFrameIntoClientArea(h, &m) {
      log::warn!("[dwm] DwmExtendFrameIntoClientArea failed: {e}");
    }
    // An empty region: nothing is blurred, only the alpha channel is honoured.
    let rgn = CreateRectRgn(0, 0, -1, -1);
    let bb = DWM_BLURBEHIND {
      dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
      fEnable: (!glass).into(),
      hRgnBlur: rgn,
      fTransitionOnMaximized: FALSE,
    };
    if let Err(e) = DwmEnableBlurBehindWindow(h, &bb) {
      log::warn!("[dwm] DwmEnableBlurBehindWindow failed: {e}");
    }
    let _ = DeleteObject(rgn.into());
  }
}

const FRAME_SUBCLASS_ID: usize = 0xC40D;
/// Styles that make DWM draw caption buttons in the extended frame (winit re-applies them on
/// every show / decoration update, so they are filtered in WM_STYLECHANGING).
const CAPTION_STYLES: u32 = windows::Win32::UI::WindowsAndMessaging::WS_CAPTION.0
  | windows::Win32::UI::WindowsAndMessaging::WS_SYSMENU.0
  | windows::Win32::UI::WindowsAndMessaging::WS_MINIMIZEBOX.0
  | windows::Win32::UI::WindowsAndMessaging::WS_MAXIMIZEBOX.0;

/// Keeps the "sheet of glass" frame clean. With the frame extended over the whole client area,
/// DefWindowProc paints the caption (title text, white frame) into the window on activation
/// changes and on WM_NCPAINT. Slint's software renderer only repaints damaged rects, so those
/// pixels would stay. Also keeps the caption styles off.
unsafe extern "system" fn frame_subclass(
  h: HWND,
  msg: u32,
  wparam: windows::Win32::Foundation::WPARAM,
  lparam: windows::Win32::Foundation::LPARAM,
  _id: usize,
  data: usize,
) -> windows::Win32::Foundation::LRESULT {
  use windows::Win32::Foundation::{LPARAM, LRESULT};
  use windows::Win32::UI::Shell::DefSubclassProc;
  use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, STYLESTRUCT, WM_NCACTIVATE, WM_NCPAINT, WM_STYLECHANGING, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW,
  };
  unsafe {
    match msg {
      WM_NCPAINT => return LRESULT(0),
      // lParam -1: DefWindowProc updates the activation state without repainting the frame.
      WM_NCACTIVATE => return DefSubclassProc(h, msg, wparam, LPARAM(-1)),
      WM_STYLECHANGING if wparam.0 as i32 == GWL_STYLE.0 => {
        let ss = &mut *(lparam.0 as *mut STYLESTRUCT);
        ss.styleNew &= !CAPTION_STYLES;
      }
      // winit rewrites the extended style on show (adding WS_EX_APPWINDOW): keep Choc's windows
      // tool windows (no taskbar button, not in Alt+Tab) and keep WS_EX_NOACTIVATE if set.
      WM_STYLECHANGING if wparam.0 as i32 == GWL_EXSTYLE.0 => {
        let ss = &mut *(lparam.0 as *mut STYLESTRUCT);
        if data == 1 {
          // A normal window: always a taskbar button, never a tool window.
          ss.styleNew = (ss.styleNew | WS_EX_APPWINDOW.0) & !WS_EX_TOOLWINDOW.0;
          return DefSubclassProc(h, msg, wparam, lparam);
        }
        ss.styleNew = (ss.styleNew | WS_EX_TOOLWINDOW.0 | (ss.styleOld & WS_EX_NOACTIVATE.0)) & !WS_EX_APPWINDOW.0;
      }
      _ => {}
    }
    DefSubclassProc(h, msg, wparam, lparam)
  }
}

/// Brings `h` to the foreground even when the process didn't receive the last input
/// (ported from src-tauri/src/windows_list.rs).
pub fn force_foreground(h: HWND) {
  use windows::Win32::System::Threading::GetCurrentThreadId;
  use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_MOUSE, SendInput};
  use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
  };
  use windows::Win32::System::Threading::AttachThreadInput;
  unsafe {
    if SetForegroundWindow(h).as_bool() && GetForegroundWindow() == h {
      return;
    }
    // A synthetic (empty) mouse input makes us the process that received the last input,
    // which lets SetForegroundWindow succeed (the trick PowerToys uses).
    let input = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
    SendInput(&[input], size_of::<INPUT>() as i32);
    if SetForegroundWindow(h).as_bool() && GetForegroundWindow() == h {
      return;
    }
    // Last resort: share input state with the current foreground thread.
    let fg = GetForegroundWindow();
    let fg_thread = GetWindowThreadProcessId(fg, None);
    let me = GetCurrentThreadId();
    let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
    let _ = BringWindowToTop(h);
    let _ = SetForegroundWindow(h);
    if attached {
      let _ = AttachThreadInput(me, fg_thread, false);
    }
  }
}
