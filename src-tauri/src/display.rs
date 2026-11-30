//! Win+P display modes: reads and switches the Windows display topology (PC screen only,
//! duplicate, extend, second screen only), the same database the system Win+P panel uses.

use std::collections::HashSet;

use windows::Win32::Devices::Display::{
  DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_TOPOLOGY_CLONE, DISPLAYCONFIG_TOPOLOGY_EXTEND,
  DISPLAYCONFIG_TOPOLOGY_EXTERNAL, DISPLAYCONFIG_TOPOLOGY_ID, DISPLAYCONFIG_TOPOLOGY_INTERNAL, GetDisplayConfigBufferSizes,
  QDC_ALL_PATHS, QDC_DATABASE_CURRENT, QDC_ONLY_ACTIVE_PATHS, QUERY_DISPLAY_CONFIG_FLAGS, QueryDisplayConfig, SDC_APPLY,
  SDC_TOPOLOGY_CLONE, SDC_TOPOLOGY_EXTEND, SDC_TOPOLOGY_EXTERNAL, SDC_TOPOLOGY_INTERNAL, SetDisplayConfig,
};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS};

/// Paths of a QueryDisplayConfig call, plus the topology when asked for the database.
fn query(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, DISPLAYCONFIG_TOPOLOGY_ID)> {
  // The configuration can change between the two calls: retry a few times.
  for _ in 0..3 {
    let (mut np, mut nm) = (0u32, 0u32);
    if unsafe { GetDisplayConfigBufferSizes(flags, &mut np, &mut nm) } != ERROR_SUCCESS {
      return None;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
    let mut topology = DISPLAYCONFIG_TOPOLOGY_ID::default();
    let topo_ptr = (flags == QDC_DATABASE_CURRENT).then_some(&mut topology as *mut _);
    let r = unsafe { QueryDisplayConfig(flags, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), topo_ptr) };
    if r == ERROR_SUCCESS {
      paths.truncate(np as usize);
      return Some((paths, topology));
    }
    if r.0 != 122 {
      // Anything but ERROR_INSUFFICIENT_BUFFER is final.
      return None;
    }
  }
  None
}

fn mode_name(t: DISPLAYCONFIG_TOPOLOGY_ID) -> Option<&'static str> {
  match t {
    DISPLAYCONFIG_TOPOLOGY_INTERNAL => Some("internal"),
    DISPLAYCONFIG_TOPOLOGY_CLONE => Some("clone"),
    DISPLAYCONFIG_TOPOLOGY_EXTEND => Some("extend"),
    DISPLAYCONFIG_TOPOLOGY_EXTERNAL => Some("external"),
    _ => None,
  }
}

pub fn current_mode() -> &'static str {
  if let Some(name) = query(QDC_DATABASE_CURRENT).and_then(|(_, t)| mode_name(t)) {
    return name;
  }
  // No topology in the database (rare): guess from the active paths.
  let active = query(QDC_ONLY_ACTIVE_PATHS).map(|(p, _)| p.len()).unwrap_or(1);
  if active > 1 { "extend" } else { "internal" }
}

/// Connected displays, active or not (a display switched off by "PC screen only" still counts).
pub fn display_count() -> u32 {
  let connected = query(QDC_ALL_PATHS)
    .map(|(paths, _)| {
      paths
        .iter()
        .filter(|p| p.targetInfo.targetAvailable.as_bool())
        .map(|p| (p.targetInfo.adapterId.LowPart, p.targetInfo.adapterId.HighPart, p.targetInfo.id))
        .collect::<HashSet<_>>()
        .len() as u32
    })
    .unwrap_or(0);
  let monitors = unsafe { GetSystemMetrics(SM_CMONITORS) }.max(1) as u32;
  connected.max(monitors)
}

pub fn set_mode(mode: &str) -> Result<(), String> {
  let flag = match mode {
    "internal" => SDC_TOPOLOGY_INTERNAL,
    "clone" => SDC_TOPOLOGY_CLONE,
    "extend" => SDC_TOPOLOGY_EXTEND,
    "external" => SDC_TOPOLOGY_EXTERNAL,
    _ => return Err("modo de exibição inválido".into()),
  };
  let r = unsafe { SetDisplayConfig(None, None, SDC_APPLY | flag) };
  if r != 0 {
    return Err(format!("Não foi possível mudar o modo de exibição (erro {r})"));
  }
  // The AppBar re-docks on WM_DISPLAYCHANGE; ask again once the new layout has settled, in case
  // the bar's monitor changed without a message reaching it.
  std::thread::spawn(|| {
    std::thread::sleep(std::time::Duration::from_millis(1500));
    crate::appbar::request_redock();
    crate::appbar::request_sync();
  });
  Ok(())
}

#[tauri::command]
pub fn get_display_mode() -> &'static str {
  current_mode()
}

#[tauri::command]
pub async fn set_display_mode(mode: String) -> Result<(), String> {
  // SetDisplayConfig blocks while the displays switch (up to a few seconds).
  tauri::async_runtime::spawn_blocking(move || set_mode(&mode)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn get_display_count() -> u32 {
  display_count()
}
