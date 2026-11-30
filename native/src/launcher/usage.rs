//! Usage history (frecency + query -> choice). Pure logic plus a small JSON store.
//!
//! File: `usage.json` in `choc_core::config_dir()` (next to settings.json), shape
//! `{"v":1,"items":{"<id>":[[ms,"<normalised query>"],...]}}`, oldest launch first.

use super::rank::{DAY, norm};
use std::collections::HashMap;
use std::path::PathBuf;

const MAX_ENTRIES: usize = 500;
const MAX_LAUNCHES: usize = 20;
const MAX_AGE_DAYS: i64 = 90;

#[derive(Default, Clone, Debug)]
pub struct History {
  items: HashMap<String, Vec<(i64, String)>>,
}

pub fn now_ms() -> i64 {
  std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_millis() as i64)
    .unwrap_or(0)
}

fn path() -> PathBuf {
  choc_core::config_dir().join("usage.json")
}

impl History {
  /// Reads usage.json; a missing or corrupt file gives an empty history.
  pub fn load() -> Self {
    let items = std::fs::read_to_string(path())
      .ok()
      .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
      .filter(|v| v.get("v").and_then(|x| x.as_i64()) == Some(1))
      .and_then(|v| serde_json::from_value(v.get("items")?.clone()).ok())
      .unwrap_or_default();
    History { items }
  }

  /// Writes usage.json atomically (tmp + rename). Errors are ignored: ranking just forgets.
  pub fn save(&self) {
    let text = serde_json::json!({ "v": 1, "items": self.items }).to_string();
    let p = path();
    let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
      let _ = std::fs::rename(&tmp, &p);
    }
  }

  /// Records that `id` was launched after typing `query` (empty for the browse view), prunes and saves.
  #[allow(dead_code)]
  pub fn record_launch(&mut self, id: &str, query: &str) {
    self.record_at(id, query, now_ms());
    self.save();
  }

  /// Pure part of `record_launch` (no IO).
  pub fn record_at(&mut self, id: &str, query: &str, now: i64) {
    self.items.entry(id.to_string()).or_default().push((now, norm(query.trim())));
    self.prune(now);
  }

  /// Drops launches older than 90 days, keeps the last 20 per id and the 500 most recently used ids.
  pub fn prune(&mut self, now: i64) {
    self.items.retain(|_, ls| {
      ls.retain(|(t, _)| now - t < MAX_AGE_DAYS * DAY);
      if ls.len() > MAX_LAUNCHES {
        ls.drain(..ls.len() - MAX_LAUNCHES);
      }
      !ls.is_empty()
    });
    if self.items.len() > MAX_ENTRIES {
      let mut ids: Vec<(String, i64)> =
        self.items.iter().map(|(k, v)| (k.clone(), v.last().map(|l| l.0).unwrap_or(0))).collect();
      ids.sort_by_key(|a| std::cmp::Reverse(a.1));
      for (id, _) in ids.into_iter().skip(MAX_ENTRIES) {
        self.items.remove(&id);
      }
    }
  }

  #[allow(dead_code)]
  pub fn len(&self) -> usize {
    self.items.len()
  }

  /// `q` must be normalised (empty for the browse view).
  pub fn usage_boost(&self, id: &str, q: &str, now: i64) -> f64 {
    let Some(ls) = self.items.get(id).filter(|l| !l.is_empty()) else { return 0.0 };
    let mut sum = 0.0;
    let mut learned = false;
    for (t, lq) in ls {
      sum += 40.0 * 0.5f64.powf((now - t).max(0) as f64 / DAY as f64 / 7.0);
      if !q.is_empty() && !lq.is_empty() && q.starts_with(lq.as_str()) {
        learned = true;
      }
    }
    sum.min(400.0) + if learned { 250.0 } else { 0.0 }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  const NOW: i64 = 1_796_000_000_000;

  #[test]
  fn prune_keeps_limit() {
    let mut h = History::default();
    for i in 0..600 {
      h.items.insert(format!("i{i}"), vec![(NOW - i, String::new())]);
    }
    h.prune(NOW);
    assert_eq!(h.len(), 500);
    assert!(h.items.contains_key("i0") && !h.items.contains_key("i599"));
  }

  #[test]
  fn prune_old_and_cap_launches() {
    let mut h = History::default();
    h.items.insert("old".into(), vec![(NOW - 91 * DAY, String::new())]);
    h.items.insert("many".into(), (0..30).map(|i| (NOW - i, String::new())).collect());
    h.prune(NOW);
    assert!(!h.items.contains_key("old"));
    assert_eq!(h.items["many"].len(), 20);
  }

  #[test]
  fn json_roundtrip_shape() {
    let mut h = History::default();
    h.record_at("app:x", "  Édit ", NOW);
    let text = serde_json::json!({ "v": 1, "items": h.items }).to_string();
    assert!(text.contains("[[") && text.contains("edit"));
    let back: HashMap<String, Vec<(i64, String)>> =
      serde_json::from_value(serde_json::from_str::<serde_json::Value>(&text).unwrap()["items"].clone()).unwrap();
    assert_eq!(back["app:x"][0].1, "edit");
  }
}
