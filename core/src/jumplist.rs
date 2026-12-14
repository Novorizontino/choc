//! Another app's taskbar jump list (its pinned and recent / frequent items, its own categories and
//! its tasks), read the way the shell stores it. Windows has no documented API to read another
//! app's lists (`IApplicationDocumentLists` only sees recent / frequent, and not on every build),
//! so this reads the two files the shell keeps per AppUserModelID, the format forensic tools
//! document (libyal "Jump lists format", Eric Zimmerman's JLECmd):
//!
//! - `%APPDATA%\Microsoft\Windows\Recent\AutomaticDestinations\<hash>.automaticDestinations-ms`:
//!   an OLE compound file. Its `DestList` stream lists the items (pin order, last use, use score)
//!   and each item is a shell link in a stream named by its entry number in hex.
//! - `...\CustomDestinations\<hash>.customDestinations-ms`: what the app set with
//!   `ICustomDestinationList`: its categories in order (custom ones with their items, the known
//!   Frequent / Recent ones, the tasks), each item a CLSID followed by that object's persisted
//!   stream (a shell link or a shell item).
//!
//! `<hash>` is the CRC-64 of the uppercase AppID (`app_id_hash`). Apps without an explicit AUMID
//! get one the shell derives from the exe path, with the known folder at its start written as
//! that folder's GUID (`{1AC14E77-...}\notepad.exe`); `candidate_ids` tries the likely forms and
//! the one whose file exists wins.
//!
//! The links are loaded by the shell's own classes (`IPersistStream`), so no link parsing here.
//! Blocking work: call `read` off the UI thread. `cached` is what the last `read` found.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

/// One entry of a jump list: what it shows and what it starts.
#[derive(Clone, Debug, PartialEq)]
pub struct JumpItem {
  pub title: String,
  /// A file path, URI or shell parsing name (`::{...}`) to open.
  pub file: String,
  pub args: String,
  pub dir: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionKind {
  Pinned,
  Recent,
  Frequent,
  Custom,
  Tasks,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Section {
  pub kind: SectionKind,
  pub title: String,
  pub items: Vec<JumpItem>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct JumpList {
  pub sections: Vec<Section>,
}

/// pt-BR names of the shell's own sections.
pub fn section_title(kind: SectionKind) -> &'static str {
  match kind {
    SectionKind::Pinned => "Fixado",
    SectionKind::Recent => "Recentes",
    SectionKind::Frequent => "Frequentes",
    SectionKind::Tasks => "Tarefas",
    SectionKind::Custom => "",
  }
}

// --- AppID hash ------------------------------------------------------------------------------------

const CRC64_POLY: u64 = 0x92C6_4265_D321_39A4;

static CRC64_TABLE: LazyLock<[u64; 256]> = LazyLock::new(|| {
  let mut t = [0u64; 256];
  for (i, slot) in t.iter_mut().enumerate() {
    let mut c = i as u64;
    for _ in 0..8 {
      c = if c & 1 != 0 { (c >> 1) ^ CRC64_POLY } else { c >> 1 };
    }
    *slot = c;
  }
  t
});

/// The file name stem the shell uses for an AppID: CRC-64 (reflected, polynomial 0x92C64265D32139A4,
/// all ones in, nothing out) of the uppercase AppID in UTF-16LE, lowercase hex without padding.
pub fn app_id_hash(app_id: &str) -> String {
  let mut c = u64::MAX;
  for unit in app_id.to_uppercase().encode_utf16() {
    for b in unit.to_le_bytes() {
      c = CRC64_TABLE[((c ^ b as u64) & 0xff) as usize] ^ (c >> 8);
    }
  }
  format!("{c:x}")
}

/// The AppIDs the shell may file an app's lists under, most likely first: an explicit AUMID as
/// is; an exe path as is and with each known folder that contains it (`folders`: GUID text and
/// path) replaced by its GUID, the deepest folder first.
pub fn candidate_ids(app_id: &str, exe: &str, folders: &[(String, String)]) -> Vec<String> {
  let is_path = |s: &str| {
    let b = s.as_bytes();
    b.len() > 3 && b[1] == b':' && b[2] == b'\\'
  };
  let mut out: Vec<String> = Vec::new();
  if !app_id.is_empty() && !is_path(app_id) {
    out.push(app_id.to_string());
  }
  let path = if is_path(app_id) { app_id } else { exe };
  if is_path(path) {
    let mut subs: Vec<(usize, String)> = folders
      .iter()
      .filter_map(|(guid, base)| {
        let base = base.trim_end_matches('\\');
        let rest = path.get(base.len()..)?;
        (!base.is_empty() && path[..base.len()].eq_ignore_ascii_case(base) && rest.starts_with('\\'))
          .then(|| (base.len(), format!("{guid}{rest}")))
      })
      .collect();
    subs.sort_by_key(|s| std::cmp::Reverse(s.0));
    out.extend(subs.into_iter().map(|(_, s)| s));
    out.push(path.to_string());
  }
  let mut seen = Vec::new();
  out.retain(|s| {
    let k = s.to_uppercase();
    !seen.contains(&k) && {
      seen.push(k);
      true
    }
  });
  out
}

// --- DestList ----------------------------------------------------------------------------------------

/// One item of an automatic list.
#[derive(Clone, Debug, PartialEq)]
pub struct DestEntry {
  /// Its stream's name in hex.
  pub entry: u64,
  /// Pin order (None: not pinned).
  pub pin: Option<u32>,
  /// The shell's use score (what Frequent sorts by).
  pub score: f32,
  /// Last use, FILETIME.
  pub time: u64,
  pub path: String,
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
  Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
  Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], o: usize) -> Option<u64> {
  Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// Parses a `DestList` stream. Version 1 (Windows 7 / 8) and 3+ (Windows 10 / 11) differ in the
/// entry layout: 64-bit entry number and the path at 0x72 before; a 32-bit entry number, a use
/// count, the path at 0x82 and 4 trailing bytes after. None when the stream doesn't add up.
pub fn parse_destlist(b: &[u8]) -> Option<Vec<DestEntry>> {
  const HEADER: usize = 32;
  let version = u32_at(b, 0)?;
  let count = u32_at(b, 4)? as usize;
  let (len_at, path_at, tail) = if version <= 1 { (0x70, 0x72, 0) } else { (0x80, 0x82, 4) };
  let mut out = Vec::with_capacity(count.min(1024));
  let mut o = HEADER;
  for _ in 0..count {
    let e = b.get(o..)?;
    let entry = if version <= 1 { u64_at(e, 0x58)? } else { u32_at(e, 0x58)? as u64 };
    let score = f32::from_le_bytes(e.get(0x60..0x64)?.try_into().ok()?);
    let time = u64_at(e, 0x64)?;
    let pin = u32_at(e, 0x6C)?;
    let chars = u16_at(e, len_at)? as usize;
    let raw = e.get(path_at..path_at + chars * 2)?;
    let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    out.push(DestEntry {
      entry,
      pin: (pin != u32::MAX).then_some(pin),
      score: if score.is_finite() { score } else { 0.0 },
      time,
      path: String::from_utf16_lossy(&units),
    });
    o += path_at + chars * 2 + tail;
  }
  Some(out)
}

/// The pinned entries in pin order, then the others for `kind` (Recent: last used first;
/// Frequent: highest score first), the pinned ones left out.
pub fn order_entries(entries: &[DestEntry], kind: SectionKind) -> (Vec<DestEntry>, Vec<DestEntry>) {
  let mut pinned: Vec<DestEntry> = entries.iter().filter(|e| e.pin.is_some()).cloned().collect();
  pinned.sort_by_key(|e| e.pin);
  let mut rest: Vec<DestEntry> = entries.iter().filter(|e| e.pin.is_none()).cloned().collect();
  if kind == SectionKind::Frequent {
    rest.sort_by(|a, b| b.score.total_cmp(&a.score).then(b.time.cmp(&a.time)));
  } else {
    rest.sort_by_key(|e| std::cmp::Reverse(e.time));
  }
  (pinned, rest)
}

// --- CustomDestinations ------------------------------------------------------------------------------

/// A category of a custom destinations file, its items loaded by the caller's loader.
#[derive(Debug, PartialEq)]
pub enum CustomCat<T> {
  /// The app's own category: its name (may be an `@resource` string) and items.
  Custom(String, Vec<T>),
  /// One of the shell's: 1 Frequent, 2 Recent.
  Known(u32),
  Tasks(Vec<T>),
}

const CUSTOM_FOOTER: u32 = 0xBABF_FBAB;

/// Parses a custom destinations file. `load(clsid, rest)` loads the object at the start of
/// `rest` (its persisted stream, after the CLSID) and returns it (None: skipped, a separator) and
/// how many bytes it took; None stops the parse (what was read so far is kept).
pub fn parse_custom<T>(b: &[u8], mut load: impl FnMut(&[u8; 16], &[u8]) -> Option<(Option<T>, usize)>) -> Vec<CustomCat<T>> {
  let mut out = Vec::new();
  let Some(count) = u32_at(b, 4) else { return out };
  let mut o = 12;
  let mut entries = |o: &mut usize, n: u32| -> Option<Vec<T>> {
    let mut items = Vec::new();
    for _ in 0..n {
      let clsid: [u8; 16] = b.get(*o..*o + 16)?.try_into().ok()?;
      let (item, used) = load(&clsid, b.get(*o + 16..)?)?;
      *o += 16 + used;
      items.extend(item);
    }
    Some(items)
  };
  for _ in 0..count {
    let Some(kind) = u32_at(b, o) else { break };
    o += 4;
    let cat = match kind {
      0 => {
        let Some(chars) = u16_at(b, o) else { break };
        let Some(raw) = b.get(o + 2..o + 2 + chars as usize * 2) else { break };
        let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        o += 2 + chars as usize * 2;
        let Some(n) = u32_at(b, o) else { break };
        o += 4;
        let Some(items) = entries(&mut o, n) else { break };
        CustomCat::Custom(String::from_utf16_lossy(&units), items)
      }
      1 => {
        let Some(id) = u32_at(b, o) else { break };
        o += 4;
        CustomCat::Known(id)
      }
      2 => {
        let Some(n) = u32_at(b, o) else { break };
        o += 4;
        let Some(items) = entries(&mut o, n) else { break };
        CustomCat::Tasks(items)
      }
      _ => break,
    };
    out.push(cat);
    if u32_at(b, o) != Some(CUSTOM_FOOTER) {
      break;
    }
    o += 4;
  }
  out
}

/// The sections of a jump list from its custom categories (None: the app set no custom list) and
/// its automatic entries already loaded (`load` turns an entry into an item; None drops it).
/// Shell order: Fixado, then the app's categories in its order (Recent when it set none), then
/// Tarefas. `cap`: items per section.
pub fn assemble(
  custom: Option<Vec<CustomCat<JumpItem>>>,
  entries: &[DestEntry],
  cap: usize,
  mut load: impl FnMut(&DestEntry) -> Option<JumpItem>,
) -> JumpList {
  let custom = custom.unwrap_or_default();
  let mut sections = Vec::new();
  let mut take = |list: &[DestEntry], kind: SectionKind, sections: &mut Vec<Section>| {
    let items: Vec<JumpItem> = list.iter().filter_map(&mut load).take(cap).collect();
    if !items.is_empty() {
      sections.push(Section { kind, title: section_title(kind).to_string(), items });
    }
  };
  let (pinned, _) = order_entries(entries, SectionKind::Recent);
  take(&pinned, SectionKind::Pinned, &mut sections);
  let has_known = custom.iter().any(|c| matches!(c, CustomCat::Known(_)));
  let has_custom = custom.iter().any(|c| matches!(c, CustomCat::Custom(..)));
  if !has_known && !has_custom {
    let (_, recent) = order_entries(entries, SectionKind::Recent);
    take(&recent, SectionKind::Recent, &mut sections);
  }
  let mut tasks = Vec::new();
  for cat in custom {
    match cat {
      CustomCat::Known(id) => {
        let kind = if id == 1 { SectionKind::Frequent } else { SectionKind::Recent };
        let (_, rest) = order_entries(entries, kind);
        take(&rest, kind, &mut sections);
      }
      CustomCat::Custom(name, items) if !items.is_empty() => {
        sections.push(Section { kind: SectionKind::Custom, title: name, items: items.into_iter().take(cap).collect() })
      }
      CustomCat::Tasks(items) => tasks.extend(items),
      CustomCat::Custom(..) => {}
    }
  }
  if !tasks.is_empty() {
    tasks.truncate(cap);
    sections.push(Section { kind: SectionKind::Tasks, title: section_title(SectionKind::Tasks).to_string(), items: tasks });
  }
  JumpList { sections }
}

// --- Reading (Windows) ---------------------------------------------------------------------------

/// Items read per section at most (the menu shows fewer and the rest under "Mais").
pub const MAX_PER_SECTION: usize = 20;

struct Cached {
  stamps: (Option<SystemTime>, Option<SystemTime>),
  list: JumpList,
}

/// Lists by hash, with the files' modification times they were read at.
static CACHE: LazyLock<Mutex<HashMap<String, Cached>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// (app id, exe) -> the hash whose files exist.
static RESOLVED: LazyLock<Mutex<HashMap<(String, String), String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn recent_dir() -> Option<PathBuf> {
  Some(Path::new(&std::env::var_os("APPDATA")?).join(r"Microsoft\Windows\Recent"))
}

fn files_of(dir: &Path, hash: &str) -> (PathBuf, PathBuf) {
  (
    dir.join("AutomaticDestinations").join(format!("{hash}.automaticDestinations-ms")),
    dir.join("CustomDestinations").join(format!("{hash}.customDestinations-ms")),
  )
}

fn mtime(p: &Path) -> Option<SystemTime> {
  std::fs::metadata(p).ok()?.modified().ok()
}

/// What the last `read` found for this app, without touching the disk (UI thread).
pub fn cached(app_id: &str, exe: &str) -> Option<JumpList> {
  let hash = RESOLVED.lock().ok()?.get(&(app_id.to_string(), exe.to_string()))?.clone();
  Some(CACHE.lock().ok()?.get(&hash)?.list.clone())
}

/// The app's jump list (empty when it has none or it can't be read). Re-reads the files only
/// when they changed since the last call. Blocking: COM and file reads.
pub fn read(app_id: &str, exe: &str) -> JumpList {
  imp::read(app_id, exe).unwrap_or_default()
}

/// Opens a jump list item, as Explorer's child like other launches. Blocking.
pub fn open(item: &JumpItem) -> Result<(), String> {
  imp::open(item)
}

mod imp {
  use super::*;

  use windows::Win32::Foundation::PROPERTYKEY;
  use windows::Win32::System::Com::StructuredStorage::{
    CreateILockBytesOnHGlobal, IStorage, PropVariantClear, PropVariantToStringAlloc, StgOpenStorageOnILockBytes,
  };
  use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistStream, IStream, STGM_READ, STGM_SHARE_DENY_WRITE,
    STGM_SHARE_EXCLUSIVE, STREAM_SEEK_CUR,
  };
  use windows::Win32::UI::Shell::Common::ITEMIDLIST;
  use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
  use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesCommon, FOLDERID_ProgramFilesX86,
    FOLDERID_RoamingAppData, FOLDERID_System, FOLDERID_SystemX86, FOLDERID_UserProgramFiles, FOLDERID_Windows, IShellItem,
    IShellLinkW, KF_FLAG_DONT_VERIFY, SHCreateMemStream, SHGetKnownFolderPath, SHGetNameFromIDList, SHLoadIndirectString,
    SIGDN, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY, ShellExecuteW,
  };
  use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
  use windows::core::{GUID, Interface, PCWSTR, PWSTR, w};

  use crate::{com_init, from_wide, wide};

  const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9), pid: 2 };

  fn known_folders() -> &'static [(String, String)] {
    static F: LazyLock<Vec<(String, String)>> = LazyLock::new(|| {
      let ids = [
        FOLDERID_System,
        FOLDERID_SystemX86,
        FOLDERID_Windows,
        FOLDERID_ProgramFiles,
        FOLDERID_ProgramFilesX86,
        FOLDERID_ProgramFilesCommon,
        FOLDERID_UserProgramFiles,
        FOLDERID_LocalAppData,
        FOLDERID_RoamingAppData,
        FOLDERID_Profile,
      ];
      ids
        .iter()
        .filter_map(|id| {
          let p = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None) }.ok()?;
          let s = unsafe { p.to_string() }.ok();
          unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
          Some((format!("{{{id:?}}}"), s?))
        })
        .collect()
    });
    &F
  }

  /// The hash of the first candidate AppID whose lists exist.
  fn resolve(dir: &Path, app_id: &str, exe: &str) -> Option<String> {
    let key = (app_id.to_string(), exe.to_string());
    if let Some(h) = RESOLVED.lock().ok()?.get(&key) {
      let (a, c) = files_of(dir, h);
      if a.exists() || c.exists() {
        return Some(h.clone());
      }
    }
    let found = candidate_ids(app_id, exe, known_folders()).into_iter().map(|id| app_id_hash(&id)).find(|h| {
      let (a, c) = files_of(dir, h);
      a.exists() || c.exists()
    })?;
    RESOLVED.lock().ok()?.insert(key, found.clone());
    Some(found)
  }

  pub fn read(app_id: &str, exe: &str) -> Option<JumpList> {
    let dir = recent_dir()?;
    let hash = resolve(&dir, app_id, exe)?;
    let (auto, custom) = files_of(&dir, &hash);
    let stamps = (mtime(&auto), mtime(&custom));
    if let Some(c) = CACHE.lock().ok()?.get(&hash).filter(|c| c.stamps == stamps) {
      return Some(c.list.clone());
    }
    com_init();
    let custom_cats = stamps.1.and_then(|_| std::fs::read(&custom).ok()).map(|b| parse_custom(&b, load_object));
    let storage = stamps.0.and_then(|_| open_storage(&auto));
    let entries = storage.as_ref().and_then(read_destlist).unwrap_or_default();
    let list = assemble(custom_cats, &entries, MAX_PER_SECTION, |e| storage.as_ref().and_then(|s| load_entry(s, e)));
    CACHE.lock().ok()?.insert(hash, Cached { stamps, list: list.clone() });
    Some(list)
  }

  /// The compound file, read into memory first so the shell writing it meanwhile never waits on us.
  fn open_storage(path: &Path) -> Option<IStorage> {
    let bytes = std::fs::read(path).ok()?;
    unsafe {
      let lb = CreateILockBytesOnHGlobal(None, true).ok()?;
      lb.WriteAt(0, bytes.as_ptr() as *const _, bytes.len() as u32, None).ok()?;
      StgOpenStorageOnILockBytes(&lb, None, STGM_READ | STGM_SHARE_DENY_WRITE, None, None).ok()
    }
  }

  fn open_stream(stg: &IStorage, name: &str) -> Option<IStream> {
    let n = wide(name);
    unsafe { stg.OpenStream(PCWSTR(n.as_ptr()), None, STGM_READ | STGM_SHARE_EXCLUSIVE, 0) }.ok()
  }

  fn read_all(s: &IStream) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
      let mut n = 0u32;
      let hr = unsafe { s.Read(buf.as_mut_ptr() as *mut _, buf.len() as u32, Some(&mut n)) };
      if hr.is_err() || n == 0 {
        break;
      }
      out.extend_from_slice(&buf[..n as usize]);
      if out.len() > 4 << 20 {
        break;
      }
    }
    out
  }

  fn read_destlist(stg: &IStorage) -> Option<Vec<DestEntry>> {
    parse_destlist(&read_all(&open_stream(stg, "DestList")?))
  }

  fn name_of(pidl: *const ITEMIDLIST, how: SIGDN) -> Option<String> {
    let p = unsafe { SHGetNameFromIDList(pidl, how) }.ok()?;
    let s = unsafe { p.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s.filter(|s| !s.is_empty())
  }

  fn indirect(s: &str) -> String {
    if !s.starts_with('@') {
      return s.to_string();
    }
    let src = wide(s);
    let mut buf = [0u16; 512];
    match unsafe { SHLoadIndirectString(PCWSTR(src.as_ptr()), &mut buf, None) } {
      Ok(()) => from_wide(&buf),
      Err(_) => String::new(),
    }
  }

  fn title_prop(obj: &IPersistStream) -> Option<String> {
    let store: IPropertyStore = obj.cast().ok()?;
    unsafe {
      let mut pv = store.GetValue(&PKEY_TITLE).ok()?;
      let s = PropVariantToStringAlloc(&pv).ok();
      let _ = PropVariantClear(&mut pv);
      let s = s?;
      let out = s.to_string().ok();
      CoTaskMemFree(Some(s.0 as *const _));
      out.map(|t| indirect(&t)).filter(|t| !t.trim().is_empty())
    }
  }

  fn wbuf_string(f: impl FnOnce(&mut [u16]) -> windows::core::Result<()>) -> String {
    let mut buf = vec![0u16; 2048];
    if f(&mut buf).is_ok() { from_wide(&buf) } else { String::new() }
  }

  /// An item from a loaded shell link or shell item (None: a separator, or nothing to open).
  fn item_of(obj: &IPersistStream) -> Option<JumpItem> {
    if let Ok(link) = obj.cast::<IShellLinkW>() {
      let path = wbuf_string(|b| unsafe { link.GetPath(b, std::ptr::null_mut(), 0) });
      let args = wbuf_string(|b| unsafe { link.GetArguments(b) });
      let dir = wbuf_string(|b| unsafe { link.GetWorkingDirectory(b) });
      let pidl = unsafe { link.GetIDList() }.ok().filter(|p| !p.is_null());
      let (file, shown) = match pidl {
        Some(p) => {
          let r = (name_of(p, SIGDN_DESKTOPABSOLUTEPARSING), name_of(p, SIGDN_NORMALDISPLAY));
          unsafe { CoTaskMemFree(Some(p as *const _)) };
          r
        }
        None => (None, None),
      };
      let file = if path.is_empty() { file.unwrap_or_default() } else { path };
      let desc = indirect(&wbuf_string(|b| unsafe { link.GetDescription(b) }));
      let title = title_prop(obj)
        .or_else(|| Some(desc).filter(|d| !d.trim().is_empty()))
        .or(shown)
        .or_else(|| Path::new(&file).file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default();
      if file.is_empty() || title.trim().is_empty() {
        return None;
      }
      return Some(JumpItem { title, file, args, dir });
    }
    let item: IShellItem = obj.cast().ok()?;
    let name = |how| unsafe {
      let p: PWSTR = item.GetDisplayName(how).ok()?;
      let s = p.to_string().ok();
      CoTaskMemFree(Some(p.0 as *const _));
      s
    };
    let file = name(SIGDN_DESKTOPABSOLUTEPARSING)?;
    let title = name(SIGDN_NORMALDISPLAY).unwrap_or_else(|| file.clone());
    Some(JumpItem { title, file, args: String::new(), dir: String::new() })
  }

  fn guid_of(b: &[u8; 16]) -> GUID {
    GUID {
      data1: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
      data2: u16::from_le_bytes([b[4], b[5]]),
      data3: u16::from_le_bytes([b[6], b[7]]),
      data4: [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
    }
  }

  /// `parse_custom`'s loader: the object of class `clsid` loaded from the start of `rest`.
  fn load_object(clsid: &[u8; 16], rest: &[u8]) -> Option<(Option<JumpItem>, usize)> {
    unsafe {
      let obj: IPersistStream = CoCreateInstance(&guid_of(clsid), None, CLSCTX_INPROC_SERVER).ok()?;
      let stream = SHCreateMemStream(Some(rest))?;
      obj.Load(&stream).ok()?;
      let mut pos = 0u64;
      stream.Seek(0, STREAM_SEEK_CUR, Some(&mut pos)).ok()?;
      Some((item_of(&obj), pos as usize))
    }
  }

  /// An automatic entry's item: its link stream, or its DestList path. Local files that are gone
  /// are left out, like the shell does.
  fn load_entry(stg: &IStorage, e: &DestEntry) -> Option<JumpItem> {
    let from_link = open_stream(stg, &format!("{:x}", e.entry)).and_then(|s| unsafe {
      let obj: IPersistStream = CoCreateInstance(&windows::Win32::UI::Shell::ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
      obj.Load(&s).ok()?;
      item_of(&obj)
    });
    let item = from_link.or_else(|| {
      let title = Path::new(&e.path).file_name()?.to_string_lossy().into_owned();
      Some(JumpItem { title, file: e.path.clone(), args: String::new(), dir: String::new() })
    })?;
    let b = item.file.as_bytes();
    let local = b.len() > 3 && b[1] == b':' && b[2] == b'\\';
    (!local || Path::new(&item.file).exists()).then_some(item)
  }

  pub fn open(item: &JumpItem) -> Result<(), String> {
    let args = Some(item.args.as_str()).filter(|a| !a.trim().is_empty());
    let dir = Some(item.dir.as_str()).filter(|d| !d.trim().is_empty());
    match crate::shellexec::open(&item.file, args, dir) {
      Ok(()) => return Ok(()),
      Err(e) => log::info!("jump list item via Explorer failed ({e}); opening it directly"),
    }
    let file = wide(&item.file);
    let params = args.map(wide);
    let dirw = dir.map(wide);
    crate::allow_foreground();
    let r = unsafe {
      ShellExecuteW(
        None,
        w!("open"),
        PCWSTR(file.as_ptr()),
        params.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        dirw.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        SW_SHOWNORMAL,
      )
    };
    if r.0 as isize > 32 { Ok(()) } else { Err(format!("ShellExecute failed ({})", r.0 as isize)) }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn hashes_match_the_shell() {
    // File names the shell itself uses (also published by forensic references).
    assert_eq!(app_id_hash("Microsoft.Windows.Explorer"), "f01b4d95cf55d32a");
    assert_eq!(app_id_hash("Chrome"), "5d696d521de238c3");
    assert_eq!(app_id_hash("MSEdge"), "ccba5a5986c77e43");
    assert_eq!(app_id_hash(r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\notepad.exe"), "9b9cdc69c1c24e2b");
    // Case does not matter; no zero padding.
    assert_eq!(app_id_hash("microsoft.windows.explorer"), "f01b4d95cf55d32a");
    assert_eq!(app_id_hash("Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"), "a61657a5e5dfbdc");
  }

  #[test]
  fn candidates_swap_the_deepest_known_folder_for_its_guid() {
    let folders = vec![
      ("{F38BF404-1D43-42F2-9305-67DE0B28FC23}".to_string(), r"C:\Windows".to_string()),
      ("{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}".to_string(), r"C:\Windows\System32".to_string()),
    ];
    let c = candidate_ids(r"c:\windows\system32\notepad.exe", r"c:\windows\system32\notepad.exe", &folders);
    assert_eq!(
      c,
      [
        r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\notepad.exe",
        r"{F38BF404-1D43-42F2-9305-67DE0B28FC23}\system32\notepad.exe",
        r"c:\windows\system32\notepad.exe",
      ]
    );
    assert_eq!(app_id_hash(&c[0]), "9b9cdc69c1c24e2b");
    // An explicit AUMID first, then the exe forms.
    let c = candidate_ids("Chrome", r"C:\Windows\x.exe", &folders);
    assert_eq!(c[0], "Chrome");
    assert_eq!(c.len(), 3);
    // A folder that merely shares a prefix doesn't count.
    assert_eq!(candidate_ids("", r"C:\WindowsApps\a.exe", &folders), [r"C:\WindowsApps\a.exe"]);
  }

  fn entry_v4(num: u32, pin: i32, score: f32, time: u64, path: &str) -> Vec<u8> {
    let mut e = vec![0u8; 0x82];
    e[0x58..0x5C].copy_from_slice(&num.to_le_bytes());
    e[0x60..0x64].copy_from_slice(&score.to_le_bytes());
    e[0x64..0x6C].copy_from_slice(&time.to_le_bytes());
    e[0x6C..0x70].copy_from_slice(&pin.to_le_bytes());
    let units: Vec<u16> = path.encode_utf16().collect();
    e[0x80..0x82].copy_from_slice(&(units.len() as u16).to_le_bytes());
    for u in units {
      e.extend_from_slice(&u.to_le_bytes());
    }
    e.extend_from_slice(&[0, 0, 0, 0]);
    e
  }

  fn destlist(version: u32, entries: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0u8; 32];
    b[0..4].copy_from_slice(&version.to_le_bytes());
    b[4..8].copy_from_slice(&(entries.len() as u32).to_le_bytes());
    for e in entries {
      b.extend_from_slice(e);
    }
    b
  }

  #[test]
  fn destlist_v4_entries_parse_and_sort() {
    let b = destlist(
      4,
      &[
        entry_v4(1, -1, 2.0, 100, r"C:\a.txt"),
        entry_v4(2, 1, 1.0, 50, r"C:\pinned-second.txt"),
        entry_v4(0xa, -1, 9.0, 10, r"C:\often.txt"),
        entry_v4(3, 0, 1.0, 5, r"C:\pinned-first.txt"),
      ],
    );
    let e = parse_destlist(&b).unwrap();
    assert_eq!(e.len(), 4);
    assert_eq!((e[2].entry, e[2].pin, e[2].path.as_str()), (10, None, r"C:\often.txt"));
    assert_eq!(e[1].pin, Some(1));
    let (pinned, recent) = order_entries(&e, SectionKind::Recent);
    assert_eq!(pinned.iter().map(|e| e.entry).collect::<Vec<_>>(), [3, 2]);
    assert_eq!(recent.iter().map(|e| e.entry).collect::<Vec<_>>(), [1, 10]);
    let (_, frequent) = order_entries(&e, SectionKind::Frequent);
    assert_eq!(frequent.iter().map(|e| e.entry).collect::<Vec<_>>(), [10, 1]);
  }

  #[test]
  fn destlist_v1_and_truncated_streams() {
    let mut e = vec![0u8; 0x72];
    e[0x58..0x60].copy_from_slice(&7u64.to_le_bytes());
    e[0x6C..0x70].copy_from_slice(&(-1i32).to_le_bytes());
    e[0x70..0x72].copy_from_slice(&1u16.to_le_bytes());
    e.extend_from_slice(&[b'x', 0]);
    let b = destlist(1, &[e]);
    let parsed = parse_destlist(&b).unwrap();
    assert_eq!((parsed[0].entry, parsed[0].path.as_str()), (7, "x"));
    let full = destlist(4, &[entry_v4(1, -1, 0.0, 0, "abc")]);
    assert!(parse_destlist(&full[..full.len() - 6]).is_none());
    assert!(parse_destlist(&[1, 2]).is_none());
  }

  /// A fake object stream: one length byte, then that many bytes of title.
  fn obj(title: &str) -> Vec<u8> {
    let mut v = vec![0x11u8; 16];
    v.push(title.len() as u8);
    v.extend_from_slice(title.as_bytes());
    v
  }

  fn fake_load(_: &[u8; 16], rest: &[u8]) -> Option<(Option<JumpItem>, usize)> {
    let n = *rest.first()? as usize;
    let t = std::str::from_utf8(rest.get(1..1 + n)?).ok()?.to_string();
    let item = (!t.is_empty()).then(|| JumpItem { title: t.clone(), file: t, args: String::new(), dir: String::new() });
    Some((item, 1 + n))
  }

  fn custom_file() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&2u32.to_le_bytes());
    b.extend_from_slice(&3u32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    // Custom "Docs" with two items.
    b.extend_from_slice(&0u32.to_le_bytes());
    let name: Vec<u16> = "Docs".encode_utf16().collect();
    b.extend_from_slice(&(name.len() as u16).to_le_bytes());
    for u in name {
      b.extend_from_slice(&u.to_le_bytes());
    }
    b.extend_from_slice(&2u32.to_le_bytes());
    b.extend(obj("d1"));
    b.extend(obj("d2"));
    b.extend_from_slice(&CUSTOM_FOOTER.to_le_bytes());
    // Known: Frequent.
    b.extend_from_slice(&1u32.to_le_bytes());
    b.extend_from_slice(&1u32.to_le_bytes());
    b.extend_from_slice(&CUSTOM_FOOTER.to_le_bytes());
    // Tasks: one, a separator, another.
    b.extend_from_slice(&2u32.to_le_bytes());
    b.extend_from_slice(&3u32.to_le_bytes());
    b.extend(obj("Nova janela"));
    b.extend(obj(""));
    b.extend(obj("Nova janela anônima"));
    b.extend_from_slice(&CUSTOM_FOOTER.to_le_bytes());
    b
  }

  #[test]
  fn custom_destinations_parse_in_order() {
    let cats = parse_custom(&custom_file(), fake_load);
    assert_eq!(cats.len(), 3);
    match &cats[0] {
      CustomCat::Custom(n, items) => {
        assert_eq!(n, "Docs");
        assert_eq!(items.len(), 2);
      }
      c => panic!("{c:?}"),
    }
    assert_eq!(cats[1], CustomCat::Known(1));
    match &cats[2] {
      CustomCat::Tasks(items) => assert_eq!(items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["Nova janela", "Nova janela anônima"]),
      c => panic!("{c:?}"),
    }
    // A failing loader keeps what came before.
    let cut = parse_custom(&custom_file(), |c, r| fake_load(c, r).filter(|(i, _)| i.as_ref().is_none_or(|i| i.title != "d2")));
    assert!(cut.is_empty());
  }

  #[test]
  fn sections_follow_the_shell_order() {
    let entries = vec![
      DestEntry { entry: 1, pin: Some(0), score: 0.0, time: 1, path: "p".into() },
      DestEntry { entry: 2, pin: None, score: 5.0, time: 1, path: "f".into() },
      DestEntry { entry: 3, pin: None, score: 1.0, time: 9, path: "r".into() },
    ];
    let load = |e: &DestEntry| Some(JumpItem { title: e.path.clone(), file: e.path.clone(), args: String::new(), dir: String::new() });
    let titles = |l: &JumpList| l.sections.iter().map(|s| (s.title.clone(), s.items.iter().map(|i| i.title.clone()).collect::<Vec<_>>())).collect::<Vec<_>>();
    // No custom list: Fixado and Recentes.
    let l = assemble(None, &entries, 5, load);
    assert_eq!(titles(&l), [("Fixado".to_string(), vec!["p".to_string()]), ("Recentes".to_string(), vec!["r".to_string(), "f".to_string()])]);
    // The app's categories in its order, tasks last, Frequent by score.
    let custom = parse_custom(&custom_file(), fake_load);
    let l = assemble(Some(custom), &entries, 1, load);
    let t = titles(&l);
    assert_eq!(t.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["Fixado", "Docs", "Frequentes", "Tarefas"]);
    assert_eq!(t[2].1, ["f"]);
    assert_eq!(t[3].1, ["Nova janela"], "capped");
    // Nothing at all: no sections.
    assert!(assemble(None, &[], 5, load).sections.is_empty());
  }
}
