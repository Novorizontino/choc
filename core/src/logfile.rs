//! File logger on top of the `log` crate: `%LOCALAPPDATA%\Choc\logs\choc.log`, rotated by size
//! (choc.log -> choc.1.log -> choc.2.log -> choc.3.log). The release exe has no console, so this
//! file is how a bug report comes with evidence. Logging must never stop Choc from starting: every
//! failure here is swallowed.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use log::{Level, LevelFilter, Log, Metadata, Record};

const MAX_BYTES: u64 = 1024 * 1024;
const KEEP: u32 = 3;
const FILE_NAME: &str = "choc.log";

/// %LOCALAPPDATA%\Choc\logs (temp dir when LOCALAPPDATA is missing), created on demand.
pub fn log_dir() -> PathBuf {
  let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
  let dir = base.join("Choc").join("logs");
  let _ = fs::create_dir_all(&dir);
  dir
}

/// Installs the logger once. Safe to call again; any failure to open the file is ignored.
pub fn init(version: &str) {
  static DONE: OnceLock<()> = OnceLock::new();
  if DONE.set(()).is_err() {
    return;
  }
  install(log_dir(), version);
}

fn install(dir: PathBuf, version: &str) {
  let Some(sink) = Sink::open(&dir, MAX_BYTES, KEEP) else { return };
  let logger = Box::leak(Box::new(FileLogger { sink: Mutex::new(sink), max_level: level_from_env() }));
  if log::set_logger(logger).is_err() {
    return;
  }
  log::set_max_level(logger.max_level);
  log::info!("Choc {version} started, pid {}", std::process::id());
}

fn level_from_env() -> LevelFilter {
  match std::env::var("CHOC_LOG").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
    Ok("trace") => LevelFilter::Trace,
    Ok("debug") => LevelFilter::Debug,
    Ok("warn") => LevelFilter::Warn,
    Ok("error") => LevelFilter::Error,
    _ => LevelFilter::Info,
  }
}

/// Third-party crates only get to speak up when something is wrong.
fn target_noisy(target: &str) -> bool {
  ["slint", "winit", "i_slint"].iter().any(|p| target == *p || target.starts_with(&format!("{p}_")) || target.starts_with(&format!("{p}::")))
}

struct FileLogger {
  sink: Mutex<Sink>,
  max_level: LevelFilter,
}

impl Log for FileLogger {
  fn enabled(&self, m: &Metadata) -> bool {
    m.level() <= self.max_level && (m.level() <= Level::Warn || !target_noisy(m.target()))
  }

  fn log(&self, r: &Record) {
    if !self.enabled(r.metadata()) {
      return;
    }
    let line = format_line(SystemTime::now(), r.level(), r.target(), &r.args().to_string());
    #[cfg(debug_assertions)]
    eprint!("{line}");
    if let Ok(mut s) = self.sink.lock() {
      s.write(&line);
    }
  }

  fn flush(&self) {}
}

/// `YYYY-MM-DD HH:MM:SS.mmm LEVEL target: message\n` (UTC). Extra lines of a message (a panic
/// backtrace) are indented, so every record still starts with a timestamp.
fn format_line(t: SystemTime, level: Level, target: &str, msg: &str) -> String {
  let ms = t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
  let (secs, milli) = (ms / 1000, ms % 1000);
  let (y, mo, d) = civil_from_days((secs / 86400) as i64);
  let rem = secs % 86400;
  let msg = msg.replace('\r', "").replace('\n', "\n    ");
  format!(
    "{y:04}-{mo:02}-{d:02} {:02}:{:02}:{:02}.{milli:03} {:<5} {target}: {msg}\n",
    rem / 3600,
    rem % 3600 / 60,
    rem % 60,
    level
  )
}

/// Days since 1970-01-01 to (year, month, day) in the proleptic Gregorian calendar.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
  let z = z + 719_468;
  let era = z.div_euclid(146_097);
  let doe = z.rem_euclid(146_097);
  let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
  let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
  let mp = (5 * doy + 2) / 153;
  let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
  let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
  (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The open log file plus a running byte count, so rotation needs no stat per write.
struct Sink {
  dir: PathBuf,
  file: File,
  bytes: u64,
  max: u64,
  keep: u32,
}

impl Sink {
  fn open(dir: &Path, max: u64, keep: u32) -> Option<Sink> {
    let _ = fs::create_dir_all(dir);
    let path = dir.join(FILE_NAME);
    if fs::metadata(&path).map(|m| m.len() > max).unwrap_or(false) {
      rotate(dir, keep);
    }
    let file = OpenOptions::new().create(true).append(true).open(&path).ok()?;
    let bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
    Some(Sink { dir: dir.to_path_buf(), file, bytes, max, keep })
  }

  fn write(&mut self, line: &str) {
    if self.bytes > self.max {
      rotate(&self.dir, self.keep);
      match OpenOptions::new().create(true).append(true).open(self.dir.join(FILE_NAME)) {
        Ok(f) => {
          self.file = f;
          self.bytes = 0;
        }
        // Keep writing to the old handle rather than lose lines.
        Err(_) => self.bytes = 0,
      }
    }
    if self.file.write_all(line.as_bytes()).is_ok() {
      let _ = self.file.flush();
      self.bytes += line.len() as u64;
    }
  }
}

fn old_name(n: u32) -> String {
  format!("choc.{n}.log")
}

/// choc.log -> choc.1.log -> ... -> choc.<keep>.log; the oldest is dropped.
fn rotate(dir: &Path, keep: u32) {
  let _ = fs::remove_file(dir.join(old_name(keep)));
  for n in (1..keep).rev() {
    let _ = fs::rename(dir.join(old_name(n)), dir.join(old_name(n + 1)));
  }
  let _ = fs::rename(dir.join(FILE_NAME), dir.join(old_name(1)));
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::time::Duration;

  fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("choc-logtest-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
  }

  #[test]
  fn line_format() {
    let t = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
    let l = format_line(t, Level::Warn, "choc_core::x", "boom\nsecond");
    assert_eq!(l, "2023-11-14 22:13:20.123 WARN  choc_core::x: boom\n    second\n");
  }

  #[test]
  fn date_conversion() {
    assert_eq!(civil_from_days(0), (1970, 1, 1));
    assert_eq!(civil_from_days(19_782), (2024, 2, 29));
  }

  #[test]
  fn rotates_and_keeps_three() {
    let dir = temp("rot");
    let mut s = Sink::open(&dir, 100, 3).unwrap();
    for i in 0..40 {
      s.write(&format!("line number {i:04} padding padding\n"));
    }
    for name in ["choc.log", "choc.1.log", "choc.2.log", "choc.3.log"] {
      assert!(dir.join(name).exists(), "{name} missing");
    }
    assert!(!dir.join("choc.4.log").exists());
    let newest = fs::read_to_string(dir.join("choc.log")).unwrap();
    assert!(newest.contains("0039"));
    let _ = fs::remove_dir_all(&dir);
  }

  #[test]
  fn rotates_oversized_file_on_open() {
    let dir = temp("open");
    fs::write(dir.join("choc.log"), vec![b'x'; 500]).unwrap();
    let s = Sink::open(&dir, 100, 3).unwrap();
    assert_eq!(s.bytes, 0);
    assert_eq!(fs::metadata(dir.join("choc.1.log")).unwrap().len(), 500);
    let _ = fs::remove_dir_all(&dir);
  }

  #[test]
  fn noisy_targets() {
    assert!(target_noisy("slint"));
    assert!(target_noisy("i_slint_core::x"));
    assert!(target_noisy("winit::platform"));
    assert!(!target_noisy("choc_core::keyhook"));
  }
}
