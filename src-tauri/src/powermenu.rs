//! Win+X power-user menu: runs programs, documents, control panel items, snap-ins and URIs,
//! optionally elevated.

use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

/// `scheme:...` (ms-settings:, shell:, http:...), but not a drive path like `C:\...`.
fn is_uri(file: &str) -> bool {
  file.find(':').is_some_and(|i| i > 1 && !file[..i].contains(['\\', '/']))
}

fn has_ext(file: &str, ext: &str) -> bool {
  file.len() > ext.len() && file[file.len() - ext.len()..].eq_ignore_ascii_case(ext)
}

/// Routes snap-ins and control panel items through their hosts, which find them in System32
/// by name and accept the "runas" verb (a bare .msc / .cpl may have no runas handler).
fn resolve(file: &str, args: Option<&str>) -> (String, Option<String>) {
  let quoted = if file.contains(' ') { format!("\"{file}\"") } else { file.to_string() };
  let join = |host_args: String| match args {
    Some(a) if !a.trim().is_empty() => Some(format!("{host_args} {a}")),
    _ => Some(host_args),
  };
  if has_ext(file, ".msc") {
    ("mmc.exe".into(), join(quoted))
  } else if has_ext(file, ".cpl") {
    ("control.exe".into(), join(quoted))
  } else {
    (file.to_string(), args.filter(|a| !a.trim().is_empty()).map(str::to_string))
  }
}

/// ShellExecuteEx with "open", or "runas" when `elevated` (ignored for URIs). Blocks until the
/// UAC prompt is answered: call it off the main thread.
pub fn shell_execute(file: &str, args: Option<&str>, elevated: bool) -> Result<(), String> {
  let file = file.trim();
  if file.is_empty() {
    return Err("Nada para executar".into());
  }
  crate::com_init();
  let (target, params) = if is_uri(file) { (file.to_string(), None) } else { resolve(file, args) };
  // Unelevated programs start as Explorer's children (not Choc's), like the real taskbar.
  if !elevated {
    match crate::shellexec::open(&target, params.as_deref()) {
      Ok(()) => return Ok(()),
      Err(e) => log::info!("run via Explorer failed ({e}); starting {target} directly"),
    }
  }
  let verb = crate::wide(if elevated && !is_uri(file) { "runas" } else { "open" });
  let target_w = crate::wide(&target);
  let params_w = params.as_deref().map(crate::wide);
  let mut info = SHELLEXECUTEINFOW {
    cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
    fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
    lpVerb: PCWSTR(verb.as_ptr()),
    lpFile: PCWSTR(target_w.as_ptr()),
    lpParameters: params_w.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
    nShow: SW_SHOWNORMAL.0,
    ..Default::default()
  };
  match unsafe { ShellExecuteExW(&mut info) } {
    Ok(()) => Ok(()),
    Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Err("Operação cancelada".into()),
    Err(e) => Err(format!("Não foi possível abrir {file}: {}", e.message())),
  }
}

#[tauri::command]
pub async fn run_command(file: String, args: Option<String>, elevated: bool) -> Result<(), String> {
  tauri::async_runtime::spawn_blocking(move || shell_execute(&file, args.as_deref(), elevated))
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn uris() {
    assert!(is_uri("ms-settings:display"));
    assert!(is_uri("shell:Downloads"));
    assert!(!is_uri("C:\\Windows\\notepad.exe"));
    assert!(!is_uri("wt.exe"));
  }

  #[test]
  fn hosts() {
    assert_eq!(resolve("devmgmt.msc", None), ("mmc.exe".into(), Some("devmgmt.msc".into())));
    assert_eq!(resolve("appwiz.cpl", Some(",2")), ("control.exe".into(), Some("appwiz.cpl ,2".into())));
    assert_eq!(resolve("wt.exe", Some(" ")), ("wt.exe".into(), None));
  }
}
