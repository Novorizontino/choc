//! Crash watchdog. The main Choc process spawns `choc.exe --watchdog <pid>` right after it claims
//! the instance; the watchdog waits for that process to end and, if it died abnormally (Task
//! Manager, access violation, panic on the main thread), starts Choc again or, in a crash loop,
//! gives the Windows taskbar back. A clean exit (code 0) makes the watchdog leave at once: the
//! installer waits until no `choc.exe` runs.
//!
//! Args: `--watchdog <pid> [--restarts <n> --since <unix_secs>]`; the restarted Choc gets
//! `--after-crash --restarts <n> --since <unix_secs>` and forwards the counters to its own watchdog,
//! so the crash-loop limit (3 restarts in 120 s) holds across generations.
//!
//! Switches: release builds run it unless env `CHOC_WATCHDOG=0`; debug builds only with
//! `CHOC_WATCHDOG=1`. `CHOC_WATCHDOG_DRY=1` makes the watchdog only log what it would do (no
//! relaunch, no taskbar restore), for testing against a dummy process.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Restarts allowed inside one window before giving up and restoring the taskbar.
const MAX_RESTARTS: u32 = 3;
/// Length of the crash-loop window, in seconds.
const WINDOW_SECS: u64 = 120;
/// Exit code of a process ended by Ctrl+C / Ctrl+Break (STATUS_CONTROL_C_EXIT): user-initiated.
const STATUS_CONTROL_C_EXIT: u32 = 0xC000_013A;

/// What the command line asks of this process, as far as the watchdog is concerned.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Cli {
  /// `--watchdog <pid>`: run as the watchdog of that process.
  pub watch_pid: Option<u32>,
  /// `--restarts <n>`: restarts already done in the current window.
  pub restarts: Option<u32>,
  /// `--since <unix_secs>`: start of the current window.
  pub since: Option<u64>,
  /// `--after-crash`: this Choc was started by a watchdog.
  pub after_crash: bool,
}

/// Parses the watchdog-related flags; everything else is ignored. A flag with a missing or
/// malformed value counts as absent.
pub fn parse_args(args: &[String]) -> Cli {
  fn value<T: std::str::FromStr>(args: &[String], flag: &str) -> Option<T> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok())
  }
  Cli {
    watch_pid: value(args, "--watchdog"),
    restarts: value(args, "--restarts"),
    since: value(args, "--since"),
    after_crash: args.iter().any(|a| a == "--after-crash"),
  }
}

/// Whether the main process should spawn a watchdog. `env` is the value of `CHOC_WATCHDOG`.
pub fn enabled(debug_build: bool, env: Option<&str>) -> bool {
  match env.map(str::trim) {
    Some("1") => true,
    Some("0") => false,
    _ => !debug_build,
  }
}

/// What the watchdog does after the crash.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
  Restart { n: u32, since: u64 },
  GiveUp,
}

/// Restart-window decision. `restarts`/`since` come from the args (None for the first
/// generation); a window older than `WINDOW_SECS` (or in the future, a clock change) starts over.
pub fn decide(restarts: Option<u32>, since: Option<u64>, now: u64) -> Decision {
  let (count, start) = match (restarts, since) {
    (Some(r), Some(s)) if s <= now && now - s < WINDOW_SECS => (r, s),
    _ => (0, now),
  };
  if count >= MAX_RESTARTS { Decision::GiveUp } else { Decision::Restart { n: count + 1, since: start } }
}

/// True for exit codes that mean "the user (or Choc itself) ended it": 0 and Ctrl+C.
pub fn is_clean_exit(code: u32) -> bool {
  code == 0 || code == STATUS_CONTROL_C_EXIT
}

/// The args main forwards to its own watchdog, so the counters survive a restart.
pub fn forwarded_args(cli: &Cli) -> Vec<String> {
  let mut v = Vec::new();
  if let (Some(r), Some(s)) = (cli.restarts, cli.since) {
    v.extend(["--restarts".to_string(), r.to_string(), "--since".to_string(), s.to_string()]);
  }
  v
}

/// `args` without the crash counters (`--after-crash`, `--restarts <n>`, `--since <t>`): a new
/// version started by the updater must not inherit them.
pub fn strip_crash_args(args: &[String]) -> Vec<String> {
  let mut out = Vec::new();
  let mut it = args.iter();
  while let Some(a) = it.next() {
    match a.as_str() {
      "--after-crash" => {}
      "--restarts" | "--since" => {
        it.next();
      }
      _ => out.push(a.clone()),
    }
  }
  out
}

fn unix_now() -> u64 {
  SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn dry_run() -> bool {
  std::env::var("CHOC_WATCHDOG_DRY").is_ok_and(|v| v.trim() == "1")
}

/// Main side: starts `choc.exe --watchdog <our pid>`. Never fails the caller.
pub fn spawn_for_self(cli: &Cli) {
  use std::os::windows::process::CommandExt;
  use std::process::{Command, Stdio};
  const CREATE_NO_WINDOW: u32 = 0x0800_0000;

  if !enabled(cfg!(debug_assertions), std::env::var("CHOC_WATCHDOG").ok().as_deref()) {
    log::info!("[watchdog] disabled");
    return;
  }
  let exe = match std::env::current_exe() {
    Ok(p) => p,
    Err(e) => {
      log::warn!("[watchdog] current_exe failed: {e}");
      return;
    }
  };
  let pid = std::process::id().to_string();
  // The Child is dropped at once: dropping does not wait for or kill it.
  match Command::new(exe)
    .arg("--watchdog")
    .arg(&pid)
    .args(forwarded_args(cli))
    .creation_flags(CREATE_NO_WINDOW)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
  {
    Ok(_) => log::info!("[watchdog] started for pid {pid}"),
    Err(e) => log::warn!("[watchdog] could not start: {e}"),
  }
}

/// Watchdog side: blocks until `pid` ends, then acts. Returns when the watchdog is done.
pub fn run(pid: u32, cli: &Cli) {
  use windows::Win32::Foundation::CloseHandle;
  use windows::Win32::System::Threading::{
    GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
  };

  choc_core::logfile::init(env!("CARGO_PKG_VERSION"));
  let handle = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
    Ok(h) => h,
    Err(e) => {
      // Already gone (or never existed): we cannot know how it ended, so do nothing.
      log::warn!("[watchdog] cannot open pid {pid}: {e}");
      return;
    }
  };
  unsafe { WaitForSingleObject(handle, INFINITE) };
  let mut code = 0u32;
  let got = unsafe { GetExitCodeProcess(handle, &mut code) };
  unsafe {
    let _ = CloseHandle(handle);
  }
  if got.is_err() {
    log::warn!("[watchdog] GetExitCodeProcess failed for pid {pid}");
    return;
  }
  if is_clean_exit(code) {
    return;
  }
  if shutting_down() {
    return;
  }
  std::thread::sleep(Duration::from_secs(1));
  if shutting_down() {
    return;
  }
  if instance_running() {
    log::info!("[watchdog] pid {pid} ended with {code} ({code:#x}) but another Choc is already running");
    return;
  }
  let dry = dry_run();
  match decide(cli.restarts, cli.since, unix_now()) {
    Decision::Restart { n, since } => {
      log::warn!("[watchdog] Choc (pid {pid}) ended with exit code {code} ({code:#010X}): restarting ({n} of {MAX_RESTARTS})");
      if dry {
        log::info!("[watchdog] dry run: would relaunch with --after-crash --restarts {n} --since {since}");
        return;
      }
      relaunch(n, since);
    }
    Decision::GiveUp => {
      log::error!(
        "[watchdog] Choc (pid {pid}) ended with exit code {code} ({code:#010X}) and crashed {MAX_RESTARTS} times in {WINDOW_SECS} s: giving the Windows taskbar back"
      );
      if dry {
        log::info!("[watchdog] dry run: would restore the taskbar");
        return;
      }
      choc_core::taskbar::restore_from_cli();
    }
  }
}

fn relaunch(n: u32, since: u64) {
  use std::os::windows::process::CommandExt;
  use std::process::Command;
  const CREATE_NO_WINDOW: u32 = 0x0800_0000;
  let exe = match std::env::current_exe() {
    Ok(p) => p,
    Err(e) => {
      log::error!("[watchdog] current_exe failed, restoring the taskbar instead: {e}");
      choc_core::taskbar::restore_from_cli();
      return;
    }
  };
  let spawned = Command::new(exe)
    .args(["--after-crash", "--restarts", &n.to_string(), "--since", &since.to_string()])
    .creation_flags(CREATE_NO_WINDOW)
    .spawn();
  if let Err(e) = spawned {
    log::error!("[watchdog] relaunch failed, restoring the taskbar instead: {e}");
    choc_core::taskbar::restore_from_cli();
  }
}

fn shutting_down() -> bool {
  use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
  unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
}

/// True when some process holds the instance mutex (another Choc is running).
fn instance_running() -> bool {
  use windows::Win32::Foundation::CloseHandle;
  use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
  unsafe {
    match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, crate::INSTANCE_MUTEX) {
      Ok(h) => {
        let _ = CloseHandle(h);
        true
      }
      Err(_) => false,
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn a(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
  }

  #[test]
  fn parses_watchdog_args() {
    let c = parse_args(&a(&["choc.exe", "--watchdog", "123", "--restarts", "2", "--since", "1700000000"]));
    assert_eq!(c, Cli { watch_pid: Some(123), restarts: Some(2), since: Some(1_700_000_000), after_crash: false });
  }

  #[test]
  fn parses_after_crash_next_to_other_flags() {
    let c = parse_args(&a(&["choc.exe", "--renderer", "skia", "--after-crash", "--restarts", "1", "--since", "5", "--diag"]));
    assert!(c.after_crash);
    assert_eq!((c.restarts, c.since, c.watch_pid), (Some(1), Some(5), None));
  }

  #[test]
  fn bad_values_count_as_absent() {
    let c = parse_args(&a(&["choc.exe", "--watchdog", "abc", "--restarts", "--since"]));
    assert_eq!(c, Cli::default());
  }

  #[test]
  fn forwards_counters_only_as_a_pair() {
    let c = Cli { restarts: Some(2), since: Some(9), ..Cli::default() };
    assert_eq!(forwarded_args(&c), a(&["--restarts", "2", "--since", "9"]));
    assert!(forwarded_args(&Cli { restarts: Some(2), ..Cli::default() }).is_empty());
    assert!(forwarded_args(&Cli::default()).is_empty());
  }

  #[test]
  fn first_crash_restarts() {
    assert_eq!(decide(None, None, 1000), Decision::Restart { n: 1, since: 1000 });
  }

  #[test]
  fn counts_inside_the_window() {
    assert_eq!(decide(Some(1), Some(1000), 1050), Decision::Restart { n: 2, since: 1000 });
    assert_eq!(decide(Some(2), Some(1000), 1119), Decision::Restart { n: 3, since: 1000 });
  }

  #[test]
  fn gives_up_after_three_in_the_window() {
    assert_eq!(decide(Some(3), Some(1000), 1119), Decision::GiveUp);
  }

  #[test]
  fn old_window_resets() {
    assert_eq!(decide(Some(3), Some(1000), 1120), Decision::Restart { n: 1, since: 1120 });
    // A clock that went backwards also starts over.
    assert_eq!(decide(Some(3), Some(5000), 1000), Decision::Restart { n: 1, since: 1000 });
  }

  #[test]
  fn enable_decision() {
    assert!(enabled(false, None));
    assert!(!enabled(true, None));
    assert!(enabled(true, Some("1")));
    assert!(!enabled(false, Some("0")));
    assert!(enabled(false, Some("1")));
    assert!(enabled(false, Some("junk")));
    assert!(!enabled(true, Some("junk")));
  }

  #[test]
  fn strips_crash_args_only() {
    let got = strip_crash_args(&a(&["--after-crash", "--restarts", "2", "--diag", "--since", "100", "--renderer", "skia"]));
    assert_eq!(got, a(&["--diag", "--renderer", "skia"]));
  }

  #[test]
  fn clean_exit_codes() {
    assert!(is_clean_exit(0));
    assert!(is_clean_exit(0xC000_013A));
    assert!(!is_clean_exit(1));
    assert!(!is_clean_exit(101));
    assert!(!is_clean_exit(0xC000_0005));
  }
}
