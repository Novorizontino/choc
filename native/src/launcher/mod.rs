// Wired in phase 3b: nothing here is used by the bar yet.
#![allow(dead_code)]
//! Launcher logic (no UI). Port of src/launcher/{rank,search,systemItems}.ts and the data side of
//! LauncherView.tsx. Behaviors the 3b view must reproduce:
//!
//! Modes: `search` (hotkey / search box, default) and `apps` (start-button style). Both reset on every
//! show: empty query, selection 0, power row closed, `History::load()` again, apps and pinned reloaded
//! (`choc_core::launcher::list_apps`, `choc_core::pinned`). Pinned changes refresh the pinned list.
//!
//! Empty query (browse view), sections in order, empty ones dropped:
//!   1. "Mais usados" (tiles): `most_used` over the ids `app:<id>` of all apps, limit 6.
//!   2. "Fixados" (tiles): pinned apps; usage id is `app:<id>` when an app with the same target
//!      exists, else `pin:<pinId>`. Launches `pinned.target`.
//!   3. "Todos os apps": apps in the order list_apps returns (already alphabetical), grouped under
//!      letter headers (first letter of the accent-stripped name, A-Z, otherwise `#`).
//!      Left/Right arrows move only inside the leading tile sections.
//!
//! Search (query non-empty after trim): pool = apps (`app:<id>`, source App) + SYSTEM_ITEMS
//! (`sys:<id>`, keywords, min_match 550) + system_actions (`act:<key>`, keywords, min_match 550) +
//! files (`file:<path>`, floor 300). Files: debounce 200 ms after the last keystroke, then
//! `choc_core::launcher::search_files(q, 8)` off the UI thread (any query length >= 1 after trim;
//! no minimum); stale results are dropped, error -> empty. `rank_all` -> sections: "Melhor resultado"
//! (the top item alone), then the rest grouped by source in order of first appearance (so groups are
//! ordered by best score), titled `Source::title`, each capped at `Source::cap`
//! (apps 8, system 6, actions 4, files 8), then a final "Web" row "Pesquisar na web: <q>"
//! (always present, not recorded in history). Selection wraps with Up/Down; mouse move selects.
//!
//! Enter (Ctrl+Enter = reveal, files only; other sources ignore Ctrl), then hide the launcher:
//!   app / pinned  -> `windows_list::launch(target)`   (blocking: run off the UI thread)
//!   system item   -> `run(&Action::Sys(item.action))`  (launch ms-settings:... or run_command)
//!   action        -> power: `launcher::power(name)`; Settings: open Choc settings (caller);
//!                    WinSettings: launch "ms-settings:"
//!   file          -> `windows_list::launch(path)`; with Ctrl `launcher::reveal_path(path)`
//!   web           -> `windows_list::launch(web_url(engine, q))`, engine = `settings.web_search`
//! History: before activating, every entry that has a usage id calls
//! `History::record_launch(usage_id, raw_query)` (query normalised inside; empty in the browse view).
//! Not recorded: the web row. Pinned tiles and "Mais usados" tiles record too.
//! Esc: closes the power row, else clears the query, else hides. Footer: power chips (first four
//! POWER_ACTIONS) and a gear that opens Choc settings.

pub mod items;
pub mod rank;
pub mod usage;

#[allow(unused_imports)]
pub use items::{ActionId, POWER_ACTIONS, SysAction, SystemAction, SystemItem, system_actions, system_items};
#[allow(unused_imports)]
pub use rank::{Candidate, Scored, Source, match_quality, most_used, norm, rank_all};
#[allow(unused_imports)]
pub use usage::{History, now_ms};

use choc_core::{launcher, powermenu, windows_list};

/// What an activated entry does. Build with the helpers below, execute with `run`.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
  /// Exe, .lnk, `shell:AppsFolder\..`, file path, URL or `ms-settings:` URI.
  Launch(String),
  /// Show the file in Explorer (Ctrl+Enter on a file).
  Reveal(String),
  /// A catalog entry (settings page or tool).
  Sys(SysAction),
  /// Power or Choc/Windows settings action.
  Act(ActionId),
}

/// Result of `run`; `OpenChocSettings` is left to the caller (it owns the settings window).
#[derive(Debug, PartialEq)]
pub enum Outcome {
  Done,
  OpenChocSettings,
}

/// Executes the action. Blocking (ShellExecute / COM): call it from a worker thread.
pub fn run(action: &Action) -> Result<Outcome, String> {
  match action {
    Action::Launch(t) => windows_list::launch(t.clone()).map(|_| Outcome::Done),
    Action::Reveal(p) => launcher::reveal_path(p.clone()).map(|_| Outcome::Done),
    Action::Sys(SysAction::Launch(t)) => windows_list::launch(t.clone()).map(|_| Outcome::Done),
    Action::Sys(SysAction::Run { file, args, elevated }) => {
      powermenu::run_command(file.to_string(), args.map(str::to_string), *elevated).map(|_| Outcome::Done)
    }
    Action::Act(ActionId::Settings) => Ok(Outcome::OpenChocSettings),
    Action::Act(ActionId::WinSettings) => windows_list::launch("ms-settings:".into()).map(|_| Outcome::Done),
    Action::Act(p) => launcher::power(p.power_name().unwrap_or_default().to_string()).map(|_| Outcome::Done),
  }
}

/// Action for an item ranked from the pool (`reveal` = Ctrl held; only files honour it).
pub fn file_action(path: &str, reveal: bool) -> Action {
  if reveal { Action::Reveal(path.to_string()) } else { Action::Launch(path.to_string()) }
}

/// Search URL for `settings.web_search` ("google" | "bing" | "duckduckgo"; anything else = google).
pub fn web_url(engine: &str, q: &str) -> String {
  let base = match engine {
    "bing" => "https://www.bing.com/search?q=",
    "duckduckgo" => "https://duckduckgo.com/?q=",
    _ => "https://www.google.com/search?q=",
  };
  format!("{base}{}", encode_uri_component(q))
}

/// Same output as JS `encodeURIComponent`.
fn encode_uri_component(s: &str) -> String {
  let mut out = String::new();
  for b in s.bytes() {
    if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
      out.push(b as char);
    } else {
      out.push_str(&format!("%{b:02X}"));
    }
  }
  out
}

/// Shortens a path to "C:\…\parent\file" style for display (max 52 chars, as the web version).
pub fn short_path(p: &str) -> String {
  short_path_max(p, 52)
}

pub fn short_path_max(p: &str, max: usize) -> String {
  let chars: Vec<char> = p.chars().collect();
  if chars.len() <= max {
    return p.to_string();
  }
  let parts: Vec<&str> = p.split(['\\', '/']).collect();
  if parts.len() <= 3 {
    let tail: String = chars[chars.len() - (max - 1)..].iter().collect();
    return format!("…{tail}");
  }
  let tail = parts[parts.len() - 2..].join("\\");
  format!("{}\\…\\{}", parts[0], tail).chars().take(max + 8).collect()
}

/// Section letter for the "all apps" list: A-Z of the accent-stripped first char, else '#'.
pub fn letter_of(name: &str) -> char {
  match norm(name).chars().next() {
    Some(c) if c.is_ascii_lowercase() => c.to_ascii_uppercase(),
    _ => '#',
  }
}

/// Builds the search pool candidates for the system catalog and actions (apps and files are added
/// by the caller since they carry the launch target). Ids: `sys:<id>`, `act:<key>`.
pub fn catalog_candidates() -> Vec<Candidate> {
  let mut v = Vec::new();
  for it in system_items() {
    let mut c = Candidate::new(format!("sys:{}", it.id), it.name, Source::System);
    c.keywords = it.keywords.iter().map(|s| s.to_string()).collect();
    c.min_match = 550;
    v.push(c);
  }
  for a in system_actions() {
    let mut c = Candidate::new(format!("act:{}", a.id.key()), a.label, Source::Action);
    c.keywords = a.keywords.iter().map(|s| s.to_string()).collect();
    c.min_match = 550;
    v.push(c);
  }
  v
}

/// Candidate for an app from `launcher::list_apps` (`app:<id>`).
pub fn app_candidate(a: &launcher::LaunchItem) -> Candidate {
  Candidate::new(format!("app:{}", a.id), a.name.clone(), Source::App)
}

/// Candidate for a file from `launcher::search_files` (`file:<path>`, floor 300).
pub fn file_candidate(f: &launcher::FileItem) -> Candidate {
  let mut c = Candidate::new(format!("file:{}", f.path), f.name.clone(), Source::File);
  c.floor = 300;
  c
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn web_urls() {
    assert_eq!(web_url("google", "a b&c"), "https://www.google.com/search?q=a%20b%26c");
    assert_eq!(web_url("bing", "x"), "https://www.bing.com/search?q=x");
    assert_eq!(web_url("duckduckgo", "ç"), "https://duckduckgo.com/?q=%C3%A7");
    assert!(web_url("other", "x").starts_with("https://www.google.com"));
  }

  #[test]
  fn short_paths() {
    assert_eq!(short_path("C:\\a\\b.txt"), "C:\\a\\b.txt");
    let long = "C:\\Users\\someone\\Documents\\projects\\deep\\folder\\structure\\report-final-v2.docx";
    assert_eq!(short_path(long), "C:\\…\\structure\\report-final-v2.docx");
  }

  #[test]
  fn catalog() {
    assert_eq!(system_items().len(), 77);
    assert_eq!(system_actions().len(), 7);
    let c = catalog_candidates();
    assert!(c.iter().any(|x| x.id == "sys:regedit") && c.iter().any(|x| x.id == "act:lock"));
    assert!(system_items().iter().find(|i| i.id == "regedit").unwrap().admin);
    // catalog entries need a real keyword/prefix match (min_match 550)
    let r = rank_all(&c, "bluetooth", &History::default(), 0, None);
    assert_eq!(c[r[0].index].id, "sys:bluetooth");
    assert!(rank_all(&c, "wfi", &History::default(), 0, None).is_empty());
  }

  #[test]
  fn letters() {
    assert_eq!(letter_of("Ágil"), 'A');
    assert_eq!(letter_of("7-Zip"), '#');
  }
}
