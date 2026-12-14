//! Hiding / restoring the native Windows taskbar.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Shell::{ABM_GETSTATE, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, IsWindowVisible, SW_HIDE, SW_SHOWNA, ShowWindow, ShowWindowAsync};
use windows::core::{PCWSTR, w};

/// User preference: Windows taskbar hidden while Choc runs.
static PREF_HIDDEN: AtomicBool = AtomicBool::new(false);
/// We currently have the taskbar hidden / auto-hide forced.
static APPLIED: AtomicBool = AtomicBool::new(false);
/// Auto-hide state before we changed it.
static PREV_AUTOHIDE: AtomicBool = AtomicBool::new(false);
/// The session is ending and Choc starts again at the next logon: leave Explorer's taskbar
/// auto-hidden (it keeps that across logons) so it does not show before Choc hides it.
static KEEP_FOR_LOGON: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Saved {
  hidden: bool,
  /// True while auto-hide is forced by us (so a crash doesn't lose the original state).
  applied: bool,
  prev_auto_hide: bool,
}

fn file() -> std::path::PathBuf {
  crate::config_dir().join("taskbar.json")
}

fn load() -> Saved {
  std::fs::read_to_string(file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save() {
  let s = Saved {
    hidden: PREF_HIDDEN.load(Ordering::SeqCst),
    applied: APPLIED.load(Ordering::SeqCst),
    prev_auto_hide: PREV_AUTOHIDE.load(Ordering::SeqCst),
  };
  if let Ok(json) = serde_json::to_string_pretty(&s) {
    let _ = std::fs::write(file(), json);
  }
}

fn own_pid() -> u32 {
  unsafe { windows::Win32::System::Threading::GetCurrentProcessId() }
}

fn find_all(class: PCWSTR, skip_ours: bool) -> Vec<HWND> {
  let mut out = Vec::new();
  let mut after: Option<HWND> = None;
  unsafe {
    while let Ok(h) = FindWindowExW(None, after, class, PCWSTR::null()) {
      if h.is_invalid() {
        break;
      }
      let mut pid = 0u32;
      windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(h, Some(&mut pid));
      if !(skip_ours && pid == own_pid()) {
        out.push(h);
      }
      after = Some(h);
    }
  }
  out
}

/// Explorer's primary Shell_TrayWnd (never our own tray host window of the same class).
pub fn explorer_tray() -> Option<HWND> {
  find_all(w!("Shell_TrayWnd"), true).into_iter().next()
}

fn all_taskbars() -> Vec<HWND> {
  let mut v = find_all(w!("Shell_TrayWnd"), true);
  v.extend(find_all(w!("Shell_SecondaryTrayWnd"), true));
  v
}

fn get_autohide() -> bool {
  let mut abd = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, ..Default::default() };
  if let Some(h) = explorer_tray() {
    abd.hWnd = h;
  }
  unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32 & ABS_AUTOHIDE != 0 }
}

fn set_autohide(on: bool) {
  let Some(h) = explorer_tray() else { return };
  let mut abd = APPBARDATA {
    cbSize: size_of::<APPBARDATA>() as u32,
    hWnd: h,
    lParam: LPARAM(if on { ABS_AUTOHIDE as isize } else { 0 }),
    ..Default::default()
  };
  unsafe {
    SHAppBarMessage(ABM_SETSTATE, &mut abd);
  }
}

fn show_all(show: bool) {
  for h in all_taskbars() {
    unsafe {
      let _ = ShowWindow(h, if show { SW_SHOWNA } else { SW_HIDE });
    }
  }
}

fn hide_native() {
  if !APPLIED.load(Ordering::SeqCst) {
    PREV_AUTOHIDE.store(get_autohide(), Ordering::SeqCst);
    APPLIED.store(true, Ordering::SeqCst);
    save();
  }
  set_autohide(true);
  show_all(false);
}

fn show_native() {
  if APPLIED.swap(false, Ordering::SeqCst) {
    set_autohide(PREV_AUTOHIDE.load(Ordering::SeqCst));
  }
  show_all(true);
}

/// Called once in setup: loads the preference and applies it. On Choc's first run for this user
/// (`first_run`, and no taskbar.json yet) the Windows taskbar starts hidden: Choc replaces it.
pub fn init(first_run: bool) {
  let mut s = load();
  if first_run && !file().exists() {
    s.hidden = true;
  }
  PREF_HIDDEN.store(s.hidden, Ordering::SeqCst);
  if s.applied {
    // Last run didn't restore (crash): keep the original auto-hide state.
    PREV_AUTOHIDE.store(s.prev_auto_hide, Ordering::SeqCst);
    APPLIED.store(true, Ordering::SeqCst);
  }
  if s.hidden {
    hide_native();
  } else if s.applied {
    show_native();
    save();
  }
}

/// Called after explorer restarts.
pub fn reapply() {
  if PREF_HIDDEN.load(Ordering::SeqCst) {
    set_autohide(true);
    show_all(false);
  }
}

/// Called periodically: explorer sometimes re-shows its taskbar (auto-hide reveal, settings).
pub fn enforce() {
  if APPLIED.load(Ordering::SeqCst) && PREF_HIDDEN.load(Ordering::SeqCst) {
    for h in all_taskbars() {
      unsafe {
        if IsWindowVisible(h).as_bool() {
          // Async: this runs every 250 ms on the tray thread, which must not wait on a hung
          // explorer.
          let _ = ShowWindowAsync(h, SW_HIDE);
        }
      }
    }
  }
}

/// Whether a session end may leave the taskbar auto-hidden: only while Choc hides it and will
/// start again at the next logon (`autostart`), and never when the Restart Manager closes Choc
/// (`close_app`: a Store update or an uninstall, after which Choc may not come back).
pub fn keep_hidden_at_session_end(close_app: bool, autostart: bool, applied: bool, hidden: bool) -> bool {
  !close_app && autostart && applied && hidden
}

/// Logoff or shutdown (appbar.rs, WM_ENDSESSION): the next `restore_for_exit` shows Explorer's
/// taskbar windows but leaves auto-hide on and taskbar.json "applied", so the next Choc still
/// knows the user's own setting and gives it back when the user turns hiding off or quits Choc.
/// If Choc does not start, the taskbar is still there at the screen edge; `--restore-taskbar`
/// (uninstaller, watchdog) restores it fully. Returns whether it is kept.
pub fn keep_for_next_logon(close_app: bool, autostart: bool) -> bool {
  let keep = keep_hidden_at_session_end(
    close_app,
    autostart,
    APPLIED.load(Ordering::SeqCst),
    PREF_HIDDEN.load(Ordering::SeqCst),
  );
  KEEP_FOR_LOGON.store(keep, Ordering::SeqCst);
  keep
}

/// Exit / panic: give the taskbar back, keep the preference for next start. Lock-free.
pub fn restore_for_exit() {
  if !APPLIED.load(Ordering::SeqCst) {
    return;
  }
  if KEEP_FOR_LOGON.load(Ordering::SeqCst) {
    // Auto-hide stays on (Explorer saves it for the next logon); the windows are shown so the
    // taskbar is reachable at the edge if the session goes on after all.
    show_all(true);
  } else {
    show_native();
  }
  save();
}

/// `choc.exe --restore-taskbar`: safety net after a crash. Also clears the preference.
pub fn restore_from_cli() {
  let s = load();
  PREV_AUTOHIDE.store(s.prev_auto_hide, Ordering::SeqCst);
  APPLIED.store(s.applied, Ordering::SeqCst);
  show_native();
  PREF_HIDDEN.store(false, Ordering::SeqCst);
  save();
}

pub fn get_windows_taskbar_hidden() -> bool {
  PREF_HIDDEN.load(Ordering::SeqCst)
}

/// True while Choc keeps the taskbar hidden through its forced auto-hide: other apps are then
/// told it is not auto-hide (tray.rs), as nothing can reveal it. Choc's own queries
/// (`get_autohide`, before APPLIED is set) always get the real state.
pub fn hides_autohide_from_apps() -> bool {
  APPLIED.load(Ordering::SeqCst) && PREF_HIDDEN.load(Ordering::SeqCst)
}

pub(crate) fn is_own_pid(pid: u32) -> bool {
  pid == own_pid()
}

/// Blocking.
pub fn set_windows_taskbar_hidden(hidden: bool) -> bool {
  PREF_HIDDEN.store(hidden, Ordering::SeqCst);
  if hidden { hide_native() } else { show_native() }
  save();
  let state = PREF_HIDDEN.load(Ordering::SeqCst);
  crate::events::emit(crate::Event::TaskbarHiddenChanged(state));
  state
}

#[cfg(test)]
mod tests {
  use super::keep_hidden_at_session_end as keep;

  #[test]
  fn keeps_auto_hide_only_for_a_logoff_with_autostart() {
    assert!(keep(false, true, true, true));
    // Store update / uninstall (Restart Manager): restore fully.
    assert!(!keep(true, true, true, true));
    // Choc will not start at the next logon.
    assert!(!keep(false, false, true, true));
    // Choc is not hiding the taskbar.
    assert!(!keep(false, true, false, true));
    assert!(!keep(false, true, true, false));
  }
}
