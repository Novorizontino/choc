//! The order the user gave the tray icons (drag in the flyout), saved in tray_order.json as a
//! list of stable icon keys (`tray::TrayItem::key`: the icon's GUID, or its app's executable and
//! icon id, so the order survives restarts). Icons not in the list come after the listed ones,
//! in the order they appeared. Keys of icons that are gone keep their place in the list, so an
//! app that starts again gets its icon back where it was.

use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

/// Most keys kept (icons of apps that are not running stay listed until it grows past this).
const CAP: usize = 200;

static ORDER: LazyLock<Mutex<Option<Vec<String>>>> = LazyLock::new(|| Mutex::new(None));

fn file() -> PathBuf {
  crate::config_dir().join("tray_order.json")
}

/// The saved order (reads tray_order.json on first call).
pub fn get() -> Vec<String> {
  let mut guard = ORDER.lock().unwrap();
  guard
    .get_or_insert_with(|| std::fs::read_to_string(file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
    .clone()
}

fn save(list: Vec<String>) {
  if let Ok(json) = serde_json::to_string_pretty(&list) {
    let _ = std::fs::write(file(), json);
  }
  *ORDER.lock().unwrap() = Some(list);
}

/// The user dropped the visible icons into `visible` (their keys, in the new order): saves it,
/// keeping the place of the keys that are not visible now.
pub fn set_visible(visible: &[String]) {
  save(merge(&get(), visible));
}

/// `saved` with the visible keys rearranged into the order of `visible`. Keys not visible keep
/// their slots; visible keys never seen before go at the end.
pub fn merge(saved: &[String], visible: &[String]) -> Vec<String> {
  let mut slots: Vec<String> = saved.iter().filter(|k| !k.is_empty()).cloned().collect();
  slots.dedup();
  for k in visible {
    if !slots.contains(k) {
      slots.push(k.clone());
    }
  }
  let mut next = visible.iter();
  let mut out: Vec<String> =
    slots.into_iter().map(|k| if visible.contains(&k) { next.next().cloned().unwrap_or(k) } else { k }).collect();
  if out.len() > CAP {
    // Drop the oldest keys that are not visible, from the end.
    let mut extra = out.len() - CAP;
    let mut i = out.len();
    while extra > 0 && i > 0 {
      i -= 1;
      if !visible.contains(&out[i]) {
        out.remove(i);
        extra -= 1;
      }
    }
  }
  out
}

/// Sorts items by their key's place in `saved`; unlisted ones go last, in their current order.
pub fn sort_by_saved<T>(items: &mut [T], saved: &[String], key: impl Fn(&T) -> &str) {
  items.sort_by_key(|it| saved.iter().position(|k| k == key(it)).unwrap_or(usize::MAX));
}

#[cfg(test)]
mod tests {
  use super::*;

  fn v(s: &[&str]) -> Vec<String> {
    s.iter().map(|x| x.to_string()).collect()
  }

  #[test]
  fn first_order_is_just_the_visible_one() {
    assert_eq!(merge(&[], &v(&["b", "a", "c"])), v(&["b", "a", "c"]));
  }

  #[test]
  fn absent_icons_keep_their_slot() {
    // "x" is not running: a, x, b, c -> the user puts c first.
    assert_eq!(merge(&v(&["a", "x", "b", "c"]), &v(&["c", "a", "b"])), v(&["c", "x", "a", "b"]));
  }

  #[test]
  fn new_icons_are_appended() {
    assert_eq!(merge(&v(&["a", "b"]), &v(&["b", "n", "a"])), v(&["b", "n", "a"]));
    assert_eq!(merge(&v(&["a", "z", "b"]), &v(&["n", "b", "a"])), v(&["n", "z", "b", "a"]));
  }

  #[test]
  fn sorting_follows_the_saved_list_and_keeps_unknown_last() {
    let saved = v(&["c", "gone", "a"]);
    let mut items = vec!["a", "new1", "c", "new2"];
    sort_by_saved(&mut items, &saved, |s| s);
    assert_eq!(items, vec!["c", "a", "new1", "new2"]);
  }

  #[test]
  fn list_is_capped_without_losing_visible_keys() {
    let saved: Vec<String> = (0..CAP + 5).map(|i| format!("k{i}")).collect();
    let visible = v(&["k0", "k1"]);
    let out = merge(&saved, &visible);
    assert_eq!(out.len(), CAP);
    assert_eq!(&out[..2], &visible[..]);
  }
}
