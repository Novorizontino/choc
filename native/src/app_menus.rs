//! The front window's own menus for the mac menu bar, without UI Automation (it costs memory and
//! switches on Chromium's whole accessibility tree). Three tiers, picked when the front app on a
//! bar's monitor changes (`detect`):
//!
//! 1. Browsers (Chrome, Edge, Brave, Vivaldi, Opera, Chromium, Firefox; not their web apps): curated
//!    menus whose entries send the browser's own keyboard shortcuts, or open a settings page in a
//!    new tab. Static tables: a Chromium base plus per-browser patches, and Firefox's own.
//! 2. A real menu bar (`GetMenu`: regedit, Notepad++, 7-Zip...): read cross-process when a menu
//!    opens, run with WM_COMMAND (or WM_MENUCOMMAND for MNS_NOTIFYBYPOS menus). The app refreshes
//!    its states on WM_INITMENU / WM_INITMENUPOPUP, sent with a timeout on a worker (`refresh`).
//! 3. Choc's generic Arquivo / Janela (`menu_bar::items`) plus the window's system menu.
//!
//! The app's own menus never open on screen. Rows carry a `key` (1-based) into a per-open action
//! table, so a choice at any submenu depth resolves to its action. Running an action waits for the
//! target to be the foreground window again (never sends keys blind) and happens off the UI thread.
//! Elevated targets drop Choc's input and posts (UIPI): their entries show disabled.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use choc_core::keyhook::INJECTED_MARKER;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{
  GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
  GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
  KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
  GA_ROOTOWNER, GetAncestor, GetClassNameW, GetForegroundWindow, GetMenu, GetMenuInfo, GetMenuItemCount,
  GetMenuItemInfoW, GetSystemMenu, GetWindowThreadProcessId, HMENU, MENU_ITEM_STATE, MENU_ITEM_TYPE, MENUINFO,
  MENUITEMINFOW, MFS_CHECKED, MFS_DISABLED, MFT_BITMAP, MFT_OWNERDRAW, MFT_RADIOCHECK, MFT_SEPARATOR, MIIM_FTYPE,
  MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU, MIM_STYLE, MNS_NOTIFYBYPOS, PostMessageW, SC_CLOSE, SC_MAXIMIZE,
  SC_MINIMIZE, SC_RESTORE, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_COMMAND, WM_INITMENU,
  WM_INITMENUPOPUP, WM_MENUCOMMAND, WM_SYSCOMMAND,
};

use crate::context_menu::Item;
use crate::menu_bar;

// --- Shortcuts -----------------------------------------------------------------------------------

pub const CTRL: u8 = 1;
pub const SHIFT: u8 = 2;
pub const ALT: u8 = 4;

const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_ESC: u16 = 0x1B;
const VK_PGUP: u16 = 0x21;
const VK_PGDN: u16 = 0x22;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_INSERT: u16 = 0x2D;
const VK_DEL: u16 = 0x2E;
const VK_LWIN: u16 = 0x5B;
const VK_RWIN: u16 = 0x5C;
// Numpad + and -: the same key on every layout (ABNT2's "=" / "-" keys move around).
const VK_ADD: u16 = 0x6B;
const VK_SUBTRACT: u16 = 0x6D;
const VK_DIVIDE: u16 = 0x6F;
const VK_F1: u16 = 0x70;
const VK_NUMLOCK: u16 = 0x90;
const VK_LSHIFT: u16 = 0xA0;
const VK_RSHIFT: u16 = 0xA1;
const VK_LCONTROL: u16 = 0xA2;
const VK_RCONTROL: u16 = 0xA3;
const VK_LMENU: u16 = 0xA4;
const VK_RMENU: u16 = 0xA5;
/// Unassigned key tapped before an Alt / Win key-up, so the up alone doesn't open the app's menu
/// or Start (the keyboard hook's trick).
const VK_MASK: u16 = 0xE8;

const fn f(n: u16) -> u16 {
  VK_F1 + n - 1
}

/// A key with its modifiers (`CTRL | SHIFT | ALT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
  pub mods: u8,
  pub vk: u16,
}

const fn ch(mods: u8, vk: u16) -> Chord {
  Chord { mods, vk }
}

const fn ctrl(c: u8) -> Chord {
  ch(CTRL, c as u16)
}

const fn ctrl_shift(c: u8) -> Chord {
  ch(CTRL | SHIFT, c as u16)
}

impl Chord {
  /// The shortcut text shown in the menu ("Ctrl+Shift+N", "Alt+Shift+I": Windows' order).
  pub fn text(self) -> String {
    let mut s = String::new();
    for (bit, name) in [(CTRL, "Ctrl+"), (ALT, "Alt+"), (SHIFT, "Shift+")] {
      if self.mods & bit != 0 {
        s.push_str(name);
      }
    }
    s.push_str(&key_name(self.vk));
    s
  }
}

fn key_name(vk: u16) -> String {
  match vk {
    VK_TAB => "Tab".into(),
    VK_RETURN => "Enter".into(),
    VK_ESC => "Esc".into(),
    VK_PGUP => "PgUp".into(),
    VK_PGDN => "PgDn".into(),
    VK_END => "End".into(),
    VK_HOME => "Home".into(),
    VK_LEFT => "←".into(),
    VK_RIGHT => "→".into(),
    VK_DEL => "Del".into(),
    VK_ADD => "+".into(),
    VK_SUBTRACT => "-".into(),
    0x70..=0x87 => format!("F{}", vk - VK_F1 + 1),
    0x30..=0x39 | 0x41..=0x5A => char::from(vk as u8).to_string(),
    _ => format!("#{vk}"),
  }
}

/// Keys that need KEYEVENTF_EXTENDEDKEY (the navigation block, arrows, numpad /, right Ctrl/Alt,
/// Win): without it they arrive as their numpad twins.
pub fn is_extended(vk: u16) -> bool {
  matches!(vk, VK_PGUP..=VK_DOWN | VK_INSERT | VK_DEL | VK_LWIN | VK_RWIN | VK_DIVIDE | VK_NUMLOCK | VK_RCONTROL | VK_RMENU)
}

/// The key events of a chord, `(vk, up)`: modifiers down (Ctrl, Shift, Alt), the key down and up,
/// then the modifiers up in reverse. Alt is never tapped alone: a key is always between.
pub fn chord_events(c: Chord) -> Vec<(u16, bool)> {
  let mods: Vec<u16> =
    [(CTRL, VK_CONTROL), (SHIFT, VK_SHIFT), (ALT, VK_MENU)].iter().filter(|(b, _)| c.mods & b != 0).map(|&(_, vk)| vk).collect();
  let mut v: Vec<(u16, bool)> = mods.iter().map(|&m| (m, false)).collect();
  v.push((c.vk, false));
  v.push((c.vk, true));
  v.extend(mods.iter().rev().map(|&m| (m, true)));
  v
}

/// The key-ups that release the modifiers the user still holds (`held`), so they don't combine
/// with the chord. An Alt or Win up comes after a masking tap (a lone up would open the app's
/// menu or Start).
pub fn release_events(held: &[u16]) -> Vec<(u16, bool)> {
  let mut v = Vec::new();
  if held.iter().any(|k| matches!(*k, VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN)) {
    v.push((VK_MASK, false));
    v.push((VK_MASK, true));
  }
  v.extend(held.iter().map(|&k| (k, true)));
  v
}

fn key_input(vk: u16, up: bool) -> INPUT {
  let mut flags = KEYBD_EVENT_FLAGS(0);
  if up {
    flags |= KEYEVENTF_KEYUP;
  }
  if is_extended(vk) {
    flags |= KEYEVENTF_EXTENDEDKEY;
  }
  // The marker makes Choc's keyboard hook pass the events through untouched: no Choc hotkey runs.
  INPUT {
    r#type: INPUT_KEYBOARD,
    Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: flags, dwExtraInfo: INJECTED_MARKER, ..Default::default() } },
  }
}

fn unicode_input(unit: u16, up: bool) -> INPUT {
  let mut flags = KEYEVENTF_UNICODE;
  if up {
    flags |= KEYEVENTF_KEYUP;
  }
  INPUT {
    r#type: INPUT_KEYBOARD,
    Anonymous: INPUT_0 { ki: KEYBDINPUT { wScan: unit, dwFlags: flags, dwExtraInfo: INJECTED_MARKER, ..Default::default() } },
  }
}

fn send(inputs: &[INPUT]) {
  if !inputs.is_empty() {
    unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
  }
}

fn send_events(events: &[(u16, bool)]) {
  let inputs: Vec<INPUT> = events.iter().map(|&(vk, up)| key_input(vk, up)).collect();
  send(&inputs);
}

fn release_held() {
  let held: Vec<u16> = [VK_LCONTROL, VK_RCONTROL, VK_LSHIFT, VK_RSHIFT, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN]
    .into_iter()
    .filter(|&k| unsafe { GetAsyncKeyState(i32::from(k)) } as u16 & 0x8000 != 0)
    .collect();
  send_events(&release_events(&held));
}

// --- Actions -------------------------------------------------------------------------------------

/// What a chosen entry does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
  /// The app's own shortcuts, in order.
  Keys(Vec<Chord>),
  /// A page in a new tab: Ctrl+T, the URL typed, Enter.
  NewTabUrl(&'static str),
  /// A menu item of a classic menu: WM_COMMAND to its owner.
  WmCommand { hwnd: isize, id: u32 },
  /// An item of an MNS_NOTIFYBYPOS menu: WM_MENUCOMMAND with its position.
  MenuCommand { hwnd: isize, hmenu: isize, pos: u32 },
  /// A system menu item: WM_SYSCOMMAND.
  SysCommand { hwnd: isize, sc: u32 },
  /// One of Choc's generic menu bar entries (`menu_bar::NEW_WINDOW`...), run by the bar.
  Generic(&'static str),
}

/// Adds `a` to the table and returns its key (1-based: 0 is "no action" on an `Item`).
fn push(actions: &mut Vec<Action>, a: Action) -> u32 {
  actions.push(a);
  actions.len() as u32
}

/// The action of a chosen row's `key`.
pub fn action_of(actions: &[Action], key: u32) -> Option<&Action> {
  actions.get((key as usize).checked_sub(1)?)
}

/// Gives every leaf of `items` (Choc's generic entries) a key to `Generic(id)`.
pub fn keyed_generic(items: &mut [Item], actions: &mut Vec<Action>) {
  for it in items {
    if it.submenu.is_empty() {
      it.key = push(actions, Action::Generic(it.id));
    } else {
      keyed_generic(&mut it.submenu, actions);
    }
  }
}

// --- Browser profiles ----------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Browser {
  Chrome,
  Edge,
  Brave,
  Vivaldi,
  Opera,
  OperaGx,
  Chromium,
  Firefox,
}

impl Browser {
  /// The app menu's title.
  pub fn name(self) -> &'static str {
    match self {
      Browser::Chrome => "Google Chrome",
      Browser::Edge => "Microsoft Edge",
      Browser::Brave => "Brave",
      Browser::Vivaldi => "Vivaldi",
      Browser::Opera => "Opera",
      Browser::OperaGx => "Opera GX",
      Browser::Chromium => "Chromium",
      Browser::Firefox => "Firefox",
    }
  }
}

const CHROMIUM_CLASS: &str = "Chrome_WidgetWin_1";
const FIREFOX_CLASS: &str = "MozillaWindowClass";

/// The profile of a window from its exe path, window class and AppUserModelID: a browser's own
/// window, not one of its web apps (they run from the same exe) nor another of its window kinds.
pub fn browser_for(exe: &str, class: &str, app_id: &str) -> Option<Browser> {
  let lower = exe.to_ascii_lowercase();
  let base = lower.rsplit(['\\', '/']).next().unwrap_or(&lower);
  if choc_core::windows_list::is_web_app(app_id, exe) {
    return None;
  }
  let b = match base {
    "chrome.exe" => Browser::Chrome,
    "msedge.exe" => Browser::Edge,
    "brave.exe" => Browser::Brave,
    "vivaldi.exe" => Browser::Vivaldi,
    "opera.exe" if lower.contains("opera gx") => Browser::OperaGx,
    "opera.exe" => Browser::Opera,
    "chromium.exe" => Browser::Chromium,
    "firefox.exe" => Browser::Firefox,
    _ => return None,
  };
  let want = if b == Browser::Firefox { FIREFOX_CLASS } else { CHROMIUM_CLASS };
  (class == want).then_some(b)
}

/// What a table entry does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do {
  Key(Chord),
  Url(&'static str),
  Generic(&'static str),
  /// Maximize / restore (the label follows the window's state).
  Max,
  Sub(&'static [Entry]),
}

/// A row of a static menu table. `id` names it for the patches; `sep`: a line above.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
  pub id: &'static str,
  pub label: &'static str,
  pub sep: bool,
  pub act: Do,
}

const fn e(id: &'static str, label: &'static str, act: Do) -> Entry {
  Entry { id, label, sep: false, act }
}

const fn s(id: &'static str, label: &'static str, act: Do) -> Entry {
  Entry { id, label, sep: true, act }
}

const fn k(id: &'static str, label: &'static str, c: Chord) -> Entry {
  e(id, label, Do::Key(c))
}

const fn ks(id: &'static str, label: &'static str, c: Chord) -> Entry {
  s(id, label, Do::Key(c))
}

/// A menu of a merged profile (owned: the patches change it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuNode {
  pub title: String,
  pub nodes: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
  pub id: &'static str,
  pub label: String,
  pub sep: bool,
  pub act: Act,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
  Key(Chord),
  Url(&'static str),
  Generic(&'static str),
  Max,
  Sub(Vec<Node>),
}

fn node(en: &Entry) -> Node {
  let act = match en.act {
    Do::Key(c) => Act::Key(c),
    Do::Url(u) => Act::Url(u),
    Do::Generic(g) => Act::Generic(g),
    Do::Max => Act::Max,
    Do::Sub(sub) => Act::Sub(sub.iter().map(node).collect()),
  };
  Node { id: en.id, label: en.label.to_string(), sep: en.sep, act }
}

/// A browser's change to the Chromium base.
#[derive(Clone, Copy, Debug)]
pub enum Patch {
  Label(&'static str, &'static str),
  Act(&'static str, Do),
  /// A new row after the row `id`.
  After(&'static str, Entry),
  /// A new menu after the menu titled `after`.
  Menu { after: &'static str, title: &'static str, entries: &'static [Entry] },
}

const MINIMIZE: Entry = e("minimize", "Minimizar", Do::Generic(menu_bar::MINIMIZE));
const MAXIMIZE: Entry = e("maximize", "Maximizar", Do::Max);
const REVEAL: Entry = s("reveal", "Mostrar na pasta", Do::Generic(menu_bar::REVEAL));
const CLOSE: Entry = e("close", "Fechar janela", Do::Generic(menu_bar::CLOSE));

/// The app menu's title in the tables; replaced by the browser's name.
const APP: &str = "@app";

const CR_APP: &[Entry] = &[
  e("settings", "Configurações", Do::Url("chrome://settings")),
  e("extensions", "Extensões", Do::Url("chrome://extensions")),
  k("clear-data", "Limpar dados de navegação…", ch(CTRL | SHIFT, VK_DEL)),
  s("about", "Sobre", Do::Url("chrome://settings/help")),
  REVEAL,
  CLOSE,
];

const CR_DEV: &[Entry] = &[
  k("view-source", "Ver código-fonte", ctrl(b'U')),
  k("devtools", "Ferramentas do desenvolvedor", ctrl_shift(b'I')),
  k("console", "Console JavaScript", ctrl_shift(b'J')),
];

const CHROMIUM: &[(&str, &[Entry])] = &[
  (APP, CR_APP),
  (
    "Arquivo",
    &[
      k("new-tab", "Nova guia", ctrl(b'T')),
      k("new-window", "Nova janela", ctrl(b'N')),
      k("incognito", "Nova janela anônima", ctrl_shift(b'N')),
      k("reopen-tab", "Reabrir guia fechada", ctrl_shift(b'T')),
      k("open-file", "Abrir arquivo…", ctrl(b'O')),
      k("open-location", "Abrir local…", ctrl(b'L')),
      ks("close-tab", "Fechar guia", ctrl(b'W')),
      k("close-window", "Fechar janela", ctrl_shift(b'W')),
      ks("save", "Salvar página como…", ctrl(b'S')),
      k("print", "Imprimir…", ctrl(b'P')),
    ],
  ),
  (
    "Editar",
    &[
      k("undo", "Desfazer", ctrl(b'Z')),
      k("redo", "Refazer", ctrl(b'Y')),
      ks("cut", "Recortar", ctrl(b'X')),
      k("copy", "Copiar", ctrl(b'C')),
      k("paste", "Colar", ctrl(b'V')),
      k("paste-plain", "Colar sem formatação", ctrl_shift(b'V')),
      k("select-all", "Selecionar tudo", ctrl(b'A')),
      ks("find", "Localizar…", ctrl(b'F')),
      k("find-next", "Localizar próxima", ch(0, f(3))),
      k("find-prev", "Localizar anterior", ch(SHIFT, f(3))),
    ],
  ),
  (
    "Visualizar",
    &[
      k("bookmarks-bar", "Mostrar barra de favoritos", ctrl_shift(b'B')),
      k("fullscreen", "Tela cheia", ch(0, f(11))),
      ks("stop", "Parar", ch(0, VK_ESC)),
      k("reload", "Recarregar", ch(0, f(5))),
      k("hard-reload", "Forçar recarregamento", ctrl_shift(b'R')),
      ks("zoom-in", "Aumentar zoom", ch(CTRL, VK_ADD)),
      k("zoom-out", "Diminuir zoom", ch(CTRL, VK_SUBTRACT)),
      k("zoom-reset", "Tamanho real", ctrl(b'0')),
      s("developer", "Desenvolvedor", Do::Sub(CR_DEV)),
    ],
  ),
  (
    "Histórico",
    &[
      k("home", "Página inicial", ch(ALT, VK_HOME)),
      k("back", "Voltar", ch(ALT, VK_LEFT)),
      k("forward", "Avançar", ch(ALT, VK_RIGHT)),
      ks("history-reopen-tab", "Reabrir guia fechada", ctrl_shift(b'T')),
      k("history", "Mostrar todo o histórico", ctrl(b'H')),
    ],
  ),
  (
    "Favoritos",
    &[
      k("bookmark-manager", "Gerenciador de favoritos", ctrl_shift(b'O')),
      k("bookmark-tab", "Adicionar esta guia aos favoritos…", ctrl(b'D')),
      k("bookmark-all", "Adicionar todas as guias aos favoritos…", ctrl_shift(b'D')),
    ],
  ),
  (
    "Guia",
    &[
      k("next-tab", "Selecionar próxima guia", ch(CTRL, VK_TAB)),
      k("prev-tab", "Selecionar guia anterior", ch(CTRL | SHIFT, VK_TAB)),
      k("tab-right", "Mover guia para a direita", ch(CTRL | SHIFT, VK_PGDN)),
      k("tab-left", "Mover guia para a esquerda", ch(CTRL | SHIFT, VK_PGUP)),
      k("last-tab", "Ir para a última guia", ctrl(b'9')),
    ],
  ),
  (
    "Janela",
    &[
      MINIMIZE,
      MAXIMIZE,
      ks("downloads", "Downloads", ctrl(b'J')),
      k("task-manager", "Gerenciador de tarefas", ch(SHIFT, VK_ESC)),
    ],
  ),
  ("Ajuda", &[k("help", "Central de Ajuda", ch(0, f(1))), k("report", "Informar um problema…", ch(ALT | SHIFT, b'I' as u16))]),
];

const EDGE: &[Patch] = &[
  Patch::Act("settings", Do::Url("edge://settings")),
  Patch::Act("extensions", Do::Url("edge://extensions")),
  Patch::Act("about", Do::Url("edge://settings/help")),
  Patch::Label("incognito", "Nova janela InPrivate"),
  Patch::Label("bookmark-manager", "Favoritos"),
  Patch::Label("bookmark-tab", "Adicionar esta página aos favoritos"),
  Patch::Label("devtools", "Ferramentas de desenvolvimento"),
  Patch::Label("report", "Enviar comentários"),
  Patch::Menu {
    after: "Favoritos",
    title: "Ferramentas",
    entries: &[
      k("collections", "Coleções", ctrl_shift(b'Y')),
      k("web-capture", "Captura da Web", ctrl_shift(b'S')),
      k("read-aloud", "Ler em voz alta", ctrl_shift(b'U')),
      k("immersive", "Leitura Avançada", ch(0, f(9))),
    ],
  },
];

const BRAVE: &[Patch] = &[
  Patch::Act("settings", Do::Url("brave://settings")),
  Patch::Act("extensions", Do::Url("brave://extensions")),
  Patch::Act("about", Do::Url("brave://settings/help")),
  Patch::Label("incognito", "Nova janela privada"),
  Patch::After("incognito", k("tor", "Nova janela privada com Tor", ch(ALT | SHIFT, b'N' as u16))),
];

const VIVALDI: &[Patch] = &[
  Patch::Act("settings", Do::Key(ch(CTRL, f(12)))),
  Patch::Act("extensions", Do::Url("vivaldi://extensions")),
  Patch::Act("about", Do::Url("vivaldi://about")),
  Patch::Label("incognito", "Nova janela privada"),
];

const OPERA: &[Patch] = &[
  Patch::Act("settings", Do::Key(ch(ALT, b'P' as u16))),
  Patch::Act("extensions", Do::Url("opera://extensions")),
  Patch::Act("about", Do::Url("opera://about")),
  Patch::Label("incognito", "Nova janela privada"),
];

const FF_DEV: &[Entry] = &[
  k("view-source", "Código-fonte da página", ctrl(b'U')),
  k("devtools", "Ferramentas do desenvolvedor", ctrl_shift(b'I')),
  k("console", "Console web", ctrl_shift(b'K')),
];

const FIREFOX: &[(&str, &[Entry])] = &[
  (
    APP,
    &[
      e("settings", "Configurações", Do::Url("about:preferences")),
      e("extensions", "Extensões e temas", Do::Url("about:addons")),
      k("clear-data", "Limpar histórico recente…", ch(CTRL | SHIFT, VK_DEL)),
      REVEAL,
      CLOSE,
    ],
  ),
  (
    "Arquivo",
    &[
      k("new-tab", "Nova aba", ctrl(b'T')),
      k("new-window", "Nova janela", ctrl(b'N')),
      k("private", "Nova janela privativa", ctrl_shift(b'P')),
      k("open-file", "Abrir arquivo…", ctrl(b'O')),
      k("open-location", "Abrir local…", ctrl(b'L')),
      ks("reopen-tab", "Reabrir aba fechada", ctrl_shift(b'T')),
      k("reopen-window", "Reabrir janela fechada", ctrl_shift(b'N')),
      ks("close-tab", "Fechar aba", ctrl(b'W')),
      k("close-window", "Fechar janela", ctrl_shift(b'W')),
      ks("save", "Salvar página como…", ctrl(b'S')),
      k("print", "Imprimir…", ctrl(b'P')),
    ],
  ),
  (
    "Editar",
    &[
      k("undo", "Desfazer", ctrl(b'Z')),
      k("redo", "Refazer", ctrl(b'Y')),
      ks("cut", "Recortar", ctrl(b'X')),
      k("copy", "Copiar", ctrl(b'C')),
      k("paste", "Colar", ctrl(b'V')),
      k("paste-plain", "Colar sem formatação", ctrl_shift(b'V')),
      k("select-all", "Selecionar tudo", ctrl(b'A')),
      ks("find", "Localizar nesta página…", ctrl(b'F')),
      k("find-next", "Localizar próxima", ch(0, f(3))),
      k("find-prev", "Localizar anterior", ch(SHIFT, f(3))),
    ],
  ),
  (
    "Exibir",
    &[
      k("bookmarks-bar", "Barra de favoritos", ctrl_shift(b'B')),
      k("fullscreen", "Tela cheia", ch(0, f(11))),
      k("reader", "Modo leitura", ch(0, f(9))),
      ks("stop", "Parar", ch(0, VK_ESC)),
      k("reload", "Recarregar", ch(0, f(5))),
      k("hard-reload", "Forçar recarregamento", ctrl_shift(b'R')),
      ks("zoom-in", "Aumentar zoom", ch(CTRL, VK_ADD)),
      k("zoom-out", "Reduzir zoom", ch(CTRL, VK_SUBTRACT)),
      k("zoom-reset", "Tamanho normal", ctrl(b'0')),
      s("developer", "Desenvolvedor", Do::Sub(FF_DEV)),
    ],
  ),
  (
    "Histórico",
    &[
      k("home", "Página inicial", ch(ALT, VK_HOME)),
      k("back", "Voltar", ch(ALT, VK_LEFT)),
      k("forward", "Avançar", ch(ALT, VK_RIGHT)),
      ks("history", "Painel de histórico", ctrl(b'H')),
      k("history-manage", "Gerenciar histórico", ctrl_shift(b'H')),
      k("history-clear", "Limpar histórico recente…", ch(CTRL | SHIFT, VK_DEL)),
    ],
  ),
  (
    "Favoritos",
    &[
      k("bookmark-tab", "Adicionar esta aba aos favoritos…", ctrl(b'D')),
      k("bookmark-all", "Adicionar todas as abas aos favoritos…", ctrl_shift(b'D')),
      ks("bookmark-sidebar", "Painel de favoritos", ctrl(b'B')),
      k("bookmark-manager", "Biblioteca de favoritos", ctrl_shift(b'O')),
    ],
  ),
  (
    "Aba",
    &[
      k("next-tab", "Selecionar próxima aba", ch(CTRL, VK_TAB)),
      k("prev-tab", "Selecionar aba anterior", ch(CTRL | SHIFT, VK_TAB)),
      k("tab-right", "Mover aba para a direita", ch(CTRL | SHIFT, VK_PGDN)),
      k("tab-left", "Mover aba para a esquerda", ch(CTRL | SHIFT, VK_PGUP)),
      k("last-tab", "Ir para a última aba", ctrl(b'9')),
    ],
  ),
  (
    "Janela",
    &[
      MINIMIZE,
      MAXIMIZE,
      ks("downloads", "Downloads", ctrl_shift(b'Y')),
      k("task-manager", "Gerenciador de tarefas", ch(SHIFT, VK_ESC)),
    ],
  ),
  ("Ajuda", &[k("help", "Ajuda do Firefox", ch(0, f(1))), e("support", "Informações técnicas", Do::Url("about:support"))]),
];

fn find_mut<'a>(nodes: &'a mut [Node], id: &str) -> Option<&'a mut Node> {
  for n in nodes {
    if n.id == id {
      return Some(n);
    }
    if let Act::Sub(sub) = &mut n.act
      && let Some(hit) = find_mut(sub, id)
    {
      return Some(hit);
    }
  }
  None
}

/// Inserts `en` after the row `id` (at any depth). False when there is no such row.
fn insert_after(nodes: &mut Vec<Node>, id: &str, en: &Entry) -> bool {
  if let Some(i) = nodes.iter().position(|n| n.id == id) {
    nodes.insert(i + 1, node(en));
    return true;
  }
  nodes.iter_mut().any(|n| match &mut n.act {
    Act::Sub(sub) => insert_after(sub, id, en),
    _ => false,
  })
}

/// The base tables with the patches applied, in order. A patch naming an unknown row or menu is
/// skipped (logged in debug builds: a table typo).
pub fn merge(base: &[(&str, &[Entry])], patches: &[Patch]) -> Vec<MenuNode> {
  let mut menus: Vec<MenuNode> =
    base.iter().map(|(t, es)| MenuNode { title: (*t).to_string(), nodes: es.iter().map(node).collect() }).collect();
  for p in patches {
    let ok = match *p {
      Patch::Label(id, label) => menus.iter_mut().find_map(|m| find_mut(&mut m.nodes, id)).map(|n| n.label = label.to_string()).is_some(),
      Patch::Act(id, act) => {
        let new = node(&e(id, "", act)).act;
        menus.iter_mut().find_map(|m| find_mut(&mut m.nodes, id)).map(|n| n.act = new).is_some()
      }
      Patch::After(id, en) => menus.iter_mut().any(|m| insert_after(&mut m.nodes, id, &en)),
      Patch::Menu { after, title, entries } => match menus.iter().position(|m| m.title == after) {
        Some(i) => {
          menus.insert(i + 1, MenuNode { title: title.to_string(), nodes: entries.iter().map(node).collect() });
          true
        }
        None => false,
      },
    };
    debug_assert!(ok, "app menu patch matches nothing: {p:?}");
  }
  menus
}

/// The merged menus of a browser, the app menu titled with its name.
pub fn profile(b: Browser) -> Vec<MenuNode> {
  let mut menus = match b {
    Browser::Firefox => merge(FIREFOX, &[]),
    Browser::Edge => merge(CHROMIUM, EDGE),
    Browser::Brave => merge(CHROMIUM, BRAVE),
    Browser::Vivaldi => merge(CHROMIUM, VIVALDI),
    Browser::Opera | Browser::OperaGx => merge(CHROMIUM, OPERA),
    Browser::Chrome | Browser::Chromium => merge(CHROMIUM, &[]),
  };
  for m in &mut menus {
    if m.title == APP {
      m.title = b.name().to_string();
      if let Some(about) = find_mut(&mut m.nodes, "about") {
        about.label = format!("Sobre o {}", b.name());
      }
    }
  }
  menus
}

/// The context menu rows of `nodes`, each leaf keyed into `actions`. `blocked`: the target drops
/// Choc's input (elevated), so its own commands show disabled; Choc's generic ones still work.
pub fn to_items(nodes: &[Node], maximized: bool, blocked: bool, actions: &mut Vec<Action>) -> Vec<Item> {
  nodes
    .iter()
    .map(|n| {
      let mut it = Item::new(n.id, n.label.clone(), "");
      it.sep = n.sep;
      match &n.act {
        Act::Key(c) => {
          it.accel = c.text();
          it.disabled = blocked;
          it.key = push(actions, Action::Keys(vec![*c]));
        }
        Act::Url(u) => {
          it.disabled = blocked;
          it.key = push(actions, Action::NewTabUrl(u));
        }
        Act::Generic(g) => {
          it.danger = *g == menu_bar::CLOSE;
          if it.danger {
            it.glyph = "close";
          }
          it.key = push(actions, Action::Generic(g));
        }
        Act::Max => {
          it.label = if maximized { "Restaurar" } else { "Maximizar" }.into();
          it.key = push(actions, Action::Generic(menu_bar::MAXIMIZE));
        }
        Act::Sub(sub) => {
          it.submenu = to_items(sub, maximized, blocked, actions);
          it.disabled = it.submenu.is_empty();
        }
      }
      it
    })
    .collect()
}

// --- Real menus (HMENU) --------------------------------------------------------------------------

/// Submenus deeper than this are not read (and a menu bar holds at most `MAX_ITEMS` rows).
const MAX_DEPTH: usize = 4;
const MAX_ITEMS: usize = 300;

/// A menu text split into label and shortcut ("&Abrir...\tCtrl+O" -> "Abrir...", "Ctrl+O"): the
/// shortcut follows a tab (or the old right-justify \b), mnemonic `&` marks go ("&&" is an "&").
pub fn split_label(raw: &str) -> (String, String) {
  let (label, accel) = match raw.find(['\t', '\u{8}']) {
    Some(i) => (&raw[..i], raw[i + 1..].trim()),
    None => (raw, ""),
  };
  (strip_mnemonics(label).trim().to_string(), accel.to_string())
}

pub fn strip_mnemonics(s: &str) -> String {
  let mut out = String::with_capacity(s.len());
  let mut it = s.chars();
  while let Some(c) = it.next() {
    if c == '&' {
      if let Some(n) = it.next() {
        out.push(n);
      }
    } else {
      out.push(c);
    }
  }
  out
}

/// What `GetMenuItemInfoW` says about one item.
struct Raw {
  ftype: MENU_ITEM_TYPE,
  state: MENU_ITEM_STATE,
  id: u32,
  sub: HMENU,
  text: String,
}

fn read_raw(menu: HMENU, pos: u32) -> Option<Raw> {
  let mut mii = MENUITEMINFOW {
    cbSize: size_of::<MENUITEMINFOW>() as u32,
    fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING,
    ..Default::default()
  };
  // First call: the text's length (no buffer); second: the text.
  unsafe { GetMenuItemInfoW(menu, pos, true, &mut mii) }.ok()?;
  let mut text = String::new();
  if mii.cch > 0 && mii.fType & (MFT_SEPARATOR | MFT_OWNERDRAW | MFT_BITMAP) == MENU_ITEM_TYPE(0) {
    let mut buf = vec![0u16; mii.cch as usize + 1];
    let mut m2 = MENUITEMINFOW {
      cbSize: size_of::<MENUITEMINFOW>() as u32,
      fMask: MIIM_STRING,
      dwTypeData: windows::core::PWSTR(buf.as_mut_ptr()),
      cch: buf.len() as u32,
      ..Default::default()
    };
    if unsafe { GetMenuItemInfoW(menu, pos, true, &mut m2) }.is_ok() {
      text = String::from_utf16_lossy(&buf[..(m2.cch as usize).min(buf.len())]);
    }
  }
  Some(Raw { ftype: mii.fType, state: mii.fState, id: mii.wID, sub: mii.hSubMenu, text })
}

fn count(menu: HMENU) -> u32 {
  u32::try_from(unsafe { GetMenuItemCount(Some(menu)) }).unwrap_or(0)
}

fn by_position(menu: HMENU) -> bool {
  let mut mi = MENUINFO { cbSize: size_of::<MENUINFO>() as u32, fMask: MIM_STYLE, ..Default::default() };
  unsafe { GetMenuInfo(menu, &mut mi) }.is_ok() && mi.dwStyle & MNS_NOTIFYBYPOS == MNS_NOTIFYBYPOS
}

/// How the items of a menu run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Via {
  Menu,
  System,
}

/// Reads a menu tree of window `hwnd` into rows keyed into `actions`. `blocked`: every row
/// disabled (elevated target); `skip`: command ids left out; `budget`: rows left to read.
struct Reader<'a> {
  hwnd: isize,
  via: Via,
  blocked: bool,
  skip: &'a [u32],
  budget: usize,
  actions: &'a mut Vec<Action>,
}

impl Reader<'_> {
  /// The rows of `menu`. Owner-drawn and bitmap-only items are skipped (no text to show).
  fn read(&mut self, menu: HMENU, depth: usize) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    let notify = self.via == Via::Menu && by_position(menu);
    let mut sep = false;
    for pos in 0..count(menu) {
      if self.budget == 0 {
        break;
      }
      let Some(raw) = read_raw(menu, pos) else { continue };
      if raw.ftype & MFT_SEPARATOR == MFT_SEPARATOR {
        sep = !items.is_empty();
        continue;
      }
      let has_sub = !raw.sub.is_invalid();
      if raw.ftype & (MFT_OWNERDRAW | MFT_BITMAP) != MENU_ITEM_TYPE(0)
        || raw.text.trim().is_empty()
        || (!has_sub && self.skip.contains(&raw.id))
        || (has_sub && depth + 1 >= MAX_DEPTH)
      {
        continue;
      }
      self.budget -= 1;
      let (label, accel) = split_label(&raw.text);
      let mut it = Item::new("app", label, "");
      it.accel = accel;
      it.sep = std::mem::take(&mut sep);
      it.disabled = self.blocked || raw.state & MFS_DISABLED != MENU_ITEM_STATE(0);
      it.checked = raw.state & MFS_CHECKED == MFS_CHECKED;
      it.radio = it.checked && raw.ftype & MFT_RADIOCHECK == MFT_RADIOCHECK;
      if has_sub {
        it.submenu = self.read(raw.sub, depth + 1);
        // An empty submenu (filled when it opens, or all owner-drawn) can't be shown.
        it.disabled |= it.submenu.is_empty();
      } else {
        let hwnd = self.hwnd;
        let a = match self.via {
          Via::System => Action::SysCommand { hwnd, sc: raw.id },
          Via::Menu if notify => Action::MenuCommand { hwnd, hmenu: menu.0 as isize, pos },
          Via::Menu => Action::WmCommand { hwnd, id: raw.id },
        };
        it.key = push(self.actions, a);
      }
      items.push(it);
    }
    items
  }
}

/// The top-level popups of a menu bar that have text: (position, submenu, title).
fn bar_popups(bar: HMENU) -> Vec<(u32, HMENU, String)> {
  (0..count(bar))
    .filter_map(|pos| {
      let raw = read_raw(bar, pos)?;
      let shown = !raw.sub.is_invalid() && raw.ftype & (MFT_OWNERDRAW | MFT_BITMAP | MFT_SEPARATOR) == MENU_ITEM_TYPE(0);
      let title = split_label(&raw.text).0;
      (shown && !title.is_empty()).then_some((pos, raw.sub, title))
    })
    .collect()
}

/// Menu `i` of `hwnd`'s menu bar (tier 2), keyed into `actions`. None when it has no such menu.
pub fn hmenu_items(hwnd: isize, i: usize, blocked: bool, actions: &mut Vec<Action>) -> Option<Vec<Item>> {
  let bar = unsafe { GetMenu(HWND(hwnd as *mut _)) };
  if bar.is_invalid() {
    return None;
  }
  let (_, sub, _) = bar_popups(bar).into_iter().nth(i)?;
  Some(Reader { hwnd, via: Via::Menu, blocked, skip: &[], budget: MAX_ITEMS, actions }.read(sub, 0))
}

/// The window's system menu rows minus what Choc's Janela already has (minimize, maximize,
/// restore, close), for tier 3.
pub fn system_items(hwnd: isize, blocked: bool, actions: &mut Vec<Action>) -> Vec<Item> {
  let menu = unsafe { GetSystemMenu(HWND(hwnd as *mut _), false) };
  if menu.is_invalid() {
    return Vec::new();
  }
  let skip = [SC_MINIMIZE, SC_MAXIMIZE, SC_RESTORE, SC_CLOSE];
  Reader { hwnd, via: Via::System, blocked, skip: &skip, budget: MAX_ITEMS, actions }.read(menu, 0)
}

/// The window's whole system menu (Restaurar, Mover, Tamanho, Minimizar, Maximizar, Fechar and
/// the app's own extras), for Shift+right-click on its bar button.
pub fn full_system_items(hwnd: isize, blocked: bool, actions: &mut Vec<Action>) -> Vec<Item> {
  let menu = unsafe { GetSystemMenu(HWND(hwnd as *mut _), false) };
  if menu.is_invalid() {
    return Vec::new();
  }
  Reader { hwnd, via: Via::System, blocked, skip: &[], budget: MAX_ITEMS, actions }.read(menu, 0)
}

/// Asks the app to bring menu `i` of its menu bar up to date (enabled / checked states, items
/// filled on demand), the way it would before showing it: WM_INITMENU then WM_INITMENUPOPUP for
/// the menu and its submenus, each with a short timeout (a hung app is skipped). Runs on its own
/// thread; `done` follows on that thread.
pub fn refresh(hwnd: isize, i: usize, done: impl FnOnce() + Send + 'static) {
  let run = move || {
    let h = HWND(hwnd as *mut _);
    let bar = unsafe { GetMenu(h) };
    if bar.is_invalid() {
      return done();
    }
    let send = |msg: u32, w: usize, l: isize| unsafe {
      SendMessageTimeoutW(h, msg, WPARAM(w), LPARAM(l), SMTO_ABORTIFHUNG | SMTO_BLOCK, 150, None).0 != 0
    };
    let deadline = Instant::now() + Duration::from_millis(300);
    if send(WM_INITMENU, bar.0 as usize, 0)
      && let Some((pos, sub, _)) = bar_popups(bar).into_iter().nth(i)
    {
      // Breadth-first: the menu, then its submenus, until the deadline or 16 sends.
      let mut queue = std::collections::VecDeque::from([(sub, pos)]);
      let mut sent = 0;
      while let Some((menu, pos)) = queue.pop_front() {
        if sent >= 16 || Instant::now() >= deadline || !send(WM_INITMENUPOPUP, menu.0 as usize, pos as isize & 0xFFFF) {
          break;
        }
        sent += 1;
        for p in 0..count(menu) {
          if let Some(raw) = read_raw(menu, p).filter(|r| !r.sub.is_invalid()) {
            queue.push_back((raw.sub, p));
          }
        }
      }
    }
    done();
  };
  if let Err(e) = std::thread::Builder::new().name("choc-app-menu-refresh".into()).spawn(run) {
    log::warn!("[app-menus] could not start the refresh: {e}");
  }
}

// --- The front window ----------------------------------------------------------------------------

/// Which menus a window gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
  Profile(Browser),
  /// A real menu bar (its HMENU when detected: a change of menu bar is a new front).
  Hmenu(isize),
  Generic,
}

/// The menus of the window in front on a bar's monitor: only what the titles need. The items are
/// read again each time a menu opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Front {
  pub hwnd: isize,
  pub kind: Kind,
  pub titles: Vec<String>,
  /// The first title is the app menu (shown in bold, in place of the app's name).
  pub app_menu: bool,
  /// Elevated (UIPI drops Choc's input and posts): its own commands show disabled.
  pub blocked: bool,
}

fn class_name(hwnd: isize) -> String {
  let mut buf = [0u16; 128];
  let n = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut buf) };
  String::from_utf16_lossy(&buf[..usize::try_from(n).unwrap_or(0)])
}

/// The menus for window `hwnd` of `exe` / `app_id`. Cheap (no message is sent to the app): called
/// when the front window changes.
pub fn detect(hwnd: isize, exe: &str, app_id: &str) -> Front {
  let blocked = blocked(hwnd);
  if let Some(b) = browser_for(exe, &class_name(hwnd), app_id) {
    let titles = profile(b).into_iter().map(|m| m.title).collect();
    return Front { hwnd, kind: Kind::Profile(b), titles, app_menu: true, blocked };
  }
  let bar = unsafe { GetMenu(HWND(hwnd as *mut _)) };
  if !bar.is_invalid() {
    let titles: Vec<String> = bar_popups(bar).into_iter().map(|(_, _, t)| t).collect();
    if !titles.is_empty() {
      return Front { hwnd, kind: Kind::Hmenu(bar.0 as isize), titles, app_menu: false, blocked };
    }
  }
  let titles = menu_bar::titles().into_iter().map(String::from).collect();
  Front { hwnd, kind: Kind::Generic, titles, app_menu: false, blocked }
}

/// Whether `f` still describes window `hwnd` (else `detect` again): same window, and for a real
/// menu bar the same HMENU (apps swap menu bars).
pub fn still(f: &Front, hwnd: isize) -> bool {
  f.hwnd == hwnd
    && match f.kind {
      Kind::Hmenu(h) => unsafe { GetMenu(HWND(hwnd as *mut _)) }.0 as isize == h,
      _ => true,
    }
}

fn token_elevated(process: HANDLE) -> Option<bool> {
  let mut token = HANDLE::default();
  unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
  let mut el = TOKEN_ELEVATION::default();
  let mut len = 0;
  let r = unsafe {
    GetTokenInformation(token, TokenElevation, Some(&mut el as *mut _ as *mut _), size_of::<TOKEN_ELEVATION>() as u32, &mut len)
  };
  unsafe {
    let _ = CloseHandle(token);
  }
  r.ok()?;
  Some(el.TokenIsElevated != 0)
}

/// Whether Windows drops Choc's input and posted messages to `hwnd` (UIPI: the target runs
/// elevated and Choc doesn't). A process Choc can't even query counts as blocked.
pub fn blocked(hwnd: isize) -> bool {
  static SELF: OnceLock<bool> = OnceLock::new();
  if *SELF.get_or_init(|| token_elevated(unsafe { GetCurrentProcess() }).unwrap_or(false)) {
    return false;
  }
  let mut pid = 0;
  unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
  let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { return true };
  let r = token_elevated(process);
  unsafe {
    let _ = CloseHandle(process);
  }
  r.unwrap_or(true)
}

// --- Running -------------------------------------------------------------------------------------

fn root_of(h: HWND) -> HWND {
  unsafe { GetAncestor(h, GA_ROOTOWNER) }
}

/// Waits (up to ~150 ms) for `target` to be the foreground window again: the menu gave it back
/// when it closed; if it isn't there after 50 ms it is forced. False: it never got there.
fn bring_front(target: isize) -> bool {
  let h = HWND(target as *mut _);
  let root = root_of(h);
  for i in 0..15 {
    if root_of(unsafe { GetForegroundWindow() }) == root {
      return true;
    }
    if i == 5 {
      crate::dwm::force_foreground(h);
    }
    std::thread::sleep(Duration::from_millis(10));
  }
  root_of(unsafe { GetForegroundWindow() }) == root
}

fn post(hwnd: isize, msg: u32, w: usize, l: isize) {
  if let Err(e) = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(w), LPARAM(l)) } {
    log::warn!("[app-menus] post {msg:#x} failed: {e}");
  }
}

/// Runs `action` (anything but `Generic`, which is the bar's) for window `target`, on its own
/// thread: the target is brought to the front first, and nothing is sent if it never gets there.
pub fn run(action: Action, target: isize) {
  let job = move || {
    if !bring_front(target) {
      log::warn!("[app-menus] the window never came back to the front; nothing sent");
      return;
    }
    match action {
      Action::Keys(chords) => {
        release_held();
        for (i, c) in chords.iter().enumerate() {
          if i > 0 {
            std::thread::sleep(Duration::from_millis(10));
          }
          send_events(&chord_events(*c));
        }
      }
      Action::NewTabUrl(url) => {
        release_held();
        send_events(&chord_events(ctrl(b'T')));
        std::thread::sleep(Duration::from_millis(80));
        // The new tab must still be in front before the URL goes in (never typed blind).
        if !bring_front(target) {
          return;
        }
        let mut inputs: Vec<INPUT> = url.encode_utf16().flat_map(|u| [unicode_input(u, false), unicode_input(u, true)]).collect();
        // Delete drops the inline autocomplete; Enter goes.
        inputs.extend([(VK_DEL, false), (VK_DEL, true), (VK_RETURN, false), (VK_RETURN, true)].map(|(vk, up)| key_input(vk, up)));
        send(&inputs);
      }
      Action::WmCommand { hwnd, id } => post(hwnd, WM_COMMAND, id as usize & 0xFFFF, 0),
      Action::MenuCommand { hwnd, hmenu, pos } => post(hwnd, WM_MENUCOMMAND, pos as usize, hmenu),
      Action::SysCommand { hwnd, sc } => post(hwnd, WM_SYSCOMMAND, sc as usize, 0),
      Action::Generic(_) => {}
    }
  };
  if let Err(e) = std::thread::Builder::new().name("choc-app-menu-run".into()).spawn(job) {
    log::warn!("[app-menus] could not start the action: {e}");
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn labels_split_shortcuts_and_drop_mnemonics() {
    assert_eq!(split_label("&Abrir...\tCtrl+O"), ("Abrir...".into(), "Ctrl+O".into()));
    assert_eq!(split_label("Salvar &como"), ("Salvar como".into(), String::new()));
    assert_eq!(split_label("Tom && Jerry\t F5 "), ("Tom & Jerry".into(), "F5".into()));
    assert_eq!(split_label("Fim&"), ("Fim".into(), String::new()));
    assert_eq!(split_label("Ajuda\u{8}F1"), ("Ajuda".into(), "F1".into()));
    assert_eq!(split_label("&&&x"), ("&x".into(), String::new()));
    assert_eq!(split_label(""), (String::new(), String::new()));
  }

  #[test]
  fn profiles_follow_exe_and_class_but_not_web_apps() {
    let cw = CHROMIUM_CLASS;
    assert_eq!(browser_for(r"C:\Program Files\Google\Chrome\Application\chrome.exe", cw, "Chrome"), Some(Browser::Chrome));
    assert_eq!(browser_for(r"C:\x\MSEDGE.EXE", cw, "MSEdge"), Some(Browser::Edge));
    assert_eq!(browser_for(r"C:\x\brave.exe", cw, "Brave"), Some(Browser::Brave));
    assert_eq!(browser_for(r"C:\x\vivaldi.exe", cw, ""), Some(Browser::Vivaldi));
    assert_eq!(browser_for(r"C:\Users\u\AppData\Local\Programs\Opera GX\opera.exe", cw, ""), Some(Browser::OperaGx));
    assert_eq!(browser_for(r"C:\Users\u\AppData\Local\Programs\Opera\opera.exe", cw, ""), Some(Browser::Opera));
    assert_eq!(browser_for(r"C:\x\chromium.exe", cw, ""), Some(Browser::Chromium));
    assert_eq!(browser_for(r"C:\x\firefox.exe", FIREFOX_CLASS, ""), Some(Browser::Firefox));
    // Wrong class: another kind of window of the browser.
    assert_eq!(browser_for(r"C:\x\firefox.exe", cw, ""), None);
    assert_eq!(browser_for(r"C:\x\chrome.exe", "Chrome_RenderWidgetHostHWND", ""), None);
    // Web apps run from the browser's exe but are their own app.
    assert_eq!(browser_for(r"C:\x\chrome.exe", cw, "Chrome._crx_abcdef.UserData.Default"), None);
    assert_eq!(browser_for(r"C:\x\msedge.exe", cw, "www.youtube.com-54E21B02_pd8mbgmqs65xy!App"), None);
    assert_eq!(browser_for(r"C:\x\msedgewebview2.exe", cw, ""), None);
    assert_eq!(browser_for(r"C:\x\notepad.exe", "Notepad", ""), None);
  }

  fn titles(b: Browser) -> Vec<String> {
    profile(b).into_iter().map(|m| m.title).collect()
  }

  fn label_of(menus: &[MenuNode], id: &str) -> Option<String> {
    let mut menus = menus.to_vec();
    menus.iter_mut().find_map(|m| find_mut(&mut m.nodes, id)).map(|n| n.label.clone())
  }

  #[test]
  fn chromium_base_and_overrides_merge() {
    assert_eq!(
      titles(Browser::Chrome),
      ["Google Chrome", "Arquivo", "Editar", "Visualizar", "Histórico", "Favoritos", "Guia", "Janela", "Ajuda"]
    );
    let edge = profile(Browser::Edge);
    assert_eq!(edge[0].title, "Microsoft Edge");
    assert_eq!(label_of(&edge, "incognito").as_deref(), Some("Nova janela InPrivate"));
    assert_eq!(label_of(&edge, "devtools").as_deref(), Some("Ferramentas de desenvolvimento"));
    assert_eq!(label_of(&edge, "about").as_deref(), Some("Sobre o Microsoft Edge"));
    let fav = edge.iter().position(|m| m.title == "Favoritos").unwrap();
    assert_eq!(edge[fav + 1].title, "Ferramentas");
    assert_eq!(edge[0].nodes[0].act, Act::Url("edge://settings"));
    // Chrome keeps the base.
    assert_eq!(label_of(&profile(Browser::Chrome), "incognito").as_deref(), Some("Nova janela anônima"));
    // Brave's Tor window right after the private one.
    let brave = profile(Browser::Brave);
    let file: Vec<_> = brave[1].nodes.iter().map(|n| n.id).collect();
    let i = file.iter().position(|id| *id == "incognito").unwrap();
    assert_eq!(file[i + 1], "tor");
    // Vivaldi / Opera settings are shortcuts.
    assert_eq!(profile(Browser::Vivaldi)[0].nodes[0].act, Act::Key(ch(CTRL, f(12))));
    assert_eq!(profile(Browser::OperaGx)[0].title, "Opera GX");
    assert_eq!(profile(Browser::Opera)[0].nodes[0].act, Act::Key(ch(ALT, b'P' as u16)));
    // Firefox: its own table, "aba".
    let ff = profile(Browser::Firefox);
    assert_eq!(ff[0].title, "Firefox");
    assert_eq!(label_of(&ff, "new-tab").as_deref(), Some("Nova aba"));
    assert!(ff.iter().any(|m| m.title == "Exibir"));
  }

  #[test]
  fn every_browser_profile_merges_cleanly() {
    // debug_assert in `merge` catches a patch naming nothing.
    for b in [
      Browser::Chrome,
      Browser::Edge,
      Browser::Brave,
      Browser::Vivaldi,
      Browser::Opera,
      Browser::OperaGx,
      Browser::Chromium,
      Browser::Firefox,
    ] {
      assert!(!profile(b).is_empty());
    }
  }

  fn leaves<'a>(items: &'a [Item], out: &mut Vec<&'a Item>) {
    for it in items {
      if it.submenu.is_empty() {
        out.push(it);
      } else {
        leaves(&it.submenu, out);
      }
    }
  }

  #[test]
  fn keys_resolve_to_their_action_at_any_depth() {
    let menus = profile(Browser::Chrome);
    let mut actions = Vec::new();
    let all: Vec<Vec<Item>> = menus.iter().map(|m| to_items(&m.nodes, false, false, &mut actions)).collect();
    let view = &all[3];
    let dev = view.iter().find(|i| i.id == "developer").unwrap();
    let console = dev.submenu.iter().find(|i| i.id == "console").unwrap();
    assert_eq!(action_of(&actions, console.key), Some(&Action::Keys(vec![ctrl_shift(b'J')])));
    assert_eq!(console.accel, "Ctrl+Shift+J");
    let settings = &all[0][0];
    assert_eq!(action_of(&actions, settings.key), Some(&Action::NewTabUrl("chrome://settings")));
    // Every leaf has its own key, and keys cover the table exactly.
    let mut out = Vec::new();
    for m in &all {
      leaves(m, &mut out);
    }
    let mut keys: Vec<u32> = out.iter().map(|i| i.key).collect();
    keys.sort_unstable();
    assert_eq!(keys, (1..=actions.len() as u32).collect::<Vec<_>>());
    assert_eq!(action_of(&actions, 0), None);
    assert_eq!(action_of(&actions, actions.len() as u32 + 1), None);
  }

  #[test]
  fn elevated_targets_disable_their_own_commands_only() {
    let menus = profile(Browser::Chrome);
    let mut actions = Vec::new();
    let app = to_items(&menus[0].nodes, false, true, &mut actions);
    assert!(app.iter().find(|i| i.id == "settings").unwrap().disabled);
    assert!(!app.iter().find(|i| i.id == "reveal").unwrap().disabled);
    let win = to_items(&menus[7].nodes, true, true, &mut actions);
    assert_eq!(win[1].label, "Restaurar");
    assert!(!win[0].disabled);
  }

  #[test]
  fn generic_items_get_keys() {
    let mut items = menu_bar::items(1, false, true);
    let mut actions = Vec::new();
    keyed_generic(&mut items, &mut actions);
    assert_eq!(action_of(&actions, items[0].key), Some(&Action::Generic(menu_bar::MINIMIZE)));
    assert_eq!(action_of(&actions, items[2].key), Some(&Action::Generic(menu_bar::CLOSE_ALL)));
  }

  #[test]
  fn chords_press_modifiers_in_order_and_release_in_reverse() {
    assert_eq!(
      chord_events(ctrl_shift(b'N')),
      [(VK_CONTROL, false), (VK_SHIFT, false), (b'N' as u16, false), (b'N' as u16, true), (VK_SHIFT, true), (VK_CONTROL, true)]
    );
    assert_eq!(chord_events(ch(0, f(5))), [(f(5), false), (f(5), true)]);
    assert_eq!(
      chord_events(ch(ALT, VK_LEFT)),
      [(VK_MENU, false), (VK_LEFT, false), (VK_LEFT, true), (VK_MENU, true)]
    );
    assert_eq!(chord_events(ch(ALT | SHIFT | CTRL, VK_DEL))[..3], [(VK_CONTROL, false), (VK_SHIFT, false), (VK_MENU, false)]);
    for vk in [VK_DEL, VK_HOME, VK_END, VK_PGUP, VK_PGDN, VK_LEFT, VK_RIGHT] {
      assert!(is_extended(vk), "{vk:#x}");
    }
    for vk in [VK_CONTROL, VK_SHIFT, VK_MENU, VK_ADD, VK_SUBTRACT, VK_TAB, VK_ESC, b'T' as u16, f(5)] {
      assert!(!is_extended(vk), "{vk:#x}");
    }
    assert_eq!(ch(CTRL, VK_ADD).text(), "Ctrl++");
    assert_eq!(ch(CTRL | SHIFT, VK_PGDN).text(), "Ctrl+Shift+PgDn");
    assert_eq!(ch(ALT | SHIFT, b'I' as u16).text(), "Alt+Shift+I");
    assert_eq!(ch(SHIFT, VK_ESC).text(), "Shift+Esc");
    assert_eq!(ch(0, f(11)).text(), "F11");
  }

  #[test]
  fn held_modifiers_release_with_a_mask_before_alt_or_win() {
    assert!(release_events(&[]).is_empty());
    assert_eq!(release_events(&[VK_LCONTROL]), [(VK_LCONTROL, true)]);
    assert_eq!(release_events(&[VK_LCONTROL, VK_LMENU]), [(VK_MASK, false), (VK_MASK, true), (VK_LCONTROL, true), (VK_LMENU, true)]);
    assert_eq!(release_events(&[VK_RWIN])[..2], [(VK_MASK, false), (VK_MASK, true)]);
  }
}
