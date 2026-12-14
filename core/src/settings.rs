//! User settings model: stored in settings.json next to pinned.json. Applying them to windows and
//! broadcasting `settings-changed` is the host app's job.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, RwLock};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
  pub accent: String,
  pub tint_opacity: f64,
  pub accent_tint: f64,
  pub material: String,
  pub theme: String,
  pub bar_height: f64,
  pub app_alignment: String,
  pub show_search_button: bool,
  pub show_task_view_button: bool,
  pub show_taskbar_toggle: bool,
  pub clock24h: bool,
  pub clock_seconds: bool,
  pub show_date: bool,
  pub replace_start_menu: bool,
  pub replace_search: bool,
  pub replace_notifications: bool,
  pub web_search: String,
  pub replace_quick_settings: bool,
  pub show_battery_percent: bool,
  pub replace_project_menu: bool,
  pub replace_power_menu: bool,
  pub replace_cast_menu: bool,
  pub replace_clipboard: bool,
  pub gel_refraction: f64,
  pub gel_blur: f64,
  pub bar_position: String,
  pub bar_all_monitors: bool,
  pub bar_auto_hide: bool,
  /// How long the pointer must rest on the screen edge before an auto-hide bar comes back:
  /// "fast", "normal" or "slow" (`REVEAL_DELAYS`).
  pub bar_reveal_delay: String,
  pub bar_style: String,
  /// Every style but mac: also show the mac style's menu bar on the top edge (it takes the
  /// status area); the style's own bar then shows only the apps. The mac style always has it.
  pub menu_bar: bool,
}

impl Default for Settings {
  fn default() -> Self {
    Self {
      accent: "#0f0f0f".into(),
      tint_opacity: 0.6,
      accent_tint: 0.45,
      material: "gel".into(),
      theme: "dark".into(),
      bar_height: 36.0,
      app_alignment: "center".into(),
      show_search_button: false,
      show_task_view_button: true,
      show_taskbar_toggle: false,
      clock24h: false,
      clock_seconds: false,
      show_date: true,
      replace_start_menu: true,
      replace_search: true,
      replace_notifications: true,
      web_search: "google".into(),
      replace_quick_settings: true,
      show_battery_percent: true,
      replace_project_menu: true,
      replace_power_menu: true,
      replace_cast_menu: true,
      replace_clipboard: true,
      gel_refraction: 0.6,
      gel_blur: 0.3,
      bar_position: "top".into(),
      bar_all_monitors: true,
      bar_auto_hide: false,
      bar_reveal_delay: "normal".into(),
      bar_style: "classic".into(),
      menu_bar: false,
    }
  }
}

/// The reveal delays of the auto-hide bars, with their dwell time on the edge in ms.
pub const REVEAL_DELAYS: [(&str, u32); 3] = [("fast", 100), ("normal", 250), ("slow", 500)];

/// The bar styles, in the order of the Slint `bar-style` index (see `bar_style_index`).
pub const BAR_STYLES: [&str; 7] = ["classic", "floating", "dock", "islands", "compact", "transparent", "mac"];

/// Indexes in `BAR_STYLES` of the dock and of the mac style.
pub const DOCK_STYLE: usize = 2;
pub const MAC_STYLE: usize = 6;

/// Logical thickness of the mac style's menu bar (it ignores `bar_height`).
pub const MENU_BAR_HEIGHT: f64 = 30.0;
/// Logical height of the mac style's dock (fixed, whatever the bar height setting says).
pub const MAC_DOCK_HEIGHT: f64 = 48.0;
/// Magnification of the mac dock's icon under the pointer (the plain dock style uses 1.4).
pub const MAC_DOCK_MAG: f64 = 1.7;
/// Room kept above the largest magnified icon inside the dock window, logical px.
const MAC_DOCK_OVERFLOW_MARGIN: f64 = 4.0;

/// How far the fully magnified icon of the mac dock rises above its capsule, logical px: the
/// icon (0.7 of the height, `BarLook.dock-ico`) times the magnification, plus its distance from
/// the capsule's screen-side edge (0.17 of the height, `BarLook.dock-m`), minus the capsule.
pub fn mac_dock_overflow() -> f64 {
  MAC_DOCK_HEIGHT * (0.17 + 0.7 * MAC_DOCK_MAG - 1.0)
}

/// The mac dock's inner gap (capsule to the rest of the screen): holds the overflow plus a margin.
pub fn mac_dock_gap_in() -> f64 {
  mac_dock_overflow().ceil() + MAC_DOCK_OVERFLOW_MARGIN
}

/// What a bar window is. The mac style (and any style with the menu bar option) shows two windows
/// per monitor, every other style one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
  /// The bar of every style but mac, laid out by the global settings (apps only when the menu
  /// bar option is on).
  Main,
  /// The menu bar on the top edge (mac, or the menu bar option). A registered AppBar that never
  /// auto-hides.
  MenuBar,
  /// Mac: the dock on the bottom edge. Apps only, always auto-hides.
  Dock,
}

/// How one bar window is laid out: each role resolves its own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarSpec {
  /// `EDGE_*`.
  pub edge: u32,
  /// Logical height of the bar proper (Slint `Theme.bar-h`).
  pub height: f64,
  /// Index in `BAR_STYLES` of the look the Slint bar draws (the placeholder classic one for the
  /// menu bar, the dock's for the dock).
  pub style: usize,
  /// (screen edge -> capsule, capsule -> the rest of the screen) in logical px.
  pub gaps: (f64, f64),
  pub auto_hide: bool,
  /// Shows only the app buttons (the mac dock, or the main bar when the menu bar option is on).
  pub apps_only: bool,
}

impl BarSpec {
  /// Logical thickness of the window and of the strip it reserves.
  pub fn thickness(&self) -> f64 {
    self.height + self.gaps.0 + self.gaps.1
  }
}

/// The roles a style shows on each monitor: the mac style always has its menu bar and dock; any
/// other style has its main bar, plus the menu bar when `menu_bar` (the option) is on.
pub fn roles_for(style: usize, menu_bar: bool) -> &'static [Role] {
  if style == MAC_STYLE {
    &[Role::MenuBar, Role::Dock]
  } else if menu_bar {
    &[Role::MenuBar, Role::Main]
  } else {
    &[Role::Main]
  }
}

/// The spec of `role` for a style index, edge, auto-hide state, bar height and menu bar option
/// (the global settings). `Main` is what those say, except with the menu bar option on (and a
/// style other than mac): it shows only the apps, and leaves the top edge to the menu bar.
pub fn spec_for(role: Role, style: usize, edge: u32, auto_hide: bool, bar_height: f64, menu_bar: bool) -> BarSpec {
  match role {
    Role::Main => {
      let with_menu = menu_bar && style != MAC_STYLE;
      BarSpec {
        edge: if with_menu && edge == EDGE_TOP { EDGE_BOTTOM } else { edge },
        height: bar_height,
        style,
        gaps: bar_gaps(BAR_STYLES[style.min(BAR_STYLES.len() - 1)]),
        auto_hide,
        apps_only: with_menu,
      }
    }
    Role::MenuBar => BarSpec {
      edge: EDGE_TOP,
      height: MENU_BAR_HEIGHT,
      style: 0,
      gaps: (0.0, 0.0),
      auto_hide: false,
      apps_only: false,
    },
    Role::Dock => BarSpec {
      edge: EDGE_BOTTOM,
      height: MAC_DOCK_HEIGHT,
      style: DOCK_STYLE,
      gaps: (bar_gaps("dock").0, mac_dock_gap_in()),
      auto_hide: true,
      apps_only: true,
    },
  }
}

/// The spec of `role` for the current settings (lock-free, any thread).
pub fn bar_spec(role: Role) -> BarSpec {
  spec_for(role, bar_style(), bar_edge(), bar_auto_hide(), bar_height(), menu_bar())
}

/// The roles of the current style and menu bar option.
pub fn current_roles() -> &'static [Role] {
  roles_for(bar_style(), menu_bar())
}

/// (screen edge -> capsule, capsule -> the rest of the screen) in logical px for a style: the
/// room a bar adds around its `bar_height` thickness. The single source for the Slint layout, the
/// reserved AppBar strip and the window size. Unknown styles count as classic.
pub fn bar_gaps(style: &str) -> (f64, f64) {
  match style {
    "floating" | "islands" | "compact" => (8.0, 6.0),
    "dock" => (8.0, 10.0),
    _ => (0.0, 0.0),
  }
}

/// Index of a style in `BAR_STYLES` (classic for an unknown one).
pub fn bar_style_index(style: &str) -> usize {
  BAR_STYLES.iter().position(|s| *s == style).unwrap_or(0)
}

fn one_of(value: &str, allowed: &[&str], fallback: &str) -> String {
  if allowed.contains(&value) { value.to_string() } else { fallback.to_string() }
}

fn unit(v: f64, fallback: f64) -> f64 {
  if v.is_finite() { v.clamp(0.0, 1.0) } else { fallback }
}

impl Settings {
  /// Every style but classic and transparent draws capsules (the mac style counts: its windows
/// use the gel material and keep a full-size region).
  pub fn is_shaped(&self) -> bool {
    !matches!(self.bar_style.as_str(), "classic" | "transparent")
  }

  /// Whether the bar must auto-hide whatever `bar_auto_hide` says: the dock and compact styles,
  /// which leave most of the edge empty, always slide away (the stored toggle is kept).
  pub fn forces_auto_hide(&self) -> bool {
    matches!(self.bar_style.as_str(), "dock" | "compact")
  }

  /// Whether the bars auto-hide: the toggle, or a style that forces it.
  pub fn effective_auto_hide(&self) -> bool {
    self.bar_auto_hide || self.forces_auto_hide()
  }

  /// Whether the bar window keeps a full-size window region (no DWM shadow or frame around the
  /// transparent parts): every style but classic.
  pub fn keeps_region(&self) -> bool {
    self.bar_style != "classic"
  }

  /// The material the windows use: the stored `material`, except that the styles other than
  /// classic use the gel material in place of the native acrylic / mica / blur. The stored value
  /// is left alone, so going back to classic restores it.
  pub fn effective_material(&self) -> String {
    if self.bar_style == "classic" || !matches!(self.material.as_str(), "acrylic" | "mica" | "blur") {
      self.material.clone()
    } else {
      "gel".into()
    }
  }

  /// The system backdrop of the bar windows: the effective material, but none behind the
  /// transparent style (it draws no background).
  pub fn bar_material(&self) -> String {
    if self.bar_style == "transparent" { "none".into() } else { self.effective_material() }
  }

  /// Clamps numbers and replaces unknown enum values with the defaults.
  fn sanitized(mut self) -> Self {
    let d = Settings::default();
    let accent = self.accent.trim().to_ascii_lowercase();
    let hex = accent.strip_prefix('#').unwrap_or(&accent);
    self.accent = match hex.len() {
      6 if hex.chars().all(|c| c.is_ascii_hexdigit()) => format!("#{hex}"),
      3 if hex.chars().all(|c| c.is_ascii_hexdigit()) => {
        format!("#{}", hex.chars().flat_map(|c| [c, c]).collect::<String>())
      }
      _ => d.accent.clone(),
    };
    self.tint_opacity = unit(self.tint_opacity, d.tint_opacity);
    self.accent_tint = unit(self.accent_tint, d.accent_tint);
    self.gel_refraction = unit(self.gel_refraction, d.gel_refraction);
    self.gel_blur = unit(self.gel_blur, d.gel_blur);
    self.bar_height =
      if self.bar_height.is_finite() { self.bar_height.round().clamp(32.0, 56.0) } else { d.bar_height };
    self.material = one_of(&self.material, &["acrylic", "mica", "blur", "none", "gel"], &d.material);
    self.theme = one_of(&self.theme, &["auto", "dark", "light"], &d.theme);
    self.app_alignment = one_of(&self.app_alignment, &["left", "center"], &d.app_alignment);
    self.bar_position = one_of(&self.bar_position, &["top", "bottom", "left", "right"], &d.bar_position);
    self.bar_style = one_of(&self.bar_style, &BAR_STYLES, &d.bar_style);
    let delays: Vec<&str> = REVEAL_DELAYS.iter().map(|(n, _)| *n).collect();
    self.bar_reveal_delay = one_of(&self.bar_reveal_delay, &delays, &d.bar_reveal_delay);
    self.web_search = one_of(&self.web_search, &["google", "bing", "duckduckgo"], &d.web_search);
    self
  }
}

static SETTINGS: LazyLock<RwLock<Settings>> = LazyLock::new(|| {
  let s = load();
  publish_flags(&s);
  RwLock::new(s)
});

// Lock-free copies read by the keyboard hook and the AppBar code.
static REPLACE_START: AtomicBool = AtomicBool::new(true);
static REPLACE_SEARCH: AtomicBool = AtomicBool::new(true);
static REPLACE_NOTIFICATIONS: AtomicBool = AtomicBool::new(true);
static REPLACE_QUICK: AtomicBool = AtomicBool::new(true);
static REPLACE_PROJECT: AtomicBool = AtomicBool::new(true);
static REPLACE_POWER: AtomicBool = AtomicBool::new(true);
static REPLACE_CAST: AtomicBool = AtomicBool::new(true);
static REPLACE_CLIPBOARD: AtomicBool = AtomicBool::new(true);
static BAR_HEIGHT: AtomicU32 = AtomicU32::new(40);
static BAR_EDGE: AtomicU32 = AtomicU32::new(EDGE_TOP);
static BAR_ALL_MONITORS: AtomicBool = AtomicBool::new(false);
static BAR_AUTO_HIDE: AtomicBool = AtomicBool::new(false);
static BAR_REVEAL_MS: AtomicU32 = AtomicU32::new(250);
static BAR_STYLE: AtomicU32 = AtomicU32::new(0);
static MENU_BAR: AtomicBool = AtomicBool::new(false);

/// Screen edges, with the values of the shell's ABE_* constants.
pub const EDGE_LEFT: u32 = 0;
pub const EDGE_TOP: u32 = 1;
pub const EDGE_RIGHT: u32 = 2;
pub const EDGE_BOTTOM: u32 = 3;

fn edge_of(position: &str) -> u32 {
  match position {
    "left" => EDGE_LEFT,
    "right" => EDGE_RIGHT,
    "bottom" => EDGE_BOTTOM,
    _ => EDGE_TOP,
  }
}

fn publish_flags(s: &Settings) {
  REPLACE_START.store(s.replace_start_menu, Ordering::SeqCst);
  REPLACE_SEARCH.store(s.replace_search, Ordering::SeqCst);
  REPLACE_NOTIFICATIONS.store(s.replace_notifications, Ordering::SeqCst);
  REPLACE_QUICK.store(s.replace_quick_settings, Ordering::SeqCst);
  REPLACE_PROJECT.store(s.replace_project_menu, Ordering::SeqCst);
  REPLACE_POWER.store(s.replace_power_menu, Ordering::SeqCst);
  REPLACE_CAST.store(s.replace_cast_menu, Ordering::SeqCst);
  REPLACE_CLIPBOARD.store(s.replace_clipboard, Ordering::SeqCst);
  BAR_HEIGHT.store(s.bar_height as u32, Ordering::SeqCst);
  BAR_EDGE.store(edge_of(&s.bar_position), Ordering::SeqCst);
  BAR_ALL_MONITORS.store(s.bar_all_monitors, Ordering::SeqCst);
  BAR_AUTO_HIDE.store(s.effective_auto_hide(), Ordering::SeqCst);
  let reveal = REVEAL_DELAYS.iter().find(|(n, _)| *n == s.bar_reveal_delay).map_or(250, |(_, ms)| *ms);
  BAR_REVEAL_MS.store(reveal, Ordering::SeqCst);
  BAR_STYLE.store(bar_style_index(&s.bar_style) as u32, Ordering::SeqCst);
  MENU_BAR.store(s.menu_bar, Ordering::SeqCst);
}

fn path() -> std::path::PathBuf {
  crate::config_dir().join("settings.json")
}

/// settings.json did not exist when the settings were loaded (`is_first_run`).
static NO_FILE_AT_LOAD: AtomicBool = AtomicBool::new(false);

fn load() -> Settings {
  NO_FILE_AT_LOAD.store(!path().exists(), Ordering::SeqCst);
  let parsed = std::fs::read_to_string(path()).ok().map(|text| serde_json::from_str::<Settings>(&text));
  match parsed {
    Some(Ok(s)) => s.sanitized(),
    Some(Err(e)) => {
      // Unreadable settings: the defaults are used and the next save overwrites the file. Keep a
      // copy so nothing the user set is lost for good.
      log::warn!("[settings] settings.json could not be parsed ({e}); using the defaults, copy kept as settings.json.bad");
      let _ = std::fs::copy(path(), path().with_extension("json.bad"));
      Settings::default().sanitized()
    }
    None => Settings::default().sanitized(),
  }
}

fn save(s: &Settings) -> Result<(), String> {
  let text = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
  let tmp = path().with_extension("json.tmp");
  std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
  std::fs::rename(&tmp, path()).map_err(|e| e.to_string())
}

pub fn current() -> Settings {
  SETTINGS.read().unwrap().clone()
}

/// Forces the settings to load (and the atomics to be filled) at startup.
pub fn init() {
  LazyLock::force(&SETTINGS);
}

/// First run of Choc for this user: there was no settings.json at startup (an update from the
/// web version keeps its file) and nothing has been saved since. Call after `init`.
pub fn is_first_run() -> bool {
  NO_FILE_AT_LOAD.load(Ordering::SeqCst) && !path().exists()
}

/// Writes the current settings to settings.json (so the next start is not a first run).
pub fn save_current() -> Result<(), String> {
  save(&current())
}

pub fn replace_start() -> bool {
  REPLACE_START.load(Ordering::SeqCst)
}
pub fn replace_search() -> bool {
  REPLACE_SEARCH.load(Ordering::SeqCst)
}
pub fn replace_notifications() -> bool {
  REPLACE_NOTIFICATIONS.load(Ordering::SeqCst)
}
pub fn replace_quick() -> bool {
  REPLACE_QUICK.load(Ordering::SeqCst)
}
pub fn replace_project() -> bool {
  REPLACE_PROJECT.load(Ordering::SeqCst)
}
pub fn replace_power() -> bool {
  REPLACE_POWER.load(Ordering::SeqCst)
}
pub fn replace_cast() -> bool {
  REPLACE_CAST.load(Ordering::SeqCst)
}
pub fn replace_clipboard() -> bool {
  REPLACE_CLIPBOARD.load(Ordering::SeqCst)
}
/// Logical bar height (32..56).
pub fn bar_height() -> f64 {
  BAR_HEIGHT.load(Ordering::SeqCst) as f64
}

/// Edge the bars dock to (`EDGE_*`, i.e. ABE_*).
pub fn bar_edge() -> u32 {
  BAR_EDGE.load(Ordering::SeqCst)
}
pub fn bar_all_monitors() -> bool {
  BAR_ALL_MONITORS.load(Ordering::SeqCst)
}
pub fn bar_auto_hide() -> bool {
  BAR_AUTO_HIDE.load(Ordering::SeqCst)
}
/// How long (ms) the pointer must rest on the screen edge before an auto-hide bar comes back.
pub fn bar_reveal_ms() -> u32 {
  BAR_REVEAL_MS.load(Ordering::SeqCst)
}

/// The menu bar option (the mac style has its menu bar whatever this says: see `current_roles`).
pub fn menu_bar() -> bool {
  MENU_BAR.load(Ordering::SeqCst)
}

/// Index of the current bar style in `BAR_STYLES`.
pub fn bar_style() -> usize {
  BAR_STYLE.load(Ordering::SeqCst) as usize
}

/// Logical px between the screen edge and the capsule, and between the capsule and the rest of
/// the screen, for the current style.
pub fn current_bar_gaps() -> (f64, f64) {
  bar_gaps(BAR_STYLES[bar_style().min(BAR_STYLES.len() - 1)])
}

/// Logical thickness of the bar window and of the strip it reserves: the bar plus its gaps.
pub fn bar_thickness() -> f64 {
  let (out, inn) = current_bar_gaps();
  bar_height() + out + inn
}

pub fn get_settings() -> Settings {
  current()
}

/// Sanitizes, saves and publishes `settings`; returns the previous and the new settings. The
/// host app then applies what changed to its windows.
pub fn apply(settings: Settings) -> Result<(Settings, Settings), String> {
  let new = settings.sanitized();
  let old = current();
  save(&new)?;
  *SETTINGS.write().unwrap() = new.clone();
  publish_flags(&new);
  Ok((old, new))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn with(style: &str, material: &str) -> Settings {
    Settings { bar_style: style.into(), material: material.into(), ..Settings::default() }
  }

  #[test]
  fn sanitize_resets_an_unknown_reveal_delay() {
    let s = Settings { bar_reveal_delay: "instant".into(), ..Settings::default() }.sanitized();
    assert_eq!(s.bar_reveal_delay, "normal");
    let s = Settings { bar_reveal_delay: "slow".into(), ..Settings::default() }.sanitized();
    assert_eq!(s.bar_reveal_delay, "slow");
  }

  #[test]
  fn sanitize_resets_an_unknown_style() {
    assert_eq!(with("nope", "gel").sanitized().bar_style, "classic");
    assert_eq!(with("dock", "gel").sanitized().bar_style, "dock");
    assert_eq!(Settings::default().bar_style, "classic");
  }

  #[test]
  fn native_materials_become_gel_unless_classic() {
    for m in ["acrylic", "mica", "blur"] {
      assert_eq!(with("classic", m).effective_material(), m);
      for st in ["floating", "dock", "islands", "compact", "transparent", "mac"] {
        assert_eq!(with(st, m).effective_material(), "gel");
      }
    }
    assert_eq!(with("dock", "none").effective_material(), "none");
    assert_eq!(with("dock", "gel").effective_material(), "gel");
    // the stored value is untouched
    assert_eq!(with("dock", "mica").material, "mica");
  }

  #[test]
  fn transparent_bar_has_no_backdrop() {
    assert_eq!(with("transparent", "acrylic").bar_material(), "none");
    assert_eq!(with("floating", "acrylic").bar_material(), "gel");
    assert_eq!(with("classic", "mica").bar_material(), "mica");
  }

  #[test]
  fn shape_flags() {
    assert!(!with("classic", "gel").is_shaped() && !with("transparent", "gel").is_shaped());
    assert!(with("compact", "gel").is_shaped());
    assert!(!with("classic", "gel").keeps_region() && with("transparent", "gel").keeps_region());
  }

  #[test]
  fn gaps_per_style() {
    assert_eq!(bar_gaps("classic"), (0.0, 0.0));
    assert_eq!(bar_gaps("transparent"), (0.0, 0.0));
    assert_eq!(bar_gaps("floating"), (8.0, 6.0));
    assert_eq!(bar_gaps("islands"), (8.0, 6.0));
    assert_eq!(bar_gaps("compact"), (8.0, 6.0));
    assert_eq!(bar_gaps("dock"), (8.0, 10.0));
    assert_eq!(bar_gaps("???"), (0.0, 0.0));
    assert_eq!(bar_style_index("dock"), 2);
    assert_eq!(bar_style_index("???"), 0);
  }

  #[test]
  fn dock_and_compact_force_auto_hide() {
    for (style, forced) in
      [
        ("classic", false),
        ("floating", false),
        ("dock", true),
        ("islands", false),
        ("compact", true),
        ("transparent", false),
        ("mac", false),
      ]
    {
      let s = Settings { bar_style: style.into(), bar_auto_hide: false, ..Settings::default() };
      assert_eq!(s.effective_auto_hide(), forced, "{style}");
      let on = Settings { bar_auto_hide: true, ..s };
      assert!(on.effective_auto_hide(), "{style} with the toggle on");
    }
  }

  #[test]
  fn mac_is_the_seventh_shaped_style() {
    assert_eq!(BAR_STYLES.len(), 7);
    assert_eq!(bar_style_index("mac"), MAC_STYLE);
    assert_eq!(BAR_STYLES[DOCK_STYLE], "dock");
    assert_eq!(with("mac", "gel").sanitized().bar_style, "mac");
    let s = with("mac", "acrylic");
    assert!(s.is_shaped() && s.keeps_region());
    assert_eq!(s.bar_material(), "gel");
    assert_eq!(bar_gaps("mac"), (0.0, 0.0));
  }

  #[test]
  fn roles_per_style() {
    for style in 0..MAC_STYLE {
      assert_eq!(roles_for(style, false), &[Role::Main]);
      assert_eq!(roles_for(style, true), &[Role::MenuBar, Role::Main]);
    }
    for on in [false, true] {
      assert_eq!(roles_for(MAC_STYLE, on), &[Role::MenuBar, Role::Dock]);
    }
  }

  #[test]
  fn main_spec_follows_the_global_settings() {
    let s = spec_for(Role::Main, 2, EDGE_LEFT, true, 44.0, false);
    assert_eq!((s.edge, s.height, s.style, s.gaps, s.auto_hide, s.apps_only), (EDGE_LEFT, 44.0, 2, (8.0, 10.0), true, false));
    assert_eq!(s.thickness(), 62.0);
    let c = spec_for(Role::Main, 0, EDGE_BOTTOM, false, 40.0, false);
    assert_eq!((c.gaps, c.auto_hide, c.thickness()), ((0.0, 0.0), false, 40.0));
  }

  #[test]
  fn mac_specs_ignore_position_and_the_toggle() {
    for edge in [EDGE_LEFT, EDGE_TOP, EDGE_RIGHT, EDGE_BOTTOM] {
      for hide in [false, true] {
        let m = spec_for(Role::MenuBar, MAC_STYLE, edge, hide, 48.0, false);
        assert_eq!((m.edge, m.auto_hide, m.apps_only, m.style, m.gaps), (EDGE_TOP, false, false, 0, (0.0, 0.0)));
        assert_eq!(m.thickness(), MENU_BAR_HEIGHT);
        let d = spec_for(Role::Dock, MAC_STYLE, edge, hide, 48.0, false);
        assert_eq!((d.edge, d.auto_hide, d.apps_only, d.style, d.gaps), (EDGE_BOTTOM, true, true, DOCK_STYLE, (8.0, mac_dock_gap_in())));
        assert_eq!((d.height, d.thickness()), (MAC_DOCK_HEIGHT, 48.0 + 8.0 + 22.0));
        // The magnified icon fits in the inner gap, with the margin to spare.
        assert!(mac_dock_overflow() + 3.0 <= d.gaps.1);
      }
    }
  }

  #[test]
  fn menu_bar_option_makes_the_main_bar_apps_only() {
    for style in 0..MAC_STYLE {
      let off = spec_for(Role::Main, style, EDGE_BOTTOM, true, 44.0, false);
      let on = spec_for(Role::Main, style, EDGE_BOTTOM, true, 44.0, true);
      assert!(!off.apps_only && on.apps_only, "{style}");
      // Everything else stays as the style says.
      assert_eq!(BarSpec { apps_only: false, ..on }, off, "{style}");
      // The menu bar is the same whatever the style.
      let m = spec_for(Role::MenuBar, style, EDGE_BOTTOM, true, 44.0, true);
      assert_eq!((m.edge, m.auto_hide, m.apps_only, m.height), (EDGE_TOP, false, false, MENU_BAR_HEIGHT));
    }
  }

  #[test]
  fn menu_bar_option_frees_the_top_edge() {
    for (edge, expected) in [(EDGE_LEFT, EDGE_LEFT), (EDGE_TOP, EDGE_BOTTOM), (EDGE_RIGHT, EDGE_RIGHT), (EDGE_BOTTOM, EDGE_BOTTOM)] {
      assert_eq!(spec_for(Role::Main, 0, edge, false, 40.0, true).edge, expected);
      assert_eq!(spec_for(Role::Main, 0, edge, false, 40.0, false).edge, edge);
    }
  }

  #[test]
  fn menu_bar_option_is_off_by_default_and_persisted() {
    assert!(!Settings::default().menu_bar);
    let json = serde_json::to_string(&Settings { menu_bar: true, ..Settings::default() }).unwrap();
    assert!(json.contains("\"menuBar\":true"));
    assert!(serde_json::from_str::<Settings>(&json).unwrap().menu_bar);
    assert!(!serde_json::from_str::<Settings>("{}").unwrap().menu_bar);
  }
}
