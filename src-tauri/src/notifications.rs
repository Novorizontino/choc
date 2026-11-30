//! Real Windows notifications through `UserNotificationListener`.
//!
//! The listener needs package identity: Choc gets it from a sparse package (see
//! `src-tauri/packaging`) whose identity is also embedded in choc.exe's manifest. Without it,
//! every call reports 'unavailable' and returns empty lists.

use std::collections::HashMap;
use std::sync::mpsc::{Sender, channel};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use windows::Foundation::{Size, TypedEventHandler};
use windows::Storage::Streams::IRandomAccessStreamReference;
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};
use windows::Win32::Foundation::APPMODEL_ERROR_NO_PACKAGE;
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
use windows::core::Interface;

use crate::winrt::{iso8601, mta_async, mta_init, stream_data_url};

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
  pub id: u32,
  pub app_name: String,
  pub app_icon: Option<String>,
  pub title: String,
  pub body: String,
  pub time: String,
}

static LOGOS: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static LAST: LazyLock<Mutex<Option<Vec<Notification>>>> = LazyLock::new(|| Mutex::new(None));
static WAKE: OnceLock<Sender<()>> = OnceLock::new();

/// True when the process runs with package identity (the sparse package is registered).
pub fn has_identity() -> bool {
  static IDENTITY: OnceLock<bool> = OnceLock::new();
  *IDENTITY.get_or_init(|| {
    let mut len = 0u32;
    let err = unsafe { GetCurrentPackageFullName(&mut len, None) };
    err != APPMODEL_ERROR_NO_PACKAGE
  })
}

fn access_str(s: UserNotificationListenerAccessStatus) -> &'static str {
  match s {
    UserNotificationListenerAccessStatus::Allowed => "allowed",
    UserNotificationListenerAccessStatus::Denied => "denied",
    _ => "unspecified",
  }
}

/// Must run on an MTA thread.
fn access_status() -> &'static str {
  if !has_identity() {
    return "unavailable";
  }
  match UserNotificationListener::Current().and_then(|l| l.GetAccessStatus()) {
    Ok(s) => access_str(s),
    Err(e) => {
      log::warn!("UserNotificationListener access status failed: {e}");
      "unavailable"
    }
  }
}

fn app_logo(n: &UserNotification, key: &str) -> Option<String> {
  if let Some(hit) = LOGOS.lock().unwrap().get(key) {
    return hit.clone();
  }
  let logo = n
    .AppInfo()
    .and_then(|a| a.DisplayInfo())
    .and_then(|d| d.GetLogo(Size { Width: 64.0, Height: 64.0 }))
    .and_then(|r| r.cast::<IRandomAccessStreamReference>())
    .ok()
    .and_then(|r| stream_data_url(&r));
  LOGOS.lock().unwrap().insert(key.to_string(), logo.clone());
  logo
}

fn map(n: &UserNotification) -> Option<Notification> {
  let id = n.Id().ok()?;
  let info = n.AppInfo().ok();
  let app_name = info
    .as_ref()
    .and_then(|a| a.DisplayInfo().ok())
    .and_then(|d| d.DisplayName().ok())
    .map(|h| h.to_string())
    .unwrap_or_default();
  let key = info
    .as_ref()
    .and_then(|a| a.AppUserModelId().ok())
    .map(|h| h.to_string())
    .unwrap_or_else(|| app_name.clone());
  let texts: Vec<String> = KnownNotificationBindings::ToastGeneric()
    .and_then(|name| n.Notification()?.Visual()?.GetBinding(&name))
    .and_then(|b| b.GetTextElements())
    .map(|els| els.into_iter().filter_map(|t| t.Text().ok().map(|h| h.to_string())).collect())
    .unwrap_or_default();
  let title = texts.first().cloned().unwrap_or_default();
  let body = texts.iter().skip(1).filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join("\n");
  let ticks = n.CreationTime().map(|t| t.UniversalTime).unwrap_or(0);
  Some(Notification { id, app_icon: app_logo(n, &key), app_name, title, body, time: iso8601(ticks) })
}

/// Current toasts, newest first. Must run on an MTA thread.
fn fetch() -> windows::core::Result<Vec<Notification>> {
  let listener = UserNotificationListener::Current()?;
  if listener.GetAccessStatus()? != UserNotificationListenerAccessStatus::Allowed {
    return Ok(Vec::new());
  }
  let list = listener.GetNotificationsAsync(NotificationKinds::Toast)?.join()?;
  let mut out: Vec<(i64, Notification)> = list
    .into_iter()
    .filter_map(|n| {
      let ticks = n.CreationTime().map(|t| t.UniversalTime).unwrap_or(0);
      map(&n).map(|m| (ticks, m))
    })
    .collect();
  out.sort_by_key(|a| std::cmp::Reverse(a.0));
  Ok(out.into_iter().map(|(_, n)| n).collect())
}

/// Stores the snapshot and emits notifications-changed if it differs from the previous one.
fn publish(list: Vec<Notification>) {
  let mut last = LAST.lock().unwrap();
  if last.as_ref() != Some(&list) {
    *last = Some(list.clone());
    drop(last);
    crate::emit("notifications-changed", list);
  }
}

/// Asks the watcher to re-read the notifications now.
pub fn refresh_soon() {
  if let Some(tx) = WAKE.get() {
    let _ = tx.send(());
  }
}

/// Background watcher: NotificationChanged when Windows delivers it to us, polling otherwise.
pub fn start() {
  if !has_identity() {
    log::info!("no package identity: Windows notifications unavailable");
    return;
  }
  let (tx, rx) = channel::<()>();
  if WAKE.set(tx.clone()).is_err() {
    return;
  }
  std::thread::Builder::new()
    .name("choc-notifications".into())
    .spawn(move || {
      mta_init();
      let mut subscribed = false;
      let mut tried = false;
      loop {
        let interval = if subscribed { Duration::from_secs(10) } else { Duration::from_secs(2) };
        if access_status() == "allowed" {
          if !tried && let Ok(listener) = UserNotificationListener::Current() {
            let wake = tx.clone();
            let handler = TypedEventHandler::new(move |_, _| {
              let _ = wake.send(());
              Ok(())
            });
            tried = true;
            match listener.NotificationChanged(&handler) {
              Ok(_) => subscribed = true,
              Err(e) => log::info!("NotificationChanged unavailable ({e}); polling every 2 s"),
            }
          }
          match fetch() {
            Ok(list) => publish(list),
            Err(e) => log::warn!("GetNotificationsAsync failed: {e}"),
          }
        }
        // Wait for the next tick or a wake-up, then coalesce bursts.
        if rx.recv_timeout(interval).is_ok() {
          std::thread::sleep(Duration::from_millis(150));
          while rx.try_recv().is_ok() {}
        }
      }
    })
    .ok();
}

#[tauri::command]
pub async fn get_notification_access() -> String {
  mta_async(|| access_status().to_string()).await.unwrap_or_else(|| "unavailable".into())
}

#[tauri::command]
pub async fn request_notification_access(app: tauri::AppHandle) -> String {
  if !has_identity() {
    return "unavailable".into();
  }
  let (tx, rx) = channel::<windows::core::Result<UserNotificationListenerAccessStatus>>();
  // The consent prompt needs a UI thread: start the request on the main thread and wait here.
  let started = app.run_on_main_thread(move || {
    let op = match UserNotificationListener::Current().and_then(|l| l.RequestAccessAsync()) {
      Ok(op) => op,
      Err(e) => {
        let _ = tx.send(Err(e));
        return;
      }
    };
    let tx2 = tx.clone();
    if let Err(e) = op.when(move |r| {
      let _ = tx2.send(r);
    }) {
      let _ = tx.send(Err(e));
    }
  });
  if started.is_err() {
    return "unavailable".into();
  }
  let result = tauri::async_runtime::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(300)))
    .await
    .ok()
    .and_then(|r| r.ok());
  let status = match result {
    Some(Ok(s)) => access_str(s).to_string(),
    Some(Err(e)) => {
      log::warn!("RequestAccessAsync failed: {e}");
      "unavailable".into()
    }
    None => "unspecified".into(),
  };
  refresh_soon();
  status
}

#[tauri::command]
pub async fn get_notifications() -> Vec<Notification> {
  if !has_identity() {
    return Vec::new();
  }
  let list = mta_async(|| fetch().unwrap_or_else(|e| {
    log::warn!("GetNotificationsAsync failed: {e}");
    Vec::new()
  }))
  .await
  .unwrap_or_default();
  *LAST.lock().unwrap() = Some(list.clone());
  list
}

#[tauri::command]
pub async fn dismiss_notification(id: u32) -> Result<(), String> {
  if !has_identity() {
    return Ok(());
  }
  let r = mta_async(move || UserNotificationListener::Current().and_then(|l| l.RemoveNotification(id)).map_err(|e| e.to_string()))
    .await
    .unwrap_or_else(|| Err("worker thread panicked".into()));
  refresh_soon();
  r
}

#[tauri::command]
pub async fn clear_notifications() -> Result<(), String> {
  if !has_identity() {
    return Ok(());
  }
  let r = mta_async(|| UserNotificationListener::Current().and_then(|l| l.ClearNotifications()).map_err(|e| e.to_string()))
    .await
    .unwrap_or_else(|| Err("worker thread panicked".into()));
  refresh_soon();
  r
}
