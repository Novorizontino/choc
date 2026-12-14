//! "Start with Windows" for the installer (GitHub) build.
//!
//! The launcher is a per-user Task Scheduler task with a logon trigger ("Choc (<user SID>)"):
//! Explorer starts the HKCU Run entries and the startup apps only after the desktop is up and
//! after its startup delay (Explorer\Serialize, about 10 s, longer on a busy logon), so with the
//! Run key the Windows taskbar showed for seconds before Choc. A logon task starts as soon as the
//! user signs in, at normal priority (Priority 4; the Task Scheduler default, 7, is below normal),
//! with no time limit and also on battery. Choc gets `--at-logon` and waits for Explorer's
//! taskbar before it starts (main.rs). A non-elevated user may register a task that runs as
//! themselves with a logon trigger for themselves ([MS-TSCH] 3.2.5.1.1), so no UAC prompt.
//!
//! The legacy `Choc` value under HKCU\...\CurrentVersion\Run (what older versions and the web
//! version wrote) is the fallback when the Task Scheduler refuses (policy, service off); a working
//! Run entry is migrated to the task at startup (`repair`), unless Task Manager or Settings turned
//! it off (Explorer\StartupApproved\Run, odd first byte = disabled), which is respected.
//!
//! No state goes to settings.json: the task and the registry are the state. The package's
//! registry writes are not virtualized (AppxManifest.xml), so these are real keys.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, HANDLE, HLOCAL, LocalFree, WIN32_ERROR};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Registry::{
  HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::System::TaskScheduler::{
  IRegisteredTask, ITaskFolder, ITaskService, TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN, TaskScheduler,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, PCWSTR, PWSTR, w};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const NAME: PCWSTR = w!("Choc");
/// The argument the logon task passes: Choc waits for Explorer's taskbar first (main.rs).
pub const AT_LOGON_ARG: &str = "--at-logon";

/// Last known answer of `is_enabled`, for callers that must not block (session end).
static ON: AtomicBool = AtomicBool::new(false);

fn check(r: WIN32_ERROR) -> Result<(), String> {
  if r.is_ok() || r == ERROR_FILE_NOT_FOUND { Ok(()) } else { Err(format!("registry error {}", r.0)) }
}

/// The command line in the Run value, if there is one.
fn run_value() -> Option<String> {
  let mut buf = [0u16; 1024];
  let mut size = (buf.len() * 2) as u32;
  let r = unsafe {
    RegGetValueW(HKEY_CURRENT_USER, RUN, NAME, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
  };
  if r.is_err() {
    return None;
  }
  let len = (size as usize / 2).min(buf.len());
  Some(String::from_utf16_lossy(&buf[..len]).trim_end_matches('\0').to_string())
}

/// Task Manager or Settings turned the entry off.
fn disabled_by_user() -> bool {
  let mut buf = [0u8; 16];
  let mut size = buf.len() as u32;
  let r = unsafe {
    RegGetValueW(HKEY_CURRENT_USER, APPROVED, NAME, RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
  };
  r.is_ok() && size > 0 && is_disabled_flag(buf[0])
}

fn is_disabled_flag(b: u8) -> bool {
  b & 1 == 1
}

/// The Run command for `exe`: quoted, so a path with spaces works.
fn command_for(exe: &std::path::Path) -> String {
  format!("\"{}\"", exe.display())
}

/// The exe path in a Run command (`"C:\x\choc.exe" args` or an unquoted path).
fn exe_of(command: &str) -> &str {
  let c = command.trim();
  match c.strip_prefix('"') {
    Some(rest) => rest.split('"').next().unwrap_or(rest),
    None => c,
  }
}

fn write_run(command: &str) -> Result<(), String> {
  let wide: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
  check(unsafe {
    RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ.0, Some(wide.as_ptr().cast()), (wide.len() * 2) as u32)
  })
}

fn delete_run() -> Result<(), String> {
  check(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) })?;
  check(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED, NAME) })
}

/// The Run entry is there and not turned off in Task Manager / Settings.
fn run_active() -> bool {
  run_value().is_some() && !disabled_by_user()
}

// --- The logon task -------------------------------------------------------------------------

/// The task's name: one task per user (the root folder is shared by every user of the PC).
fn task_name(sid: &str) -> String {
  format!("Choc ({sid})")
}

fn xml_escape(s: &str) -> String {
  s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

fn xml_unescape(s: &str) -> String {
  s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// The task definition: logon trigger and principal for `sid` only (what a non-admin may
/// register), the interactive token (no password, runs in the user's desktop session), normal
/// priority, no time limit (the default ends a task after 72 h), not tied to AC power.
fn task_xml(sid: &str, exe: &str) -> String {
  let sid = xml_escape(sid);
  let exe = xml_escape(exe);
  format!(
    r#"<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>Choc</Author>
    <Description>Inicia o Choc assim que você entra no Windows.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{sid}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>"{exe}"</Command>
      <Arguments>{AT_LOGON_ARG}</Arguments>
    </Exec>
  </Actions>
</Task>"#
  )
}

/// The exe in a task's XML (`<Command>`), unquoted and unescaped.
fn command_in_xml(xml: &str) -> Option<String> {
  let start = xml.find("<Command>")? + "<Command>".len();
  let len = xml[start..].find("</Command>")?;
  let cmd = xml_unescape(xml[start..start + len].trim());
  Some(cmd.trim_matches('"').to_string())
}

/// The SID of the user Choc runs as (`S-1-5-21-...`).
fn user_sid() -> Option<String> {
  unsafe {
    let mut token = HANDLE::default();
    OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
    // u64s: TOKEN_USER holds a pointer, the buffer must be aligned for it.
    let mut buf = [0u64; 64];
    let mut len = 0u32;
    let r = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), (buf.len() * 8) as u32, &mut len);
    let _ = CloseHandle(token);
    r.ok()?;
    let user = &*(buf.as_ptr() as *const TOKEN_USER);
    let mut s = PWSTR::null();
    ConvertSidToStringSidW(user.User.Sid, &mut s).ok()?;
    let out = s.to_string().ok();
    let _ = LocalFree(Some(HLOCAL(s.0.cast())));
    out
  }
}

/// COM for the current thread, released on drop only if this call initialized it (a thread that
/// is already STA, like the UI thread, keeps its apartment; the Task Scheduler works in both).
struct Com(bool);

impl Com {
  fn init() -> Self {
    Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
  }
}

impl Drop for Com {
  fn drop(&mut self) {
    if self.0 {
      unsafe { CoUninitialize() };
    }
  }
}

fn root_folder() -> windows::core::Result<ITaskFolder> {
  unsafe {
    let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
    let none = VARIANT::default();
    service.Connect(&none, &none, &none, &none)?;
    service.GetFolder(&BSTR::from("\\"))
  }
}

fn get_task(sid: &str) -> Option<IRegisteredTask> {
  let _com = Com::init();
  unsafe { root_folder().ok()?.GetTask(&BSTR::from(task_name(sid))).ok() }
}

fn task_enabled(sid: &str) -> bool {
  get_task(sid).is_some_and(|t| unsafe { t.Enabled() }.is_ok_and(|b| b.0 != 0))
}

fn task_exe(sid: &str) -> Option<String> {
  let t = get_task(sid)?;
  command_in_xml(&unsafe { t.Xml() }.ok()?.to_string())
}

fn register_task(sid: &str, exe: &std::path::Path) -> Result<(), String> {
  let _com = Com::init();
  let xml = task_xml(sid, &exe.display().to_string());
  let none = VARIANT::default();
  unsafe {
    root_folder()
      .and_then(|f| {
        f.RegisterTask(
          &BSTR::from(task_name(sid)),
          &BSTR::from(xml),
          TASK_CREATE_OR_UPDATE.0,
          &none,
          &none,
          TASK_LOGON_INTERACTIVE_TOKEN,
          &none,
        )
      })
      .map(|_| ())
      .map_err(|e| format!("task scheduler: {e}"))
  }
}

fn delete_task(sid: &str) -> Result<(), String> {
  let _com = Com::init();
  let folder = root_folder().map_err(|e| format!("task scheduler: {e}"))?;
  match unsafe { folder.DeleteTask(&BSTR::from(task_name(sid)), 0) } {
    Ok(()) => Ok(()),
    Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(()),
    Err(e) => Err(format!("task scheduler: {e}")),
  }
}

// --- Public API -----------------------------------------------------------------------------

/// Whether Choc starts with Windows (the logon task, or the Run entry). Any thread; blocks on the
/// Task Scheduler for a few ms.
pub fn is_enabled() -> bool {
  let on = user_sid().is_some_and(|sid| task_enabled(&sid)) || run_active();
  ON.store(on, Ordering::SeqCst);
  on
}

/// The answer of the last `is_enabled` / `set_enabled` / `repair`, without blocking.
pub fn cached() -> bool {
  ON.load(Ordering::SeqCst)
}

/// Turns starting with Windows on (for this exe) or off. Any thread.
pub fn set_enabled(on: bool) -> Result<(), String> {
  let sid = user_sid();
  let result = if on {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    match sid.as_deref().map(|s| register_task(s, &exe)) {
      Some(Ok(())) => delete_run(),
      other => {
        // The Task Scheduler is off or refused: the Run entry still starts Choc, later.
        if let Some(Err(e)) = other {
          log::warn!("[autostart] logon task refused, using the Run key: {e}");
        }
        write_run(&command_for(&exe)).and_then(|()| check(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED, NAME) }))
      }
    }
  } else {
    let task = sid.as_deref().map(delete_task).unwrap_or(Ok(()));
    delete_run().and(task)
  };
  is_enabled();
  result
}

/// Startup, on a worker thread: moves a working Run entry to the logon task, and points the task
/// or the Run entry at this exe when the one they name is gone (Choc moved to another folder). An
/// entry whose exe still exists is left on that exe, so a dev build does not take it over.
pub fn repair() {
  let current = std::env::current_exe().ok();
  let alive = |p: &str| std::path::Path::new(p).is_file();
  if let Some(sid) = user_sid() {
    if let Some(exe) = task_exe(&sid) {
      if !alive(&exe)
        && let Some(cur) = &current
        && let Err(e) = register_task(&sid, cur)
      {
        log::warn!("[autostart] task repair failed: {e}");
      }
    } else if run_active()
      && let Some(cmd) = run_value()
    {
      let from_run = std::path::PathBuf::from(exe_of(&cmd));
      let exe = if from_run.is_file() { Some(from_run) } else { current.clone() };
      if let Some(exe) = exe {
        match register_task(&sid, &exe).and_then(|()| delete_run()) {
          Ok(()) => log::info!("[autostart] moved from the Run key to the logon task"),
          Err(e) => log::warn!("[autostart] could not move to the logon task: {e}"),
        }
      }
    }
  }
  // Still on the Run key (no task, or the move failed): repair its path.
  if let Some(cmd) = run_value()
    && !alive(exe_of(&cmd))
    && let Some(cur) = &current
    && let Err(e) = write_run(&command_for(cur))
  {
    log::warn!("[autostart] repair failed: {e}");
  }
  is_enabled();
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn exe_of_quoted_and_bare() {
    assert_eq!(exe_of("\"C:\\Program Files\\Choc\\choc.exe\" --x"), "C:\\Program Files\\Choc\\choc.exe");
    assert_eq!(exe_of("C:\\Choc\\choc.exe"), "C:\\Choc\\choc.exe");
  }

  #[test]
  fn command_is_quoted() {
    assert_eq!(command_for(std::path::Path::new("C:\\a b\\choc.exe")), "\"C:\\a b\\choc.exe\"");
  }

  #[test]
  fn task_xml_is_per_user_and_fast() {
    let xml = task_xml("S-1-5-21-1-2-3-1001", "C:\\A & B\\choc.exe");
    assert_eq!(xml.matches("<UserId>S-1-5-21-1-2-3-1001</UserId>").count(), 2);
    assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
    assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
    assert!(xml.contains("<Priority>4</Priority>"));
    assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
    assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
    assert!(xml.contains("<Arguments>--at-logon</Arguments>"));
    assert!(!xml.contains("<Delay>"));
    assert!(xml.contains("A &amp; B"));
  }

  #[test]
  fn command_round_trips_through_the_xml() {
    let exe = "C:\\Users\\Zé & Cia\\Choc\\choc.exe";
    assert_eq!(command_in_xml(&task_xml("S-1", exe)).as_deref(), Some(exe));
    assert_eq!(command_in_xml("<Task/>"), None);
  }

  #[test]
  fn task_name_is_per_user() {
    assert_eq!(task_name("S-1-5-21-9"), "Choc (S-1-5-21-9)");
  }

  #[test]
  fn approved_flags() {
    assert!(!is_disabled_flag(0x02));
    assert!(!is_disabled_flag(0x06));
    assert!(is_disabled_flag(0x03));
  }
}

#[cfg(test)]
mod live {
  /// Touches the real logon task and HKCU Run key: `cargo test -- --ignored autostart_round_trip`.
  #[test]
  #[ignore]
  fn autostart_round_trip() {
    super::set_enabled(true).unwrap();
    assert!(super::is_enabled());
    super::set_enabled(false).unwrap();
    assert!(!super::is_enabled());
  }
}
