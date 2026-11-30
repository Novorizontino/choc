//! Now playing (GlobalSystemMediaTransportControls) and the default speaker volume (Core Audio).

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use windows::ApplicationModel::AppInfo;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
  GlobalSystemMediaTransportControlsSession as Session,
  GlobalSystemMediaTransportControlsSessionManager as SessionManager,
  GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Win32::Media::Audio::Endpoints::{
  IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
  AUDIO_VOLUME_NOTIFICATION_DATA, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::core::{GUID, HSTRING, Interface, implement};

use crate::winrt::{mta_async, mta_init, stream_data_url};

// --- Media -----------------------------------------------------------------------------------

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MediaInfo {
  pub title: String,
  pub artist: String,
  pub app: String,
  pub playing: bool,
  pub thumbnail: Option<String>,
}

enum Msg {
  Changed,
  Control(String),
}

static MEDIA: LazyLock<Mutex<Option<MediaInfo>>> = LazyLock::new(|| Mutex::new(None));
static MEDIA_TX: OnceLock<Sender<Msg>> = OnceLock::new();
static THUMBS: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn app_display_name(aumid: &str) -> String {
  if aumid.is_empty() {
    return String::new();
  }
  if let Ok(name) = AppInfo::GetFromAppUserModelId(&HSTRING::from(aumid))
    .and_then(|a| a.DisplayInfo())
    .and_then(|d| d.DisplayName())
  {
    let name = name.to_string();
    if !name.is_empty() {
      return name;
    }
  }
  // Win32 apps often report their exe name ("Spotify.exe") or a package-relative id.
  let base = aumid.split('!').next().unwrap_or(aumid);
  let base = base.rsplit(['\\', '/']).next().unwrap_or(base);
  let base = base.strip_suffix(".exe").or_else(|| base.strip_suffix(".EXE")).unwrap_or(base);
  let base = base.split('_').next().unwrap_or(base);
  base.rsplit('.').next().unwrap_or(base).to_string()
}

fn read_session(s: &Session) -> Option<MediaInfo> {
  let props = s.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
  let title = props.Title().map(|h| h.to_string()).unwrap_or_default();
  let artist = props.Artist().map(|h| h.to_string()).unwrap_or_default();
  if title.is_empty() && artist.is_empty() {
    return None;
  }
  let aumid = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
  let playing = s
    .GetPlaybackInfo()
    .and_then(|p| p.PlaybackStatus())
    .map(|st| st == PlaybackStatus::Playing)
    .unwrap_or(false);
  let key = format!("{aumid}\u{1}{title}\u{1}{artist}");
  let cached = THUMBS.lock().unwrap().get(&key).cloned();
  let thumbnail = match cached {
    Some(t) => t,
    None => {
      let t = props.Thumbnail().ok().and_then(|r| stream_data_url(&r));
      let mut thumbs = THUMBS.lock().unwrap();
      if thumbs.len() > 32 {
        thumbs.clear();
      }
      thumbs.insert(key, t.clone());
      t
    }
  };
  Some(MediaInfo { title, artist, app: app_display_name(&aumid), playing, thumbnail })
}

fn publish_media(info: Option<MediaInfo>) {
  let mut cur = MEDIA.lock().unwrap();
  if *cur != info {
    *cur = info.clone();
    drop(cur);
    crate::emit("media-changed", info);
  }
}

struct Subscription {
  session: Session,
  props_token: Option<i64>,
  playback_token: Option<i64>,
}

impl Subscription {
  fn remove(self) {
    if let Some(t) = self.props_token {
      let _ = self.session.RemoveMediaPropertiesChanged(t);
    }
    if let Some(t) = self.playback_token {
      let _ = self.session.RemovePlaybackInfoChanged(t);
    }
  }
}

fn subscribe(session: &Session, tx: &Sender<Msg>) -> Subscription {
  let t1 = tx.clone();
  let t2 = tx.clone();
  let props_token = session
    .MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
      let _ = t1.send(Msg::Changed);
      Ok(())
    }))
    .ok();
  let playback_token = session
    .PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
      let _ = t2.send(Msg::Changed);
      Ok(())
    }))
    .ok();
  Subscription { session: session.clone(), props_token, playback_token }
}

fn run_media(tx: Sender<Msg>, rx: Receiver<Msg>) {
  mta_init();
  let manager = match SessionManager::RequestAsync().and_then(|op| op.join()) {
    Ok(m) => m,
    Err(e) => {
      log::warn!("media session manager unavailable: {e}");
      return;
    }
  };
  let (t1, t2) = (tx.clone(), tx.clone());
  let _ = manager.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
    let _ = t1.send(Msg::Changed);
    Ok(())
  }));
  let _ = manager.SessionsChanged(&TypedEventHandler::new(move |_, _| {
    let _ = t2.send(Msg::Changed);
    Ok(())
  }));
  let mut sub: Option<Subscription> = None;
  loop {
    // Every wake-up (event, control, timeout) re-reads the current session.
    {
      let session = manager.GetCurrentSession().ok();
      let same = match (&sub, &session) {
        (Some(s), Some(cur)) => s.session.as_raw() == cur.as_raw(),
        (None, None) => true,
        _ => false,
      };
      if !same {
        if let Some(old) = sub.take() {
          old.remove();
        }
        sub = session.as_ref().map(|s| subscribe(s, &tx));
      }
      publish_media(session.as_ref().and_then(read_session));
    }
    // Events drive updates; the timeout is a safety net for apps that don't raise them.
    match rx.recv_timeout(Duration::from_secs(5)) {
      Ok(Msg::Control(action)) => {
        if let Ok(s) = manager.GetCurrentSession() {
          let op = match action.as_str() {
            "next" => s.TrySkipNextAsync(),
            "previous" => s.TrySkipPreviousAsync(),
            _ => s.TryTogglePlayPauseAsync(),
          };
          if let Err(e) = op.and_then(|op| op.join()) {
            log::warn!("media_control({action}) failed: {e}");
          }
        }
      }
      Ok(Msg::Changed) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
        // Debounce bursts (a track change raises several events).
        std::thread::sleep(Duration::from_millis(150));
        while let Ok(m) = rx.try_recv() {
          if let Msg::Control(a) = m {
            let _ = tx.send(Msg::Control(a));
            break;
          }
        }
      }
      Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
    }
  }
}

#[tauri::command]
pub fn get_media() -> Option<MediaInfo> {
  MEDIA.lock().unwrap().clone()
}

#[tauri::command]
pub fn media_control(action: String) -> Result<(), String> {
  if !matches!(action.as_str(), "playpause" | "next" | "previous") {
    return Err(format!("unknown media action: {action}"));
  }
  MEDIA_TX.get().ok_or("media worker not running")?.send(Msg::Control(action)).map_err(|e| e.to_string())
}

// --- Volume ----------------------------------------------------------------------------------

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct VolumeInfo {
  pub level: f32,
  pub muted: bool,
}

/// Event context Choc passes when it changes the volume itself.
const CHOC_CONTEXT: GUID = GUID::from_u128(0x6c686f63_766f_6c00_8000_000000000001);

fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
  unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

/// Default render endpoint's volume control and the device id. Must run on a COM thread.
fn endpoint() -> windows::core::Result<(IAudioEndpointVolume, String)> {
  unsafe {
    let device = enumerator()?.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let id = match device.GetId() {
      Ok(p) => {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
      }
      Err(_) => String::new(),
    };
    Ok((device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)?, id))
  }
}

fn read_volume(ep: &IAudioEndpointVolume) -> windows::core::Result<VolumeInfo> {
  unsafe { Ok(VolumeInfo { level: ep.GetMasterVolumeLevelScalar()?, muted: ep.GetMute()?.as_bool() }) }
}

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeCallback;

impl IAudioEndpointVolumeCallback_Impl for VolumeCallback_Impl {
  fn OnNotify(&self, pnotify: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
    if let Some(d) = unsafe { pnotify.as_ref() } {
      crate::emit("volume-changed", VolumeInfo { level: d.fMasterVolume, muted: d.bMuted.as_bool() });
    }
    Ok(())
  }
}

static VOLUME_WAKE: OnceLock<Sender<()>> = OnceLock::new();

/// Makes the volume watcher re-check the default speaker now (called when it changes).
pub fn wake_volume() {
  if let Some(tx) = VOLUME_WAKE.get() {
    let _ = tx.send(());
  }
}

/// Keeps a volume callback on the current default speaker; re-attaches when it changes.
fn run_volume() {
  mta_init();
  let (wake_tx, wake_rx) = channel::<()>();
  let _ = VOLUME_WAKE.set(wake_tx);
  let callback: IAudioEndpointVolumeCallback = VolumeCallback.into();
  let mut current: Option<(IAudioEndpointVolume, String)> = None;
  loop {
    let default_id = unsafe {
      enumerator()
        .and_then(|e| e.GetDefaultAudioEndpoint(eRender, eConsole))
        .and_then(|d| d.GetId())
        .map(|p| {
          let s = p.to_string().unwrap_or_default();
          CoTaskMemFree(Some(p.0 as *const _));
          s
        })
        .unwrap_or_default()
    };
    if current.as_ref().map(|c| c.1.as_str()) != Some(default_id.as_str()) {
      if let Some((ep, _)) = current.take() {
        let _ = unsafe { ep.UnregisterControlChangeNotify(&callback) };
      }
      if let Ok((ep, id)) = endpoint() {
        if let Err(e) = unsafe { ep.RegisterControlChangeNotify(&callback) } {
          log::warn!("RegisterControlChangeNotify failed: {e}");
        }
        if let Ok(v) = read_volume(&ep) {
          crate::emit("volume-changed", v);
        }
        current = Some((ep, id));
      }
    }
    // Woken by the audio device watcher on a default change; the poll is a safety net.
    if let Ok(()) = wake_rx.recv_timeout(Duration::from_secs(2)) {
      std::thread::sleep(Duration::from_millis(100));
      while wake_rx.try_recv().is_ok() {}
    }
  }
}

#[tauri::command]
pub async fn get_volume() -> VolumeInfo {
  mta_async(|| endpoint().and_then(|(ep, _)| read_volume(&ep)))
    .await
    .and_then(|r| r.map_err(|e| log::warn!("get_volume failed: {e}")).ok())
    .unwrap_or_default()
}

#[tauri::command]
pub async fn set_volume(level: f32) -> Result<(), String> {
  let level = if level.is_finite() { level.clamp(0.0, 1.0) } else { return Err("invalid level".into()) };
  mta_async(move || {
    let (ep, _) = endpoint()?;
    unsafe { ep.SetMasterVolumeLevelScalar(level, &CHOC_CONTEXT) }
  })
  .await
  .unwrap_or_else(|| Err(windows::core::Error::empty()))
  .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn set_muted(muted: bool) -> Result<(), String> {
  mta_async(move || {
    let (ep, _) = endpoint()?;
    unsafe { ep.SetMute(muted, &CHOC_CONTEXT) }
  })
  .await
  .unwrap_or_else(|| Err(windows::core::Error::empty()))
  .map_err(|e| e.to_string())
}

/// Starts the media and volume watcher threads.
pub fn start() {
  let (tx, rx) = channel();
  if MEDIA_TX.set(tx.clone()).is_ok() {
    std::thread::Builder::new().name("choc-media".into()).spawn(move || run_media(tx, rx)).ok();
  }
  std::thread::Builder::new().name("choc-volume".into()).spawn(run_volume).ok();
}
