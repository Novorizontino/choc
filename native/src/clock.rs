//! Clock text (src/bar/Clock.tsx, pt-BR formats) and the tick schedule.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
  pub year: u16,
  pub month: u16,
  pub day: u16,
  pub hour: u16,
  pub minute: u16,
  pub second: u16,
  pub millis: u16,
}

pub fn now() -> LocalTime {
  let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
  LocalTime {
    year: t.wYear,
    month: t.wMonth,
    day: t.wDay,
    hour: t.wHour,
    minute: t.wMinute,
    second: t.wSecond,
    millis: t.wMilliseconds,
  }
}

/// `HH:MM[:SS]` in 24 h, or `hh:MM[:SS] AM/PM` (pt-BR with hour12).
pub fn format_time(t: &LocalTime, clock24h: bool, seconds: bool) -> String {
  let (h, suffix) = if clock24h {
    (t.hour, "")
  } else {
    let h12 = match t.hour % 12 {
      0 => 12,
      h => h,
    };
    (h12, if t.hour < 12 { " AM" } else { " PM" })
  };
  if seconds {
    format!("{h:02}:{:02}:{:02}{suffix}", t.minute, t.second)
  } else {
    format!("{h:02}:{:02}{suffix}", t.minute)
  }
}

/// Hour digits only (vertical bar): `HH`, or `hh` in 12 h.
pub fn format_hour(t: &LocalTime, clock24h: bool) -> String {
  let h = if clock24h {
    t.hour
  } else {
    match t.hour % 12 {
      0 => 12,
      h => h,
    }
  };
  format!("{h:02}")
}

/// `dd/mm` (vertical bar)
pub fn format_day_month(t: &LocalTime) -> String {
  format!("{:02}/{:02}", t.day, t.month)
}

/// `dd/mm/yyyy`
pub fn format_date(t: &LocalTime) -> String {
  format!("{:02}/{:02}/{:04}", t.day, t.month, t.year)
}

/// Milliseconds until the text changes (plus a small margin so the new second has begun).
pub fn next_tick_ms(seconds: bool, t: &LocalTime) -> u64 {
  let (step, into) = if seconds {
    (1000u64, t.millis as u64)
  } else {
    (60_000u64, t.second as u64 * 1000 + t.millis as u64)
  };
  step - into.min(step - 1) + 30
}

#[cfg(test)]
mod tests {
  use super::*;

  fn t(hour: u16, minute: u16, second: u16, millis: u16) -> LocalTime {
    LocalTime { year: 2026, month: 3, day: 9, hour, minute, second, millis }
  }

  #[test]
  fn formats_24h() {
    assert_eq!(format_time(&t(7, 5, 9, 0), true, false), "07:05");
    assert_eq!(format_time(&t(23, 59, 1, 0), true, true), "23:59:01");
  }

  #[test]
  fn formats_12h() {
    assert_eq!(format_time(&t(0, 5, 0, 0), false, false), "12:05 AM");
    assert_eq!(format_time(&t(12, 0, 0, 0), false, false), "12:00 PM");
    assert_eq!(format_time(&t(15, 45, 30, 0), false, true), "03:45:30 PM");
  }

  #[test]
  fn formats_date() {
    assert_eq!(format_date(&t(0, 0, 0, 0)), "09/03/2026");
  }

  #[test]
  fn formats_day_month_and_hour() {
    assert_eq!(format_day_month(&t(0, 0, 0, 0)), "09/03");
    assert_eq!(format_hour(&t(15, 0, 0, 0), false), "03");
    assert_eq!(format_hour(&t(15, 0, 0, 0), true), "15");
  }

  #[test]
  fn ticks_at_the_next_boundary() {
    assert_eq!(next_tick_ms(true, &t(1, 1, 1, 250)), 780);
    assert_eq!(next_tick_ms(false, &t(1, 1, 15, 500)), 44_530);
    assert_eq!(next_tick_ms(false, &t(1, 1, 0, 0)), 60_030);
  }
}
