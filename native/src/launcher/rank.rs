//! Launcher ranking: one scored list across apps, system settings, actions and files.
//! Port of src/launcher/rank.ts.
//!
//!   score = match_quality(0..1000) * source_weight + usage_boost
//!
//! match_quality (accent- and case-insensitive; query and names are normalised):
//!   exact name 1000 | name prefix 900 | word-start prefix or initials 800 | keyword exact 700 |
//!   substring 600 minus the position (down to 540) | keyword prefix 550 | fuzzy subsequence
//!   100..400 by gap density.
//! source_weight: app 1.0, system 0.9, action 0.9, file 0.6 (+0.1 when modified in the last 7 days).
//! usage_boost (frecency): sum over launches of 40 * 0.5^(age_days / 7), capped at 400, plus 250
//!   when chosen before for this exact query or a (non-empty) prefix of it.
//! Ties: shorter name, then alphabetical.

use super::usage::History;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Source {
  App,
  System,
  Action,
  File,
}

impl Source {
  pub fn weight(self) -> f64 {
    match self {
      Source::App => 1.0,
      Source::System | Source::Action => 0.9,
      Source::File => 0.6,
    }
  }
  /// Section title in the results list (pt-BR, as the web launcher).
  pub fn title(self) -> &'static str {
    match self {
      Source::App => "Apps",
      Source::System => "Configurações",
      Source::Action => "Ações",
      Source::File => "Arquivos",
    }
  }
  /// Max rows per section in the search view.
  pub fn cap(self) -> usize {
    match self {
      Source::App => 8,
      Source::System => 6,
      Source::Action => 4,
      Source::File => 8,
    }
  }
}

#[derive(Clone, Debug)]
pub struct Candidate {
  /// Stable id used for the usage history ("app:<id>", "sys:<id>", "act:<id>", "file:<path>").
  pub id: String,
  pub name: String,
  pub source: Source,
  /// Synonyms (matched without accents).
  pub keywords: Vec<String>,
  /// ms since epoch; files only.
  pub modified: Option<i64>,
  /// Drop the candidate when its match quality is below this (noisy sources). Default 1.
  pub min_match: u32,
  /// Minimum quality for candidates the backend already matched (files match on the path too).
  pub floor: u32,
}

impl Candidate {
  pub fn new(id: impl Into<String>, name: impl Into<String>, source: Source) -> Self {
    Candidate { id: id.into(), name: name.into(), source, keywords: vec![], modified: None, min_match: 1, floor: 0 }
  }
}

#[derive(Clone, Copy, Debug)]
pub struct Scored {
  /// Index into the candidate slice given to `rank_all`.
  pub index: usize,
  pub score: f64,
  #[allow(dead_code)]
  pub match_quality: u32,
}

/// Lowercase, accent-stripped (NFD, drop U+0300..U+036F).
pub fn norm(s: &str) -> String {
  s.nfd().filter(|c| !('\u{300}'..='\u{36f}').contains(c)).collect::<String>().to_lowercase()
}

pub const DAY: i64 = 86_400_000;

fn is_split(c: char) -> bool {
  c.is_whitespace() || matches!(c, '-' | '_' | '.' | '(' | ')' | '[' | ']' | '/' | '\\')
}

fn words_of(name: &str) -> Vec<&str> {
  name.split(is_split).filter(|w| !w.is_empty()).collect()
}

/// Do the space-separated query tokens each prefix a later word of the name, in order?
fn word_start(words: &[&str], tokens: &[&str]) -> bool {
  let mut from = 0;
  for t in tokens {
    let mut i = from;
    while i < words.len() && !words[i].starts_with(t) {
      i += 1;
    }
    if i >= words.len() {
      return false;
    }
    from = i + 1;
  }
  true
}

/// Fuzzy subsequence quality 100..400, or 0 when `q` is not a subsequence of `name`.
fn fuzzy(name: &str, q: &str) -> u32 {
  let q: Vec<char> = q.chars().collect();
  if q.len() < 2 {
    return 0;
  }
  let n: Vec<char> = name.chars().collect();
  let mut pos: isize = -1;
  let mut first: isize = -1;
  for ch in &q {
    let from = (pos + 1) as usize;
    match n.iter().skip(from).position(|c| c == ch) {
      Some(off) => pos = (from + off) as isize,
      None => return 0,
    }
    if first < 0 {
      first = pos;
    }
  }
  let density = q.len() as f64 / (pos - first + 1) as f64;
  (100.0 + 300.0 * density * if first == 0 { 1.0 } else { 0.85 }).round() as u32
}

fn name_quality(name: &str, q: &str) -> u32 {
  if name == q {
    return 1000;
  }
  if name.starts_with(q) {
    return 900;
  }
  let words = words_of(name);
  let tokens: Vec<&str> = q.split_whitespace().collect();
  if word_start(&words, &tokens) {
    return 800;
  }
  if !q.contains(' ') && q.chars().count() >= 2 {
    let initials: String = words.iter().filter_map(|w| w.chars().next()).collect();
    if initials.starts_with(q) {
      return 800;
    }
  }
  if let Some(byte) = name.find(q) {
    let at = name[..byte].chars().count().min(60) as u32;
    return 600 - at;
  }
  fuzzy(name, q)
}

/// Best quality over the name and the keywords. Inputs already normalised. 0 = no match.
pub fn match_quality(name: &str, q: &str, keywords: &[String]) -> u32 {
  if q.is_empty() {
    return 0;
  }
  let mut best = name_quality(name, q);
  for k in keywords {
    if k == q {
      best = best.max(700);
    } else if k.starts_with(q) || words_of(k).iter().any(|w| w.starts_with(q)) {
      best = best.max(550);
    }
  }
  best
}

fn source_weight(c: &Candidate, now: i64) -> f64 {
  let w = c.source.weight();
  match c.modified {
    Some(m) if c.source == Source::File && m != 0 && now - m < 7 * DAY => w + 0.1,
    _ => w,
  }
}

/// Matching candidates, best first. `query` is raw; `limit` applies to the whole list.
pub fn rank_all(cands: &[Candidate], query: &str, history: &History, now: i64, limit: Option<usize>) -> Vec<Scored> {
  let q = norm(query.trim());
  if q.is_empty() {
    return vec![];
  }
  let mut out = Vec::new();
  for (index, c) in cands.iter().enumerate() {
    let kws: Vec<String> = c.keywords.iter().map(|k| norm(k)).collect();
    let mut m = match_quality(&norm(&c.name), &q, &kws);
    if m < c.min_match {
      continue;
    }
    m = m.max(c.floor);
    let score = m as f64 * source_weight(c, now) + history.usage_boost(&c.id, &q, now);
    out.push(Scored { index, score, match_quality: m });
  }
  out.sort_by(|a, b| {
    let (ca, cb) = (&cands[a.index], &cands[b.index]);
    b.score
      .partial_cmp(&a.score)
      .unwrap_or(std::cmp::Ordering::Equal)
      .then_with(|| ca.name.chars().count().cmp(&cb.name.chars().count()))
      .then_with(|| norm(&ca.name).cmp(&norm(&cb.name)))
      .then_with(|| ca.name.cmp(&cb.name))
  });
  if let Some(l) = limit {
    out.truncate(l);
  }
  out
}

/// Empty query: ids with usage, most used first (at most `limit`, 6 in the launcher).
pub fn most_used(ids: &[String], history: &History, now: i64, limit: usize) -> Vec<String> {
  let mut v: Vec<(&String, f64)> =
    ids.iter().map(|id| (id, history.usage_boost(id, "", now))).filter(|(_, b)| *b > 0.0).collect();
  v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
  v.into_iter().take(limit).map(|(id, _)| id.clone()).collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  const NOW: i64 = 1_796_000_000_000;

  fn app(id: &str, name: &str) -> Candidate {
    Candidate::new(id, name, Source::App)
  }
  fn sys(id: &str, name: &str, kws: &[&str]) -> Candidate {
    let mut c = Candidate::new(id, name, Source::System);
    c.keywords = kws.iter().map(|s| s.to_string()).collect();
    c
  }
  fn cands() -> Vec<Candidate> {
    vec![
      app("code", "Visual Studio Code"),
      app("vs", "Visual Studio"),
      app("chrome", "Google Chrome"),
      app("calc", "Calculadora"),
      sys("devmgr", "Gerenciador de Dispositivos", &["device manager"]),
      sys("bt", "Bluetooth e dispositivos", &[]),
      Candidate::new("f1", "chrome-notes.txt", Source::File),
    ]
  }
  fn top(c: &[Candidate], q: &str, h: &History) -> Option<String> {
    rank_all(c, q, h, NOW, None).first().map(|s| c[s.index].id.clone())
  }
  fn t(q: &str) -> Option<String> {
    top(&cands(), q, &History::default())
  }

  #[test]
  fn basic_matches() {
    assert_eq!(t("visual studio").as_deref(), Some("vs"));
    assert_eq!(t("vsc").as_deref(), Some("code"));
    assert_eq!(t("gd").as_deref(), Some("devmgr"));
    assert_eq!(t("calculadora").as_deref(), Some("calc"));
    assert_eq!(t("Gerênciador").as_deref(), Some("devmgr"));
    assert_eq!(t("device manager").as_deref(), Some("devmgr"));
    assert_eq!(t("chrome").as_deref(), Some("chrome"));
    assert_eq!(t("gglchr").as_deref(), Some("chrome"));
    assert_eq!(t("zzzz"), None);
    assert_eq!(t("disp").as_deref(), Some("bt")); // shorter name wins
  }

  #[test]
  fn usage_boosts() {
    let c = cands();
    let mut h = History::default();
    for _ in 0..5 {
      h.record_at("vs", "vis", NOW - DAY);
    }
    assert_eq!(top(&c, "visual", &h).as_deref(), Some("vs"));
    let c2 = vec![app("a", "Notepad"), app("b", "Notes")];
    let mut h2 = History::default();
    h2.record_at("b", "no", NOW);
    assert_eq!(top(&c2, "not", &h2).as_deref(), Some("b"));
    let mut h3 = History::default();
    h3.record_at("x", "", NOW - 7 * DAY);
    assert_eq!(h3.usage_boost("x", "", NOW).round() as i64, 20);
  }

  #[test]
  fn qualities() {
    assert_eq!(match_quality("abc", "abc", &[]), 1000);
    assert_eq!(match_quality("abcd", "abc", &[]), 900);
    assert_eq!(match_quality("xx abc", "abc", &[]), 800);
    assert_eq!(match_quality("xxabc", "abc", &[]), 598);
    assert_eq!(match_quality("zzz", "kw", &["kw".to_string()]), 700);
    assert_eq!(match_quality("zzz", "k", &["kw".to_string()]), 550);
  }

  #[test]
  fn min_match_and_floor() {
    let mut f = Candidate::new("f", "report.txt", Source::File);
    f.floor = 300;
    assert!(rank_all(&[f], "zq", &History::default(), NOW, None).is_empty()); // no match at all
    let mut s = sys("s", "Wi-Fi", &[]);
    s.min_match = 550;
    assert!(rank_all(&[s], "wfi", &History::default(), NOW, None).is_empty()); // fuzzy < 550
  }
}
