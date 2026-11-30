//! Small helpers shared by the WinRT-based modules (notifications, media).

use base64::Engine;
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

/// Runs `f` on a fresh thread in the multithreaded apartment and returns its result. Blocking
/// WinRT calls (`join`) are safe there, whatever apartment the calling thread is in.
pub fn mta<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
  std::thread::spawn(move || {
    mta_init();
    f()
  })
  .join()
  .ok()
}

/// `mta` without blocking an async runtime worker.
pub async fn mta_async<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
  tauri::async_runtime::spawn_blocking(move || mta(f)).await.ok().flatten()
}

/// Joins the MTA on the current thread (for long-lived worker threads).
pub fn mta_init() {
  let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// Reads a WinRT stream reference completely and returns it as a data URL.
pub fn stream_data_url(r: &IRandomAccessStreamReference) -> Option<String> {
  let stream = r.OpenReadAsync().ok()?.join().ok()?;
  let size = stream.Size().ok()?;
  if size == 0 || size > 8 * 1024 * 1024 {
    return None;
  }
  let reader = DataReader::CreateDataReader(&stream).ok()?;
  let loaded = reader.LoadAsync(size as u32).ok()?.join().ok()?;
  let mut buf = vec![0u8; loaded as usize];
  reader.ReadBytes(&mut buf).ok()?;
  let ct = stream.ContentType().map(|h| h.to_string()).unwrap_or_default();
  let ct = if ct.starts_with("image/") { ct } else { "image/png".to_string() };
  Some(format!("data:{ct};base64,{}", base64::engine::general_purpose::STANDARD.encode(&buf)))
}

/// WinRT DateTime (100 ns ticks since 1601-01-01 UTC) as ISO 8601 UTC.
pub fn iso8601(universal_time: i64) -> String {
  const EPOCH_DIFF: i64 = 116_444_736_000_000_000;
  let unix_ms = (universal_time - EPOCH_DIFF).div_euclid(10_000);
  let secs = unix_ms.div_euclid(1000);
  let ms = unix_ms.rem_euclid(1000);
  let days = secs.div_euclid(86_400);
  let sod = secs.rem_euclid(86_400);
  // Civil-from-days (Howard Hinnant).
  let z = days + 719_468;
  let era = z.div_euclid(146_097);
  let doe = z - era * 146_097;
  let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
  let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
  let mp = (5 * doy + 2) / 153;
  let d = doy - (153 * mp + 2) / 5 + 1;
  let m = if mp < 10 { mp + 3 } else { mp - 9 };
  let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
  format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z", sod / 3600, sod % 3600 / 60, sod % 60)
}

#[cfg(test)]
mod tests {
  #[test]
  fn iso() {
    // 2024-03-01T12:34:56.789Z
    let unix_ms: i64 = 1_709_296_496_789;
    assert_eq!(super::iso8601(unix_ms * 10_000 + 116_444_736_000_000_000), "2024-03-01T12:34:56.789Z");
  }
}
