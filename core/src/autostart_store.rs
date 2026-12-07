//! "Start with Windows" for the Microsoft Store (MSIX) build: the package's `StartupTask`
//! (`ChocStartup`, declared in packaging/store/AppxManifest.xml). A packaged app must not write
//! a WindowsApps path into the HKCU Run key, and Windows keeps the user's choice (Task Manager,
//! Settings > Apps > Startup) in the task itself.
//!
//! The WinRT calls need package identity: unpackaged (a dev build with `store`) they fail, which
//! is logged and reported as "off".

use windows::ApplicationModel::{StartupTask, StartupTaskState};
use windows::core::h;

const DISABLED_BY_USER: &str =
  "O início com o Windows foi desativado fora do Choc. Ative em Configurações > Aplicativos > Inicialização.";
const DISABLED_BY_POLICY: &str = "O início com o Windows está bloqueado pela política do sistema.";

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
  state().is_some_and(is_on)
}

/// Turns starting with Windows on or off. Any thread (blocks on the WinRT call).
pub fn set_enabled(on: bool) -> Result<(), String> {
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

/// Nothing to repair: the task belongs to the package, not to a path in the registry.
pub fn repair() {}
