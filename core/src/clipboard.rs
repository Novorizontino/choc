//! Win+V clipboard history.
//!
//! Windows' own history (`Windows.ApplicationModel.DataTransfer.Clipboard`) works for this
//! unpackaged app as long as it is used from an STA thread, so everything runs on one STA thread
//! ("choc-clipboard") that also owns a message-only window registered with
//! AddClipboardFormatListener. If the history API is refused (AccessDenied or an error), Choc
//! keeps its own in-memory history of the last 25 text/image copies instead.
//!
//! Commands queue a request and wake the thread; replies come back over a channel.
//! `clipboard-changed` goes to the clipboard window only, and only while it is shown (it reloads
//! on `menu-shown` anyway), so copies made while the menu is closed cost almost nothing.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use base64::Engine;
use serde::Serialize;
use windows::ApplicationModel::DataTransfer::{
  Clipboard, ClipboardHistoryItem, ClipboardHistoryItemsResultStatus, SetHistoryItemAsContentStatus, StandardDataFormats,
};
use windows::Graphics::Imaging::{
  BitmapAlphaMode, BitmapDecoder, BitmapInterpolationMode, BitmapPixelFormat, BitmapTransform, ColorManagementMode,
  ExifOrientationMode,
};
use windows::Storage::Streams::{DataWriter, IRandomAccessStream, InMemoryRandomAccessStream};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
  AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
  OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
  INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
  CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, KillTimer, MSG, PostMessageW,
  RegisterClassW, SetTimer, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLIPBOARDUPDATE, WM_TIMER, WNDCLASSW,
};
use windows::core::w;

const MAX_ITEMS: usize = 25;
const MAX_TEXT: usize = 2000;
const THUMB: f64 = 320.0;
/// Images bigger than this keep only their thumbnail in Choc's own history.
const MAX_DIB: usize = 32 * 1024 * 1024;
/// Texts bigger than this (UTF-16 bytes) are not recorded in Choc's own history.
const MAX_TEXT_BYTES: usize = 1024 * 1024;
const WM_REQUEST: u32 = WM_APP + 0x301;
const TIMER_CHANGED: usize = 1;

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardItem {
  pub id: String,
  pub kind: &'static str,
  pub text: Option<String>,
  /// JPEG or PNG data URL of the thumbnail.
  pub image: Option<String>,
  /// ISO 8601, UTC.
  pub time: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardHistory {
  pub enabled: bool,
  pub items: Vec<ClipboardItem>,
}

type Reply = Sender<Result<(), String>>;

enum Request {
  Get(Sender<ClipboardHistory>),
  Refresh,
  Paste(String, Reply),
  Delete(String, Reply),
  Clear(Reply),
}

static QUEUE: LazyLock<Mutex<Vec<Request>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static WINDOW: AtomicIsize = AtomicIsize::new(0);

enum Payload {
  Text(String),
  Dib(Vec<u8>),
  None,
}

/// An entry of Choc's own history (fallback mode).
struct Own {
  item: ClipboardItem,
  payload: Payload,
  thumb_done: bool,
}

#[derive(PartialEq, Clone, Copy)]
enum Mode {
  Unknown,
  /// Windows' history is readable (on or off).
  Windows,
  /// Windows refused: Choc's own list.
  Own,
}

struct State {
  mode: Mode,
  own: VecDeque<Own>,
  next_id: u64,
  /// Windows history items from the last read, by id, with their converted form.
  history: HashMap<String, (ClipboardHistoryItem, ClipboardItem)>,
}

thread_local! {
  static STATE: RefCell<State> =
    RefCell::new(State { mode: Mode::Unknown, own: VecDeque::new(), next_id: 1, history: HashMap::new() });
}

fn now_iso() -> String {
  let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
  crate::winrt::iso8601(ms * 10_000 + 116_444_736_000_000_000)
}

fn trim_text(s: &str) -> String {
  s.chars().take(MAX_TEXT).collect()
}

/// BGRA pixels -> JPEG data URL when opaque, PNG otherwise.
fn encode_thumb(w: u32, h: u32, bgra: &[u8]) -> Option<String> {
  if bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 255) {
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 82).encode(bgra, w as u16, h as u16, jpeg_encoder::ColorType::Bgra).ok()?;
    return Some(format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(jpeg)));
  }
  crate::icons::encode_png(w, h, bgra)
}

/// Decodes an image stream into a thumbnail (longest side <= 320 px) data URL.
fn thumbnail(stream: &IRandomAccessStream, alpha: BitmapAlphaMode) -> Option<String> {
  let decoder = BitmapDecoder::CreateAsync(stream).ok()?.join().ok()?;
  let (w, h) = (decoder.OrientedPixelWidth().ok()?, decoder.OrientedPixelHeight().ok()?);
  if w == 0 || h == 0 {
    return None;
  }
  let scale = (THUMB / w.max(h) as f64).min(1.0);
  let tw = ((w as f64 * scale).round() as u32).max(1);
  let th = ((h as f64 * scale).round() as u32).max(1);
  let transform = BitmapTransform::new().ok()?;
  transform.SetScaledWidth(tw).ok()?;
  transform.SetScaledHeight(th).ok()?;
  transform.SetInterpolationMode(BitmapInterpolationMode::Fant).ok()?;
  let pixels = decoder
    .GetPixelDataTransformedAsync(
      BitmapPixelFormat::Bgra8,
      alpha,
      &transform,
      ExifOrientationMode::RespectExifOrientation,
      ColorManagementMode::DoNotColorManage,
    )
    .ok()?
    .join()
    .ok()?
    .DetachPixelData()
    .ok()?;
  if pixels.len() < (tw * th * 4) as usize {
    return None;
  }
  encode_thumb(tw, th, &pixels[..(tw * th * 4) as usize])
}

/// A CF_DIB block as a .bmp file in memory (BITMAPFILEHEADER + the DIB).
fn dib_stream(dib: &[u8]) -> Option<IRandomAccessStream> {
  if dib.len() < 40 {
    return None;
  }
  let u32_at = |o: usize| u32::from_le_bytes([dib[o], dib[o + 1], dib[o + 2], dib[o + 3]]);
  let header = u32_at(0) as usize;
  let bits = u16::from_le_bytes([dib[14], dib[15]]);
  let compression = u32_at(16);
  let used = u32_at(32) as usize;
  let palette = if used > 0 { used } else if bits <= 8 { 1 << bits } else { 0 };
  // BI_BITFIELDS with a plain BITMAPINFOHEADER: three masks follow the header.
  let masks = if compression == 3 && header == 40 { 12 } else { 0 };
  let offset = 14 + header + palette * 4 + masks;
  let mut file = Vec::with_capacity(14 + dib.len());
  file.extend_from_slice(b"BM");
  file.extend_from_slice(&((14 + dib.len()) as u32).to_le_bytes());
  file.extend_from_slice(&[0; 4]);
  file.extend_from_slice(&(offset as u32).to_le_bytes());
  file.extend_from_slice(dib);
  let stream = InMemoryRandomAccessStream::new().ok()?;
  let writer = DataWriter::CreateDataWriter(&stream).ok()?;
  writer.WriteBytes(&file).ok()?;
  writer.StoreAsync().ok()?.join().ok()?;
  let _ = writer.DetachStream();
  stream.Seek(0).ok()?;
  windows_core::Interface::cast(&stream).ok()
}

// ---- Win32 clipboard (own history) ----

fn open_clipboard(hwnd: HWND) -> bool {
  for _ in 0..10 {
    if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
      return true;
    }
    std::thread::sleep(Duration::from_millis(15));
  }
  false
}

fn global_bytes(h: HANDLE) -> Option<Vec<u8>> {
  global_bytes_max(h, usize::MAX)
}

/// Like `global_bytes`, but gives up (without copying) when the block is larger than `max`.
fn global_bytes_max(h: HANDLE, max: usize) -> Option<Vec<u8>> {
  let g = HGLOBAL(h.0);
  unsafe {
    let size = GlobalSize(g);
    if size > max {
      return None;
    }
    let ptr = GlobalLock(g) as *const u8;
    if ptr.is_null() || size == 0 {
      return None;
    }
    let v = std::slice::from_raw_parts(ptr, size).to_vec();
    let _ = GlobalUnlock(g);
    Some(v)
  }
}

/// Reads the current clipboard as text or a DIB, honouring the formats password managers use
/// to keep secrets out of clipboard history.
fn read_clipboard(hwnd: HWND) -> Payload {
  if !open_clipboard(hwnd) {
    return Payload::None;
  }
  let payload = unsafe {
    let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
    let can_include = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
    let excluded = IsClipboardFormatAvailable(exclude).is_ok()
      || (IsClipboardFormatAvailable(can_include).is_ok()
        && GetClipboardData(can_include)
          .ok()
          .and_then(global_bytes)
          .is_some_and(|b| b.len() >= 4 && b[..4] == [0, 0, 0, 0]));
    if excluded {
      Payload::None
    } else if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok() {
      // Huge texts (a whole log, a dump) are not kept: the list only shows MAX_TEXT chars anyway.
      match GetClipboardData(CF_UNICODETEXT.0 as u32).ok().and_then(|h| global_bytes_max(h, MAX_TEXT_BYTES)) {
        Some(b) => {
          let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
          let text = crate::from_wide(&units);
          if text.trim().is_empty() { Payload::None } else { Payload::Text(text) }
        }
        None => Payload::None,
      }
    } else if IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok() {
      GetClipboardData(CF_DIB.0 as u32).ok().and_then(global_bytes).map_or(Payload::None, Payload::Dib)
    } else {
      Payload::None
    }
  };
  unsafe {
    let _ = CloseClipboard();
  }
  payload
}

fn write_clipboard(hwnd: HWND, payload: &Payload) -> Result<(), String> {
  let (format, bytes): (u32, Vec<u8>) = match payload {
    Payload::Text(t) => (CF_UNICODETEXT.0 as u32, crate::wide(t).iter().flat_map(|u| u.to_le_bytes()).collect()),
    Payload::Dib(d) => (CF_DIB.0 as u32, d.clone()),
    Payload::None => return Err("Este item não pode mais ser colado".into()),
  };
  if !open_clipboard(hwnd) {
    return Err("A área de transferência está ocupada".into());
  }
  let r = unsafe {
    (|| -> windows::core::Result<()> {
      EmptyClipboard()?;
      let g = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
      let ptr = GlobalLock(g) as *mut u8;
      if ptr.is_null() {
        let _ = GlobalFree(Some(g));
        return Err(windows::core::Error::from_thread());
      }
      std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
      let _ = GlobalUnlock(g);
      if let Err(e) = SetClipboardData(format, Some(HANDLE(g.0))) {
        let _ = GlobalFree(Some(g));
        return Err(e);
      }
      Ok(())
    })()
  };
  unsafe {
    let _ = CloseClipboard();
  }
  r.map_err(|e| e.message())
}

/// Adds the current clipboard to Choc's own history (or moves an equal entry to the top).
fn record_own(st: &mut State, hwnd: HWND) {
  let payload = read_clipboard(hwnd);
  let same = |p: &Payload| match (p, &payload) {
    (Payload::Text(a), Payload::Text(b)) => a == b,
    (Payload::Dib(a), Payload::Dib(b)) => a.len() == b.len() && a == b,
    _ => false,
  };
  if matches!(payload, Payload::None) {
    return;
  }
  if let Some(i) = st.own.iter().position(|o| same(&o.payload)) {
    let mut o = st.own.remove(i).unwrap();
    o.item.time = now_iso();
    st.own.push_front(o);
    return;
  }
  let id = format!("c{}", st.next_id);
  st.next_id += 1;
  let (kind, text, payload) = match payload {
    Payload::Text(t) => ("text", Some(trim_text(&t)), Payload::Text(t)),
    Payload::Dib(d) => ("image", None, Payload::Dib(d)),
    Payload::None => return,
  };
  let mut own = Own { item: ClipboardItem { id, kind, text, image: None, time: now_iso() }, payload, thumb_done: false };
  // A very large image keeps only its thumbnail (as own_history would), made now so the full
  // pixels are not held until the menu opens.
  if let Payload::Dib(d) = &own.payload
    && d.len() > MAX_DIB
  {
    own.item.image = dib_stream(d).and_then(|s| thumbnail(&s, BitmapAlphaMode::Ignore));
    own.payload = Payload::None;
    own.thumb_done = true;
  }
  st.own.push_front(own);
  st.own.truncate(MAX_ITEMS);
}

fn own_history(st: &mut State) -> ClipboardHistory {
  for o in st.own.iter_mut() {
    if !o.thumb_done {
      o.thumb_done = true;
      if let Payload::Dib(d) = &o.payload {
        // 32-bit DIBs usually carry a meaningless (zero) alpha channel.
        o.item.image = dib_stream(d).and_then(|s| thumbnail(&s, BitmapAlphaMode::Ignore));
        if d.len() > MAX_DIB {
          o.payload = Payload::None;
        }
      }
    }
  }
  ClipboardHistory { enabled: true, items: st.own.iter().map(|o| o.item.clone()).collect() }
}

// ---- Windows clipboard history ----

fn convert(item: &ClipboardHistoryItem, id: String) -> ClipboardItem {
  let time = item.Timestamp().map(|t| crate::winrt::iso8601(t.UniversalTime)).unwrap_or_else(|_| now_iso());
  let mut out = ClipboardItem { id, kind: "other", text: None, image: None, time };
  let Ok(content) = item.Content() else { return out };
  let has = |f: windows::core::Result<windows::core::HSTRING>| f.and_then(|f| content.Contains(&f)).unwrap_or(false);
  if has(StandardDataFormats::Text())
    && let Some(t) = content.GetTextAsync().ok().and_then(|op| op.join().ok())
    && !t.is_empty()
  {
    out.kind = "text";
    out.text = Some(trim_text(&t.to_string()));
  } else if has(StandardDataFormats::Bitmap()) {
    out.kind = "image";
    out.image = content
      .GetBitmapAsync()
      .ok()
      .and_then(|op| op.join().ok())
      .and_then(|r| r.OpenReadAsync().ok()?.join().ok())
      .and_then(|s| windows_core::Interface::cast::<IRandomAccessStream>(&s).ok())
      .and_then(|s| thumbnail(&s, BitmapAlphaMode::Straight));
  } else if has(StandardDataFormats::StorageItems()) {
    out.text = Some("Arquivos".into());
  }
  out
}

enum Refused {
  /// AccessDenied: final, Choc's own history from now on.
  Denied,
  /// Any other failure: Choc's own history this time, Windows' again next time.
  Failed,
}

/// Reads Windows' history.
fn windows_history(st: &mut State) -> Result<ClipboardHistory, Refused> {
  let result = Clipboard::GetHistoryItemsAsync().and_then(|op| op.join()).map_err(|_| Refused::Failed)?;
  match result.Status().map_err(|_| Refused::Failed)? {
    ClipboardHistoryItemsResultStatus::Success => {}
    ClipboardHistoryItemsResultStatus::ClipboardHistoryDisabled => {
      st.history.clear();
      return Ok(ClipboardHistory { enabled: false, items: Vec::new() });
    }
    _ => return Err(Refused::Denied),
  }
  let mut fresh = HashMap::new();
  let mut items = Vec::new();
  for item in result.Items().map_err(|_| Refused::Failed)? {
    let Ok(id) = item.Id().map(|h| h.to_string()) else { continue };
    let converted = match st.history.remove(&id) {
      Some((_, c)) => c,
      None => convert(&item, id.clone()),
    };
    items.push(converted.clone());
    fresh.insert(id, (item, converted));
  }
  st.history = fresh;
  Ok(ClipboardHistory { enabled: true, items })
}

fn build(st: &mut State) -> ClipboardHistory {
  if st.mode != Mode::Own {
    match windows_history(st) {
      Ok(h) => {
        st.mode = Mode::Windows;
        return h;
      }
      Err(Refused::Denied) => {
        log::warn!("clipboard: Windows clipboard history refused, using Choc's own history");
        st.mode = Mode::Own;
      }
      // Keep recording Choc's own history meanwhile.
      Err(Refused::Failed) => st.mode = Mode::Unknown,
    }
  }
  own_history(st)
}

fn emit_if_shown(st: &mut State) {
  if crate::host::menu_shown(crate::host::Menu::Clipboard) {
    crate::events::emit(crate::Event::ClipboardChanged(build(st)));
  }
}

fn paste(st: &mut State, hwnd: HWND, id: &str) -> Result<(), String> {
  if st.mode == Mode::Windows {
    let (item, _) = st.history.get(id).ok_or("Item não encontrado")?;
    return match Clipboard::SetHistoryItemAsContent(item).map_err(|e| e.message())? {
      SetHistoryItemAsContentStatus::Success => Ok(()),
      _ => Err("Não foi possível colar este item".into()),
    };
  }
  let own = st.own.iter().find(|o| o.item.id == id).ok_or("Item não encontrado")?;
  write_clipboard(hwnd, &own.payload)
}

fn delete(st: &mut State, id: &str) -> Result<(), String> {
  if st.mode == Mode::Windows {
    let (item, _) = st.history.remove(id).ok_or("Item não encontrado")?;
    Clipboard::DeleteItemFromHistory(&item).map_err(|e| e.message())?;
  } else {
    st.own.retain(|o| o.item.id != id);
  }
  Ok(())
}

fn clear(st: &mut State) -> Result<(), String> {
  if st.mode == Mode::Windows {
    st.history.clear();
    Clipboard::ClearHistory().map_err(|e| e.message())?;
  } else {
    st.own.clear();
  }
  Ok(())
}

fn handle_requests(hwnd: HWND) {
  let requests = std::mem::take(&mut *QUEUE.lock().unwrap());
  STATE.with(|cell| {
    let mut st = cell.borrow_mut();
    for req in requests {
      match req {
        Request::Get(tx) => {
          let _ = tx.send(build(&mut st));
        }
        Request::Refresh => emit_if_shown(&mut st),
        Request::Paste(id, tx) => {
          let _ = tx.send(paste(&mut st, hwnd, &id));
        }
        Request::Delete(id, tx) => {
          let r = delete(&mut st, &id);
          let _ = tx.send(r);
          emit_if_shown(&mut st);
        }
        Request::Clear(tx) => {
          let r = clear(&mut st);
          let _ = tx.send(r);
          emit_if_shown(&mut st);
        }
      }
    }
  });
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
  unsafe {
    match msg {
      WM_CLIPBOARDUPDATE => {
        // Apps often write several formats in a row: wait for them to settle.
        SetTimer(Some(h), TIMER_CHANGED, 150, None);
        LRESULT(0)
      }
      WM_TIMER if wp.0 == TIMER_CHANGED => {
        let _ = KillTimer(Some(h), TIMER_CHANGED);
        STATE.with(|cell| {
          let mut st = cell.borrow_mut();
          // Choc keeps its own copy of what the user copies only while its clipboard history
          // (Win+V) is in use; otherwise nothing is recorded and what was kept is dropped.
          if !crate::settings::replace_clipboard() {
            st.own.clear();
          } else if st.mode != Mode::Windows {
            record_own(&mut st, h);
          }
          emit_if_shown(&mut st);
        });
        LRESULT(0)
      }
      WM_REQUEST => {
        handle_requests(h);
        LRESULT(0)
      }
      _ => DefWindowProcW(h, msg, wp, lp),
    }
  }
}

fn run() {
  crate::com_init(); // the WinRT Clipboard class is single-threaded
  unsafe {
    let instance = GetModuleHandleW(None).unwrap_or_default();
    let class = WNDCLASSW {
      lpfnWndProc: Some(wndproc),
      hInstance: instance.into(),
      lpszClassName: w!("ChocClipboard"),
      ..Default::default()
    };
    RegisterClassW(&class);
    let Ok(h) = CreateWindowExW(
      WINDOW_EX_STYLE(0),
      w!("ChocClipboard"),
      w!(""),
      WINDOW_STYLE(0),
      0,
      0,
      0,
      0,
      Some(HWND_MESSAGE),
      None,
      Some(instance.into()),
      None,
    ) else {
      log::error!("clipboard: CreateWindowEx failed");
      return;
    };
    if let Err(e) = AddClipboardFormatListener(h) {
      log::warn!("clipboard: AddClipboardFormatListener failed: {e}");
    }
    WINDOW.store(h.0 as isize, Ordering::SeqCst);
    // Requests queued before the window existed.
    handle_requests(h);
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
      DispatchMessageW(&msg);
    }
  }
}

/// Starts the clipboard thread. Call once in setup.
pub fn start() {
  std::thread::Builder::new().name("choc-clipboard".into()).spawn(run).ok();
}

fn send(req: Request) -> bool {
  let h = WINDOW.load(Ordering::SeqCst);
  if h == 0 {
    return false;
  }
  QUEUE.lock().unwrap().push(req);
  unsafe { PostMessageW(Some(HWND(h as *mut _)), WM_REQUEST, WPARAM(0), LPARAM(0)) }.is_ok()
}

/// Re-reads the history and pushes it to the clipboard window (called when it is shown).
pub fn refresh() {
  send(Request::Refresh);
}

fn call(make: impl FnOnce(Reply) -> Request) -> Result<(), String> {
  let (tx, rx) = channel();
  if !send(make(tx)) {
    return Err("Histórico da área de transferência indisponível".into());
  }
  rx.recv_timeout(Duration::from_secs(10)).map_err(|_| "A área de transferência não respondeu".to_string())?
}

/// What `get_clipboard_history` gives when the clipboard worker is not available.
pub fn empty_history() -> ClipboardHistory {
  ClipboardHistory { enabled: true, items: Vec::new() }
}

/// Blocking.
pub fn get_clipboard_history() -> ClipboardHistory {
  let empty = empty_history();
  let (tx, rx) = channel();
  if !send(Request::Get(tx)) {
    return empty;
  }
  rx.recv_timeout(Duration::from_secs(10)).ok().unwrap_or(empty)
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
  INPUT {
    r#type: INPUT_KEYBOARD,
    Anonymous: INPUT_0 {
      ki: KEYBDINPUT {
        wVk: vk,
        dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
        dwExtraInfo: crate::keyhook::INJECTED_MARKER,
        ..Default::default()
      },
    },
  }
}

/// Blocking, step 1 of a paste: puts the item on the system clipboard. The host then hides the
/// popup (so the previous window gets focus back) and calls `send_paste_keys`.
pub fn paste_clipboard_item(id: String) -> Result<(), String> {
  call(|tx| Request::Paste(id, tx))
}

/// Blocking, step 2 of a paste: Ctrl+V into whatever has the focus.
pub fn send_paste_keys() {
  std::thread::sleep(Duration::from_millis(60));
  let inputs = [key(VK_CONTROL, false), key(VK_V, false), key(VK_V, true), key(VK_CONTROL, true)];
  unsafe {
    SendInput(&inputs, size_of::<INPUT>() as i32);
  }
}

/// Blocking.
pub fn delete_clipboard_item(id: String) -> Result<(), String> {
  call(|tx| Request::Delete(id, tx))
}

/// Blocking.
pub fn clear_clipboard_history() -> Result<(), String> {
  call(Request::Clear)
}
