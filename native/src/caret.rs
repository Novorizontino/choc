//! Where the user is typing: the text caret of another app's window, in physical screen px, and
//! the window that has the keyboard focus (so it can get it back when a popup closes).
//!
//! `capture_for` runs on the UI thread before a popup is shown. The caret comes from the
//! first source that knows it:
//! 1. `GetGUIThreadInfo` of the foreground thread: the system caret (classic Win32 edits, many
//!    native apps). Cheap, sends no message: done inline.
//! 2. MSAA `OBJID_CARET` of the focused window (Chromium / Electron, Office, Java, ...).
//! 3. UI Automation: the focused element's `TextPattern2` caret range, else its bounding
//!    rectangle (UWP / WinUI / XAML apps).
//!
//! 2 and 3 send messages to the target app (`WM_GETOBJECT`), which a frozen app never answers:
//! they run on a throwaway worker with COM of its own, and `capture_for` waits at most `COM_BUDGET`
//! for it (a late answer is dropped; the worker ends when the app answers). Nothing found: `None`,
//! the caller falls back to a centered popup.
//!
//! `restore_focus` gives the keyboard focus back to the recorded child (AttachThreadInput +
//! SetFocus): taking the foreground can leave the target thread with no focused control. Only an
//! activating popup needs it: the clipboard history (Win+V) never takes the foreground, so the
//! field keeps its focus (see popups.rs, non-activating popups).

use std::sync::mpsc;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{
  CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Ole::{SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetUBound, SafeArrayUnaccessData};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::{
  AccessibleObjectFromWindow, CUIAutomation, IAccessible, IUIAutomation, IUIAutomationTextPattern2, TextUnit_Character,
  UIA_TextPattern2Id,
};
use windows::Win32::UI::HiDpi::{GetWindowDpiAwarenessContext, LogicalToPhysicalPointForPerMonitorDPI, SetThreadDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
  GUITHREADINFO, GetClientRect, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, IsWindow,
  IsWindowVisible, OBJID_CARET,
};
use windows::core::Interface;

use crate::popups::Area;

/// The longest `capture` waits for the MSAA / UI Automation worker.
const COM_BUDGET: Duration = Duration::from_millis(150);

/// What was in front when a popup opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Target {
  /// The foreground window.
  pub fg: isize,
  /// Its thread's focused window (a child control, or `fg` itself); 0 when none.
  pub focus: isize,
  /// The caret (or the focused text element) in physical screen px.
  pub caret: Option<Area>,
}

// --- Pure checks --------------------------------------------------------------------------------------

/// A caret rectangle worth placing a popup by: not empty, not all zero, and not a whole window
/// (a focused element as big as half the screen tells nothing about where the text is).
pub fn plausible(r: Area, screen: Area) -> bool {
  let (w, h) = (r.right - r.left, r.bottom - r.top);
  if h <= 0 || w < 0 || (r.left == 0 && r.top == 0 && r.right == 0 && r.bottom == 0) {
    return false;
  }
  let (sw, sh) = ((screen.right - screen.left).max(1), (screen.bottom - screen.top).max(1));
  // Must touch the virtual screen, and not cover most of it.
  let on_screen = r.right > screen.left && r.left < screen.right && r.bottom > screen.top && r.top < screen.bottom;
  on_screen && h * 2 <= sh && (w as i64 * h as i64) * 4 <= sw as i64 * sh as i64
}

fn virtual_screen() -> Area {
  use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
  };
  unsafe {
    let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
    Area { left: x, top: y, right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN), bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN) }
  }
}

// --- Capture ------------------------------------------------------------------------------------------

/// The top-level window `fg` (the one a popup will give the foreground back to), its focused
/// control and its caret. UI thread; blocks at most ~150 ms.
pub fn capture_for(fg: isize) -> Target {
  let mut t = Target { fg, ..Default::default() };
  if fg == 0 {
    return t;
  }
  let hfg = HWND(fg as *mut _);
  let mut pid = 0u32;
  let tid = unsafe { GetWindowThreadProcessId(hfg, Some(&mut pid)) };
  if tid == 0 {
    return t;
  }
  let gti = thread_info(tid);
  if let Some(g) = gti {
    t.focus = g.hwndFocus.0 as isize;
  }
  let screen = virtual_screen();
  // 1. The system caret.
  if let Some(r) = gti.and_then(|g| system_caret(&g)).filter(|r| plausible(*r, screen)) {
    t.caret = Some(r);
    return t;
  }
  // Our own window in front: COM would call back into this (blocked) thread.
  if pid == unsafe { GetCurrentProcessId() } {
    return t;
  }
  // 2 and 3 on a worker, with a deadline.
  let target = if t.focus != 0 { t.focus } else { fg };
  let (tx, rx) = mpsc::channel();
  let spawned = std::thread::Builder::new().name("caret".into()).spawn(move || {
    let _ = tx.send(com_caret(target, fg, screen));
  });
  if spawned.is_ok() {
    t.caret = rx.recv_timeout(COM_BUDGET).ok().flatten();
  }
  t
}

fn thread_info(tid: u32) -> Option<GUITHREADINFO> {
  let mut g = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
  unsafe { GetGUIThreadInfo(tid, &mut g) }.ok().map(|_| g)
}

/// `rcCaret` (client coordinates of `hwndCaret`, in that window's DPI context) to physical
/// screen px.
fn system_caret(g: &GUITHREADINFO) -> Option<Area> {
  let h = g.hwndCaret;
  if h.is_invalid() {
    return None;
  }
  let rc = g.rcCaret;
  if rc.bottom <= rc.top {
    return None;
  }
  // A caret outside its own window's client area is a leftover (hidden, not moved yet).
  let mut client = RECT::default();
  if unsafe { GetClientRect(h, &mut client) }.is_ok()
    && (rc.top >= client.bottom || rc.bottom <= client.top || rc.left > client.right || rc.right < client.left)
  {
    return None;
  }
  let mut a = POINT { x: rc.left, y: rc.top };
  let mut b = POINT { x: rc.right.max(rc.left + 1), y: rc.bottom };
  unsafe {
    // In the window's own DPI context ClientToScreen gives its logical screen coordinates; the
    // conversion below then makes them physical (identity for per-monitor-aware windows).
    let old = SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(h));
    let ok = ClientToScreen(h, &mut a).as_bool() && ClientToScreen(h, &mut b).as_bool();
    if !old.is_invalid() {
      SetThreadDpiAwarenessContext(old);
    }
    if !ok {
      return None;
    }
    let _ = LogicalToPhysicalPointForPerMonitorDPI(Some(h), &mut a);
    let _ = LogicalToPhysicalPointForPerMonitorDPI(Some(h), &mut b);
  }
  Some(Area { left: a.x, top: a.y, right: b.x, bottom: b.y })
}

/// Worker: MSAA caret of `focus`, then UI Automation. Physical screen px.
fn com_caret(focus: isize, fg: isize, screen: Area) -> Option<Area> {
  let inited = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
  let r = msaa_caret(HWND(focus as *mut _))
    .filter(|r| plausible(*r, screen))
    .or_else(|| {
      // OBJID_CARET of the top-level window answers for some apps whose focus is a child.
      (focus != fg).then(|| msaa_caret(HWND(fg as *mut _))).flatten().filter(|r| plausible(*r, screen))
    })
    .or_else(|| uia_caret(screen));
  if inited {
    unsafe { CoUninitialize() };
  }
  r
}

fn msaa_caret(h: HWND) -> Option<Area> {
  unsafe {
    let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
    AccessibleObjectFromWindow(h, OBJID_CARET.0 as u32, &IAccessible::IID, &mut raw).ok()?;
    if raw.is_null() {
      return None;
    }
    let acc = IAccessible::from_raw(raw);
    let mut child = VARIANT::default();
    (*child.Anonymous.Anonymous).vt = VT_I4; // CHILDID_SELF (lVal 0)
    let (mut l, mut t, mut w, mut hh) = (0, 0, 0, 0);
    acc.accLocation(&mut l, &mut t, &mut w, &mut hh, &child).ok()?;
    if w == 0 && hh == 0 {
      return None;
    }
    Some(Area { left: l, top: t, right: l + w.max(1), bottom: t + hh })
  }
}

fn uia_caret(screen: Area) -> Option<Area> {
  unsafe {
    let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
    let el = uia.GetFocusedElement().ok()?;
    if el.CurrentProcessId().ok() == Some(GetCurrentProcessId() as i32) {
      return None;
    }
    if let Ok(tp) = el.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id) {
      let mut active = windows::core::BOOL(0);
      if let Ok(range) = tp.GetCaretRange(&mut active) {
        let mut r = range_rect(&range);
        if r.is_none() {
          // A degenerate range has no rectangle: take the character at the caret.
          let _ = range.ExpandToEnclosingUnit(TextUnit_Character);
          r = range_rect(&range).map(|a| Area { right: a.left + 1, ..a });
        }
        if let Some(r) = r.filter(|r| plausible(*r, screen)) {
          return Some(r);
        }
      }
    }
    let rc = el.CurrentBoundingRectangle().ok()?;
    Some(Area::from(rc)).filter(|r| plausible(*r, screen))
  }
}

/// First rectangle of a text range ([left, top, width, height] doubles, physical px).
fn range_rect(range: &windows::Win32::UI::Accessibility::IUIAutomationTextRange) -> Option<Area> {
  unsafe {
    let sa = range.GetBoundingRectangles().ok()?;
    if sa.is_null() {
      return None;
    }
    let mut out = None;
    if let Ok(ub) = SafeArrayGetUBound(sa, 1)
      && ub >= 3
    {
      let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
      if SafeArrayAccessData(sa, &mut data).is_ok() && !data.is_null() {
        let v = std::slice::from_raw_parts(data as *const f64, 4);
        let (l, t, w, h) = (v[0].round() as i32, v[1].round() as i32, v[2].round() as i32, v[3].round() as i32);
        if h > 0 {
          out = Some(Area { left: l, top: t, right: l + w.max(1), bottom: t + h });
        }
        let _ = SafeArrayUnaccessData(sa);
      }
    }
    let _ = SafeArrayDestroy(sa);
    out
  }
}

// --- Focus give-back ----------------------------------------------------------------------------------

/// Puts the keyboard focus back on `focus` (a control of the foreground window `fg`) when its
/// thread lost it. Call after the foreground went back to `fg`. Returns whether it acted.
pub fn restore_focus(fg: isize, focus: isize) -> bool {
  if fg == 0 || focus == 0 {
    return false;
  }
  let (hfg, hfocus) = (HWND(fg as *mut _), HWND(focus as *mut _));
  unsafe {
    if GetForegroundWindow() != hfg
      || !IsWindow(Some(hfocus)).as_bool()
      || !IsWindowVisible(hfocus).as_bool()
      || !IsWindowEnabled(hfocus).as_bool()
    {
      return false;
    }
    let tid = GetWindowThreadProcessId(hfocus, None);
    if tid == 0 || thread_info(tid).is_some_and(|g| g.hwndFocus == hfocus) {
      return false;
    }
    let me = GetCurrentThreadId();
    let attached = tid != me && AttachThreadInput(me, tid, true).as_bool();
    let _ = SetFocus(Some(hfocus));
    if attached {
      let _ = AttachThreadInput(me, tid, false);
    }
    true
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const SCREEN: Area = Area { left: 0, top: 0, right: 1920, bottom: 1080 };

  #[test]
  fn a_thin_caret_is_plausible() {
    assert!(plausible(Area { left: 500, top: 300, right: 501, bottom: 318 }, SCREEN));
    assert!(plausible(Area { left: 500, top: 300, right: 500, bottom: 318 }, SCREEN));
  }

  #[test]
  fn empty_zero_offscreen_and_huge_rects_are_not() {
    assert!(!plausible(Area { left: 0, top: 0, right: 0, bottom: 0 }, SCREEN));
    assert!(!plausible(Area { left: 10, top: 10, right: 20, bottom: 10 }, SCREEN));
    assert!(!plausible(Area { left: -32000, top: -32000, right: -31990, bottom: -31980 }, SCREEN));
    // a whole maximized window
    assert!(!plausible(Area { left: 0, top: 0, right: 1920, bottom: 1040 }, SCREEN));
    // a wide text box is fine
    assert!(plausible(Area { left: 100, top: 200, right: 1500, bottom: 240 }, SCREEN));
  }
}
