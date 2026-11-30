//! Spike diagnostics: raw-input registrations, process memory, frame timing.

use std::cell::RefCell;
use std::time::{Duration, Instant};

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
  let list = raw_input_devices();
  eprintln!("[rawinput] {when}: {} registered {:?}", list.len(), list);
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

/// Frame timestamps per window, grouped into bursts (frames less than 120 ms apart).
pub struct FrameLog {
  name: &'static str,
  frames: Vec<Instant>,
}

thread_local! {
  static LOGS: RefCell<Vec<FrameLog>> = const { RefCell::new(Vec::new()) };
}

/// Records one frame of window `name`. UI thread.
pub fn frame(name: &'static str) {
  let now = Instant::now();
  LOGS.with(|l| {
    let mut l = l.borrow_mut();
    if let Some(log) = l.iter_mut().find(|x| x.name == name) {
      log.frames.push(now);
    } else {
      l.push(FrameLog { name, frames: vec![now] });
    }
  });
}

/// Prints and clears bursts that ended (or ran over 2 s). Call from a timer. UI thread.
pub fn flush_frames() {
  let now = Instant::now();
  LOGS.with(|l| {
    for log in l.borrow_mut().iter_mut() {
      let (Some(&first), Some(&last)) = (log.frames.first(), log.frames.last()) else { continue };
      if now - last < Duration::from_millis(120) && last - first < Duration::from_secs(2) {
        continue;
      }
      // Split into bursts at idle gaps over 100 ms.
      let mut start = 0;
      for i in 1..=log.frames.len() {
        if i < log.frames.len() && log.frames[i] - log.frames[i - 1] <= Duration::from_millis(100) {
          continue;
        }
        let burst = &log.frames[start..i];
        start = i;
        let n = burst.len();
        if n < 2 {
          continue;
        }
        let span = (burst[n - 1] - burst[0]).as_secs_f64() * 1000.0;
        let max = burst.windows(2).map(|w| (w[1] - w[0]).as_secs_f64() * 1000.0).fold(0.0, f64::max);
        eprintln!(
          "[fps] {}: {n} frames in {span:.0} ms = {:.1} fps, max gap {max:.1} ms",
          log.name,
          (n - 1) as f64 * 1000.0 / span
        );
      }
      log.frames.clear();
    }
  });
}
