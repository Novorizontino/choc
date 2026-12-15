//! "Start with Windows" for the Microsoft Store (MSIX) build: the package's `StartupTask`
//! (`ChocStartup`, declared in packaging/store/AppxManifest.xml). A packaged app must not write
//! a WindowsApps path into the HKCU Run key, and Windows keeps the user's choice (Task Manager,
//! Settings > Apps > Startup) in the task itself.
//!
//! Explorer starts a StartupTask with the Run entries, after the desktop is up and its startup
//! delay: the Store build cannot start earlier. A scheduled task registered from the package would
//! outlive an uninstall (MSIX removes nothing it did not install) and would have to launch the exe
//! through an execution alias; it is not used. To keep the Windows taskbar from showing in the
//! meantime, Choc leaves it auto-hidden over a logoff (taskbar.rs, appbar.rs).
//!
//! The WinRT calls need package identity: unpackaged (a dev build with `store`) they fail, which
//! is logged and reported as "off".

use std::sync::atomic::{AtomicBool, Ordering};

use windows::ApplicationModel::{StartupTask, StartupTaskState};
use windows::core::h;

const DISABLED_BY_USER: &str =
  "O início com o Windows foi desativado fora do ChocBar. Ative em Configurações > Aplicativos > Inicialização.";
const DISABLED_BY_POLICY: &str = "O início com o Windows está bloqueado pela política do sistema.";
/// The packaged StartupTask passes no arguments; kept for the same API as autostart.rs.
pub const AT_LOGON_ARG: &str = "--at-logon";

/// Last known answer of `is_enabled`, for callers that must not block (session end).
static ON: AtomicBool = AtomicBool::new(false);

fn task() -> windows::core::Result<StartupTask> {
  StartupTask::GetAsync(h!("ChocStartup"))?.join()
}

fn state() -> Option<StartupTaskState> {
  match task().and_then(|t| t.State()) {
    Ok(s) => Some(s),
    Err(e) => {
      log::warn!("[autostart] StartupTask unavailable (not packaged?): {e}");
      None
    }
  }
}

fn is_on(s: StartupTaskState) -> bool {
  s == StartupTaskState::Enabled || s == StartupTaskState::EnabledByPolicy
}

/// Whether Choc starts with Windows. Any thread.
pub fn is_enabled() -> bool {
  let on = state().is_some_and(is_on);
  ON.store(on, Ordering::SeqCst);
  on
}

/// The answer of the last `is_enabled` / `set_enabled` / `repair`, without blocking.
pub fn cached() -> bool {
  ON.load(Ordering::SeqCst)
}

/// Turns starting with Windows on or off. Any thread (blocks on the WinRT call).
pub fn set_enabled(on: bool) -> Result<(), String> {
  let r = set_task(on);
  is_enabled();
  r
}

fn set_task(on: bool) -> Result<(), String> {
  let t = task().map_err(|e| e.to_string())?;
  let s = t.State().map_err(|e| e.to_string())?;
  if on {
    if s == StartupTaskState::DisabledByUser {
      return Err(DISABLED_BY_USER.into());
    }
    if s == StartupTaskState::DisabledByPolicy {
      return Err(DISABLED_BY_POLICY.into());
    }
    if is_on(s) {
      return Ok(());
    }
    let after = t.RequestEnableAsync().and_then(|op| op.join()).map_err(|e| e.to_string())?;
    if is_on(after) {
      Ok(())
    } else if after == StartupTaskState::DisabledByUser {
      Err(DISABLED_BY_USER.into())
    } else {
      Err(DISABLED_BY_POLICY.into())
    }
  } else {
    if s == StartupTaskState::EnabledByPolicy {
      return Err(DISABLED_BY_POLICY.into());
    }
    t.Disable().map_err(|e| e.to_string())
  }
}

/// Nothing to repair (the task belongs to the package, not to a path in the registry): only
/// fills the cache. Startup, on a worker thread.
pub fn repair() {
  is_enabled();
}
