//! Diagnostics, only active with `--diag`: raw-input registrations (they must stay at zero or
//! the low-level keyboard hook dies) and process memory, logged now and then.

use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn enable() {
  ENABLED.store(true, Ordering::SeqCst);
}

pub fn enabled() -> bool {
  ENABLED.load(Ordering::SeqCst)
}

use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Input::{GetRegisteredRawInputDevices, RAWINPUTDEVICE};

/// Raw-input registrations of this process: (usage page, usage, flags, target hwnd).
pub fn raw_input_devices() -> Vec<(u16, u16, u32, isize)> {
  let size = size_of::<RAWINPUTDEVICE>() as u32;
  let mut n = 0u32;
  unsafe {
    GetRegisteredRawInputDevices(None, &mut n, size);
    if n == 0 {
      return Vec::new();
    }
    let mut list = vec![RAWINPUTDEVICE::default(); n as usize];
    let got = GetRegisteredRawInputDevices(Some(list.as_mut_ptr()), &mut n, size);
    if got == u32::MAX {
      return Vec::new();
    }
    list.truncate(got as usize);
    list.iter().map(|d| (d.usUsagePage, d.usUsage, d.dwFlags.0, d.hwndTarget.0 as isize)).collect()
  }
}

pub fn log_raw_input(when: &str) {
  if !enabled() {
    return;
  }
  let list = raw_input_devices();
  log::info!("[rawinput] {when}: {} registered {:?}", list.len(), list);
}

/// (private bytes, working set) in MB.
pub fn memory_mb() -> (f64, f64) {
  let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
  unsafe {
    let _ = K32GetProcessMemoryInfo(
      GetCurrentProcess(),
      &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
      size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
    );
  }
  (c.PrivateUsage as f64 / 1048576.0, c.WorkingSetSize as f64 / 1048576.0)
}
