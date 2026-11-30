//! Self-update from the public releases repo (Fooyer/choc-releases, see tauri.conf.json
//! plugins.updater). Updates are signed with the key in ~/.tauri/choc.key (scripts/release.ps1).
//!
//! On Windows installing launches the NSIS installer and exits the process at once, without the
//! normal exit path, so the shell state Choc changed (hidden taskbar, AppBar strips, tray host)
//! is restored right before the installer starts.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tauri_plugin_updater::{Update, UpdaterExt};

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
  pub version: String,
  pub current_version: String,
  pub notes: Option<String>,
  pub date: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Progress {
  downloaded: u64,
  total: Option<u64>,
}

/// The update found by the last check, kept for install_update.
static PENDING: Mutex<Option<Update>> = Mutex::new(None);

/// Checks the releases repo. None when Choc is up to date.
#[tauri::command]
pub async fn check_update(app: AppHandle) -> Result<Option<UpdateInfo>, String> {
  let update = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
  let info = update.as_ref().map(|u| UpdateInfo {
    version: u.version.clone(),
    current_version: u.current_version.clone(),
    notes: u.body.clone(),
    date: u.date.map(|d| d.to_string()),
  });
  *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = update;
  Ok(info)
}

/// Downloads and installs the update found by check_update; Choc closes and the installer
/// reopens it. Emits `update-progress` while downloading.
#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
  let update = PENDING
    .lock()
    .unwrap_or_else(|e| e.into_inner())
    .take()
    .ok_or("Nenhuma atualização encontrada; procure de novo.")?;
  let downloaded = AtomicU64::new(0);
  let bytes = update
    .download(
      |chunk, total| {
        let d = downloaded.fetch_add(chunk as u64, Ordering::Relaxed) + chunk as u64;
        let _ = app.emit("update-progress", Progress { downloaded: d, total });
      },
      || {},
    )
    .await
    .map_err(|e| e.to_string())?;
  // The installer kills this process: give the shell back first.
  crate::cleanup();
  update.install(bytes).map_err(|e| e.to_string())?;
  app.exit(0);
  Ok(())
}

/// Silent check shortly after start: tells the UI (settings shows it) when a new version exists.
pub fn check_on_start(app: &AppHandle) {
  let app = app.clone();
  tauri::async_runtime::spawn(async move {
    tokio_sleep(15).await;
    match check_update(app.clone()).await {
      Ok(Some(info)) => {
        let _ = app.emit("update-available", info);
      }
      Ok(None) => {}
      Err(e) => log::warn!("update check failed: {e}"),
    }
  });
}

async fn tokio_sleep(secs: u64) {
  let _ = tauri::async_runtime::spawn_blocking(move || std::thread::sleep(std::time::Duration::from_secs(secs))).await;
}
