//! Network status (Wi-Fi via the WLAN API, Ethernet via GetAdaptersAddresses, internet reachability
//! via the Network List Manager), Wi-Fi scanning and connecting.
//!
//! One WLAN client handle stays open for notifications. Its callback (a WLAN service thread)
//! only copies the event, fans it out to whoever is waiting (scan, connect) and nudges the
//! status worker, which recomputes the status (debounced) and emits `network-changed`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::IpHelper::{
  GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
  GET_ADAPTERS_ADDRESSES_FLAGS, GetAdaptersAddresses, IF_TYPE_ETHERNET_CSMACD, IP_ADAPTER_ADDRESSES_LH,
  MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, NotifyIpInterfaceChange,
};
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Win32::Networking::NetworkListManager::{
  INetworkListManager, NLM_CONNECTIVITY_IPV4_INTERNET, NLM_CONNECTIVITY_IPV6_INTERNET, NetworkListManager,
};
use windows::Win32::Networking::WinSock::ADDRESS_FAMILY;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::{GUID, PCWSTR};

use crate::winrt::{mta, mta_init};
use crate::{from_wide, wide};

#[derive(Serialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct NetworkStatus {
  pub kind: &'static str,
  pub ssid: Option<String>,
  pub signal: u32,
  pub wifi_available: bool,
  pub wifi_enabled: bool,
  pub internet: bool,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WifiNetwork {
  pub ssid: String,
  pub signal: u32,
  pub secured: bool,
  pub connected: bool,
  pub known: bool,
}

static STATUS: LazyLock<Mutex<Option<NetworkStatus>>> = LazyLock::new(|| Mutex::new(None));
static DIRTY: OnceLock<Sender<()>> = OnceLock::new();

/// Asks the status worker to recompute soon (debounced). Callable from any thread.
pub fn refresh_soon() {
  if let Some(tx) = DIRTY.get() {
    let _ = tx.send(());
  }
}

// --- WLAN plumbing ---------------------------------------------------------------------------

const ACM: u32 = WLAN_NOTIFICATION_SOURCE_ACM.0;
const MSM: u32 = WLAN_NOTIFICATION_SOURCE_MSM.0;
const ACM_SCAN_COMPLETE: u32 = wlan_notification_acm_scan_complete.0 as u32;
const ACM_SCAN_FAIL: u32 = wlan_notification_acm_scan_fail.0 as u32;
const ACM_SCAN_LIST_REFRESH: u32 = wlan_notification_acm_scan_list_refresh.0 as u32;
const ACM_CONNECTION_COMPLETE: u32 = wlan_notification_acm_connection_complete.0 as u32;
const ACM_CONNECTION_ATTEMPT_FAIL: u32 = wlan_notification_acm_connection_attempt_fail.0 as u32;

/// An open WLAN client handle.
struct Wlan(HANDLE);

impl Wlan {
  fn open() -> Result<Self, u32> {
    let mut version = 0u32;
    let mut h = HANDLE::default();
    match unsafe { WlanOpenHandle(2, None, &mut version, &mut h) } {
      0 => Ok(Wlan(h)),
      e => Err(e),
    }
  }

  fn interfaces(&self) -> Vec<(GUID, WLAN_INTERFACE_STATE)> {
    let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    unsafe {
      if WlanEnumInterfaces(self.0, None, &mut list) != 0 || list.is_null() {
        return Vec::new();
      }
      let n = (*list).dwNumberOfItems as usize;
      let items = std::slice::from_raw_parts((*list).InterfaceInfo.as_ptr(), n);
      let out = items.iter().map(|i| (i.InterfaceGuid, i.isState)).collect();
      WlanFreeMemory(list as *const _);
      out
    }
  }

  /// Raw WlanQueryInterface; the caller frees nothing, `f` sees the data.
  fn query<T, R>(&self, iface: &GUID, opcode: WLAN_INTF_OPCODE, f: impl FnOnce(&T) -> R) -> Option<R> {
    let mut size = 0u32;
    let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
    unsafe {
      if WlanQueryInterface(self.0, iface, opcode, None, &mut size, &mut data, None) != 0 || data.is_null() {
        return None;
      }
      let r = if size as usize >= size_of::<T>() { Some(f(&*(data as *const T))) } else { None };
      WlanFreeMemory(data);
      r
    }
  }

  fn available(&self, iface: &GUID) -> Vec<Available> {
    let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
    unsafe {
      if WlanGetAvailableNetworkList(self.0, iface, 0, None, &mut list) != 0 || list.is_null() {
        return Vec::new();
      }
      let n = (*list).dwNumberOfItems as usize;
      let items = std::slice::from_raw_parts((*list).Network.as_ptr(), n);
      let out = items
        .iter()
        .filter(|a| a.dot11BssType == dot11_BSS_type_infrastructure)
        .filter_map(|a| {
          let ssid = ssid_string(&a.dot11Ssid);
          if ssid.is_empty() {
            return None;
          }
          Some(Available {
            ssid,
            signal: a.wlanSignalQuality.min(100),
            secured: a.bSecurityEnabled.as_bool(),
            connected: a.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0,
            known: a.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0,
            profile: from_wide(&a.strProfileName),
            auth: a.dot11DefaultAuthAlgorithm.0,
            cipher: a.dot11DefaultCipherAlgorithm.0,
            iface: *iface,
          })
        })
        .collect();
      WlanFreeMemory(list as *const _);
      out
    }
  }

  fn profile_names(&self, iface: &GUID) -> Vec<String> {
    let mut list: *mut WLAN_PROFILE_INFO_LIST = std::ptr::null_mut();
    unsafe {
      if WlanGetProfileList(self.0, iface, None, &mut list) != 0 || list.is_null() {
        return Vec::new();
      }
      let n = (*list).dwNumberOfItems as usize;
      let items = std::slice::from_raw_parts((*list).ProfileInfo.as_ptr(), n);
      let out = items.iter().map(|p| from_wide(&p.strProfileName)).collect();
      WlanFreeMemory(list as *const _);
      out
    }
  }
}

impl Drop for Wlan {
  fn drop(&mut self) {
    unsafe {
      WlanCloseHandle(self.0, None);
    }
  }
}

fn ssid_string(s: &DOT11_SSID) -> String {
  let len = (s.uSSIDLength as usize).min(32);
  String::from_utf8_lossy(&s.ucSSID[..len]).into_owned()
}

#[derive(Clone, Debug)]
struct Available {
  ssid: String,
  signal: u32,
  secured: bool,
  connected: bool,
  known: bool,
  profile: String,
  auth: i32,
  cipher: i32,
  iface: GUID,
}

#[derive(Clone, Debug)]
struct WlanEvent {
  source: u32,
  code: u32,
  iface: GUID,
  reason: u32,
  profile: String,
}

static WAITERS: LazyLock<Mutex<Vec<Sender<WlanEvent>>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static NOTIFY_OK: AtomicBool = AtomicBool::new(false);

/// Receives every WLAN notification until dropped.
fn waiter() -> Receiver<WlanEvent> {
  let (tx, rx) = channel();
  WAITERS.lock().unwrap().push(tx);
  rx
}

unsafe extern "system" fn wlan_callback(data: *mut L2_NOTIFICATION_DATA, _ctx: *mut core::ffi::c_void) {
  let Some(d) = (unsafe { data.as_ref() }) else { return };
  let (source, code) = (d.NotificationSource.0, d.NotificationCode);
  let mut ev = WlanEvent { source, code, iface: d.InterfaceGuid, reason: 0, profile: String::new() };
  if source == ACM && !d.pData.is_null() {
    if code == ACM_CONNECTION_COMPLETE || code == ACM_CONNECTION_ATTEMPT_FAIL {
      if d.dwDataSize as usize >= std::mem::offset_of!(WLAN_CONNECTION_NOTIFICATION_DATA, strProfileXml) {
        let c = unsafe { &*(d.pData as *const WLAN_CONNECTION_NOTIFICATION_DATA) };
        ev.reason = c.wlanReasonCode;
        ev.profile = from_wide(&c.strProfileName);
      }
    } else if code == ACM_SCAN_FAIL && d.dwDataSize as usize >= size_of::<u32>() {
      ev.reason = unsafe { *(d.pData as *const u32) };
    }
  }
  let scan_only = source == ACM && matches!(code, ACM_SCAN_COMPLETE | ACM_SCAN_FAIL | ACM_SCAN_LIST_REFRESH);
  WAITERS.lock().unwrap().retain(|tx| tx.send(ev.clone()).is_ok());
  if !scan_only {
    refresh_soon();
  }
}

unsafe extern "system" fn ip_callback(
  _ctx: *const core::ffi::c_void,
  _row: *const MIB_IPINTERFACE_ROW,
  _kind: MIB_NOTIFICATION_TYPE,
) {
  refresh_soon();
}

// --- Status ----------------------------------------------------------------------------------

#[derive(Default)]
struct WifiInfo {
  available: bool,
  enabled: bool,
  /// An interface is connected, even when the SSID is hidden from Choc (see wifi_info).
  connected: bool,
  ssid: Option<String>,
  signal: u32,
}

/// RSSI (dBm) to the 0-100 quality WLAN reports: -100 dBm or less is 0, -50 or more is 100.
fn rssi_quality(rssi: i32) -> u32 {
  ((rssi.clamp(-100, -50) + 100) * 2) as u32
}

fn wifi_info() -> WifiInfo {
  let mut info = WifiInfo::default();
  let Ok(h) = Wlan::open() else { return info };
  for (iface, state) in h.interfaces() {
    info.available = true;
    let on = h
      .query(&iface, wlan_intf_opcode_radio_state, |r: &WLAN_RADIO_STATE| {
        let n = (r.dwNumberOfPhys as usize).min(64);
        r.PhyRadioState[..n].iter().any(|p| {
          p.dot11SoftwareRadioState == dot11_radio_state_on && p.dot11HardwareRadioState == dot11_radio_state_on
        })
      })
      .unwrap_or(true);
    info.enabled |= on;
    if state == wlan_interface_state_connected && !info.connected {
      // Windows 11 hides the current connection (SSID, signal) from apps without location
      // access, and with package identity that is Choc.Bar's own location permission. The
      // interface state is not hidden: still connected, only without a name.
      info.connected = true;
      info.signal = h.query(&iface, wlan_intf_opcode_rssi, |r: &i32| rssi_quality(*r)).unwrap_or(60);
    }
    if state == wlan_interface_state_connected
      && info.ssid.is_none()
      && let Some((ssid, signal)) =
        h.query(&iface, wlan_intf_opcode_current_connection, |c: &WLAN_CONNECTION_ATTRIBUTES| {
          let a = &c.wlanAssociationAttributes;
          (ssid_string(&a.dot11Ssid), a.wlanSignalQuality.min(100))
        })
      && !ssid.is_empty()
    {
      info.ssid = Some(ssid);
      info.signal = signal;
    }
  }
  info
}

/// An up Ethernet adapter with a default gateway.
fn ethernet_up() -> bool {
  let flags = GET_ADAPTERS_ADDRESSES_FLAGS(
    GAA_FLAG_INCLUDE_GATEWAYS.0 | GAA_FLAG_SKIP_ANYCAST.0 | GAA_FLAG_SKIP_MULTICAST.0 | GAA_FLAG_SKIP_DNS_SERVER.0,
  );
  let mut size: u32 = 16 * 1024;
  for _ in 0..4 {
    // u64 elements keep the buffer 8-byte aligned.
    let mut buf = vec![0u64; size as usize / 8 + 1];
    let head = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
    let r = unsafe { GetAdaptersAddresses(0, flags, None, Some(head), &mut size) };
    if r == 111 {
      continue; // ERROR_BUFFER_OVERFLOW: size now holds what is needed
    }
    if r != 0 {
      return false;
    }
    let mut p = head as *const IP_ADAPTER_ADDRESSES_LH;
    while let Some(a) = unsafe { p.as_ref() } {
      if a.IfType == IF_TYPE_ETHERNET_CSMACD && a.OperStatus.0 == 1 && !a.FirstGatewayAddress.is_null() {
        return true;
      }
      p = a.Next;
    }
    return false;
  }
  false
}

/// Internet reachability from the Network List Manager. Needs COM on the calling thread.
fn internet() -> bool {
  unsafe {
    CoCreateInstance::<_, INetworkListManager>(&NetworkListManager, None, CLSCTX_ALL)
      .and_then(|nlm| nlm.GetConnectivity())
      .map(|c| c.0 & (NLM_CONNECTIVITY_IPV4_INTERNET.0 | NLM_CONNECTIVITY_IPV6_INTERNET.0) != 0)
      .unwrap_or(false)
  }
}

fn compute() -> NetworkStatus {
  let wifi = wifi_info();
  let kind = if wifi.connected {
    "wifi"
  } else if ethernet_up() {
    "ethernet"
  } else {
    "none"
  };
  NetworkStatus {
    kind,
    signal: if wifi.connected { wifi.signal } else { 0 },
    ssid: wifi.ssid,
    wifi_available: wifi.available,
    wifi_enabled: wifi.available && wifi.enabled,
    internet: kind != "none" && internet(),
  }
}

fn publish(s: NetworkStatus) {
  let mut cur = STATUS.lock().unwrap();
  if cur.as_ref() != Some(&s) {
    *cur = Some(s.clone());
    drop(cur);
    crate::events::emit(crate::Event::NetworkChanged(s));
  }
}

fn run(rx: Receiver<()>) {
  mta_init();
  // The notification handle lives as long as the process.
  match Wlan::open() {
    Ok(h) => {
      let r = unsafe {
        WlanRegisterNotification(h.0, WLAN_NOTIFICATION_SOURCES(ACM | MSM), true, Some(wlan_callback), None, None, None)
      };
      if r == 0 {
        NOTIFY_OK.store(true, Ordering::SeqCst);
        std::mem::forget(h);
      } else {
        log::warn!("WlanRegisterNotification failed: {r}");
      }
    }
    Err(e) => log::info!("WLAN service unavailable ({e}); Wi-Fi disabled"),
  }
  let mut ip_handle = HANDLE::default();
  let r = unsafe { NotifyIpInterfaceChange(ADDRESS_FAMILY(0), Some(ip_callback), None, false, &mut ip_handle) };
  if r.is_err() {
    log::warn!("NotifyIpInterfaceChange failed: {r:?}");
  }
  loop {
    publish(compute());
    // Notifications drive updates; the timeout catches internet reachability changes, which
    // NLM detects some seconds after the interface comes up.
    match rx.recv_timeout(Duration::from_secs(10)) {
      Ok(()) => {
        std::thread::sleep(Duration::from_millis(500));
        while rx.try_recv().is_ok() {}
      }
      Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
      Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
    }
  }
}

pub fn start() {
  let (tx, rx) = channel();
  if DIRTY.set(tx).is_ok() {
    std::thread::Builder::new().name("choc-network".into()).spawn(move || run(rx)).ok();
  }
}

// --- Scan ------------------------------------------------------------------------------------

fn scan_blocking() -> Vec<WifiNetwork> {
  let Ok(h) = Wlan::open() else { return Vec::new() };
  let ifaces: Vec<GUID> = h.interfaces().into_iter().map(|(g, _)| g).collect();
  if ifaces.is_empty() {
    return Vec::new();
  }
  let rx = waiter();
  let mut pending: Vec<GUID> =
    ifaces.iter().filter(|g| unsafe { WlanScan(h.0, *g, None, None, None) } == 0).copied().collect();
  if NOTIFY_OK.load(Ordering::SeqCst) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while !pending.is_empty() {
      let left = deadline.saturating_duration_since(Instant::now());
      if left.is_zero() {
        break;
      }
      match rx.recv_timeout(left) {
        Ok(ev) if ev.source == ACM && (ev.code == ACM_SCAN_COMPLETE || ev.code == ACM_SCAN_FAIL) => {
          pending.retain(|g| *g != ev.iface)
        }
        Ok(_) => {}
        Err(_) => break,
      }
    }
  } else if !pending.is_empty() {
    std::thread::sleep(Duration::from_secs(3));
  }
  drop(rx);

  let mut by_ssid: HashMap<String, WifiNetwork> = HashMap::new();
  for iface in &ifaces {
    for a in h.available(iface) {
      let e = by_ssid.entry(a.ssid.clone()).or_insert_with(|| WifiNetwork {
        ssid: a.ssid.clone(),
        signal: 0,
        secured: a.secured,
        connected: false,
        known: false,
      });
      if a.signal > e.signal {
        e.signal = a.signal;
        e.secured = a.secured;
      }
      e.connected |= a.connected;
      e.known |= a.known;
    }
  }
  let mut list: Vec<WifiNetwork> = by_ssid.into_values().collect();
  list.sort_by(|a, b| {
    b.connected.cmp(&a.connected).then(b.signal.cmp(&a.signal)).then_with(|| a.ssid.cmp(&b.ssid))
  });
  list
}

// --- Connect ---------------------------------------------------------------------------------

fn xml_escape(s: &str) -> String {
  let mut out = String::with_capacity(s.len());
  for c in s.chars() {
    match c {
      '&' => out.push_str("&amp;"),
      '<' => out.push_str("&lt;"),
      '>' => out.push_str("&gt;"),
      '"' => out.push_str("&quot;"),
      '\'' => out.push_str("&apos;"),
      c => out.push(c),
    }
  }
  out
}

/// Profile XML for a personal (PSK/SAE) or open network. The key is stored unprotected in the
/// XML we pass; Windows encrypts it when it saves the profile.
fn profile_xml(net: &Available, password: Option<&str>) -> Result<String, String> {
  let security = if !net.secured {
    "<authEncryption><authentication>open</authentication><encryption>none</encryption>\
     <useOneX>false</useOneX></authEncryption>"
      .to_string()
  } else {
    let (auth, enc) = match DOT11_AUTH_ALGORITHM(net.auth) {
      DOT11_AUTH_ALGO_RSNA_PSK => ("WPA2PSK", "AES"),
      DOT11_AUTH_ALGO_WPA3_SAE => ("WPA3SAE", "AES"),
      DOT11_AUTH_ALGO_WPA_PSK => ("WPAPSK", if net.cipher == DOT11_CIPHER_ALGO_TKIP.0 { "TKIP" } else { "AES" }),
      DOT11_AUTH_ALGO_80211_OPEN | DOT11_AUTH_ALGO_80211_SHARED_KEY => {
        return Err("Redes WEP não são suportadas".into());
      }
      _ => return Err("Redes corporativas (802.1X) não são suportadas".into()),
    };
    let key = password.ok_or("Senha necessária")?;
    let hex64 = key.len() == 64 && key.chars().all(|c| c.is_ascii_hexdigit());
    let chars = key.chars().count();
    if !hex64 && !(8..=63).contains(&chars) {
      return Err("A senha deve ter de 8 a 63 caracteres".into());
    }
    let key_type = if hex64 { "networkKey" } else { "passPhrase" };
    format!(
      "<authEncryption><authentication>{auth}</authentication><encryption>{enc}</encryption>\
       <useOneX>false</useOneX></authEncryption><sharedKey><keyType>{key_type}</keyType>\
       <protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>",
      xml_escape(key)
    )
  };
  let name = xml_escape(&net.ssid);
  let hex: String = net.ssid.as_bytes().iter().map(|b| format!("{b:02X}")).collect();
  Ok(format!(
    "<?xml version=\"1.0\"?>\
     <WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">\
     <name>{name}</name><SSIDConfig><SSID><hex>{hex}</hex><name>{name}</name></SSID></SSIDConfig>\
     <connectionType>ESS</connectionType><connectionMode>auto</connectionMode>\
     <MSM><security>{security}</security></MSM></WLANProfile>"
  ))
}

fn set_profile(h: &Wlan, iface: &GUID, xml: &str) -> Result<(), String> {
  let wxml = wide(xml);
  let mut last = 0u32;
  // A per-user profile first; all-user if policy refuses per-user profiles.
  for flags in [WLAN_PROFILE_USER, 0] {
    let mut reason = 0u32;
    last = unsafe { WlanSetProfile(h.0, iface, flags, PCWSTR(wxml.as_ptr()), PCWSTR::null(), true, None, &mut reason) };
    if last == 0 {
      return Ok(());
    }
    log::warn!("WlanSetProfile(flags {flags}) failed: {last} (reason {reason})");
  }
  Err(format!("Não foi possível salvar a rede (erro {last})"))
}

fn connect_blocking(ssid: String, password: Option<String>) -> Result<(), String> {
  let fail = || format!("Não foi possível conectar a {ssid}");
  let h = Wlan::open().map_err(|_| "Wi-Fi indisponível".to_string())?;
  let mut found: Option<Available> = None;
  for (iface, _) in h.interfaces() {
    for a in h.available(&iface) {
      if a.ssid != ssid {
        continue;
      }
      let better = match &found {
        None => true,
        Some(f) => (a.known && !f.known) || (a.known == f.known && a.signal > f.signal),
      };
      if better {
        found = Some(a);
      }
    }
  }
  let net = found.ok_or_else(|| format!("{ssid} está fora de alcance"))?;
  let password = password.filter(|p| !p.is_empty());

  let (profile, created) = if net.known && !net.profile.is_empty() && password.is_none() {
    (net.profile.clone(), false)
  } else {
    if net.secured && password.is_none() {
      return Err("Senha necessária".into());
    }
    let xml = profile_xml(&net, password.as_deref())?;
    let existed = h.profile_names(&net.iface).iter().any(|n| n == &net.ssid);
    set_profile(&h, &net.iface, &xml)?;
    (net.ssid.clone(), !existed)
  };

  let wprofile = wide(&profile);
  let rx = waiter();
  let params = WLAN_CONNECTION_PARAMETERS {
    wlanConnectionMode: wlan_connection_mode_profile,
    strProfile: PCWSTR(wprofile.as_ptr()),
    pDot11Ssid: std::ptr::null_mut(),
    pDesiredBssidList: std::ptr::null_mut(),
    dot11BssType: dot11_BSS_type_infrastructure,
    dwFlags: 0,
  };
  let r = unsafe { WlanConnect(h.0, &net.iface, &params, None) };
  let result = if r != 0 {
    // No SSID in the log: the privacy policy keeps logs to technical messages.
    log::warn!("WlanConnect failed: {r}");
    Err(fail())
  } else if NOTIFY_OK.load(Ordering::SeqCst) {
    wait_connect(&rx, &net.iface, &profile).map_err(|reason| {
      log::warn!("Wi-Fi connect failed: reason {reason}");
      if net.secured && (WLAN_REASON_CODE_MSMSEC_BASE..=WLAN_REASON_CODE_MSMSEC_END).contains(&reason) {
        "Senha incorreta".to_string()
      } else {
        fail()
      }
    })
  } else {
    // No notifications: poll until the interface reports the network.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
      if wifi_info().ssid.as_deref() == Some(ssid.as_str()) {
        break Ok(());
      }
      if Instant::now() >= deadline {
        break Err(fail());
      }
      std::thread::sleep(Duration::from_millis(500));
    }
  };
  drop(rx);
  if result.is_err() && created {
    unsafe {
      WlanDeleteProfile(h.0, &net.iface, PCWSTR(wprofile.as_ptr()), None);
    }
  }
  refresh_soon();
  result
}

/// Waits (max 15 s) for the outcome of a connection attempt. Err carries the WLAN reason code
/// (u32::MAX on timeout).
fn wait_connect(rx: &Receiver<WlanEvent>, iface: &GUID, profile: &str) -> Result<(), u32> {
  let deadline = Instant::now() + Duration::from_secs(15);
  let mut attempt_reason = u32::MAX;
  loop {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
      return Err(attempt_reason);
    }
    match rx.recv_timeout(left) {
      Ok(ev) if ev.source == ACM && ev.iface == *iface && ev.profile.eq_ignore_ascii_case(profile) => {
        if ev.code == ACM_CONNECTION_COMPLETE {
          return if ev.reason == WLAN_REASON_CODE_SUCCESS { Ok(()) } else { Err(ev.reason) };
        }
        if ev.code == ACM_CONNECTION_ATTEMPT_FAIL {
          attempt_reason = ev.reason;
        }
      }
      Ok(_) => {}
      Err(_) => return Err(attempt_reason),
    }
  }
}

// --- Commands --------------------------------------------------------------------------------

/// Blocking.
pub fn get_network_status() -> NetworkStatus {
  let cached = STATUS.lock().unwrap().clone();
  if let Some(s) = cached {
    return s;
  }
  mta(compute).unwrap_or_default()
}

/// Blocking.
pub fn scan_wifi() -> Vec<WifiNetwork> {
  scan_blocking()
}

/// Blocking.
pub fn connect_wifi(ssid: String, password: Option<String>) -> Result<(), String> {
  connect_blocking(ssid, password)
}

/// Blocking.
pub fn disconnect_wifi() -> Result<(), String> {
  let h = Wlan::open().map_err(|_| "Wi-Fi indisponível".to_string())?;
  for (iface, state) in h.interfaces() {
    if state == wlan_interface_state_connected {
      let r = unsafe { WlanDisconnect(h.0, &iface, None) };
      if r != 0 {
        return Err(format!("Não foi possível desconectar (erro {r})"));
      }
    }
  }
  refresh_soon();
  Ok(())
}

/// Blocking.
pub fn set_wifi_enabled(enabled: bool) -> Result<(), String> {
  let r = crate::radios::set_wifi_radio(enabled);
  refresh_soon();
  r
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn rssi_maps_to_quality() {
    assert_eq!(rssi_quality(-120), 0);
    assert_eq!(rssi_quality(-75), 50);
    assert_eq!(rssi_quality(-30), 100);
  }

  fn net(ssid: &str, secured: bool, auth: DOT11_AUTH_ALGORITHM) -> Available {
    Available {
      ssid: ssid.into(),
      signal: 80,
      secured,
      connected: false,
      known: false,
      profile: String::new(),
      auth: auth.0,
      cipher: DOT11_CIPHER_ALGO_CCMP.0,
      iface: GUID::zeroed(),
    }
  }

  #[test]
  fn wpa2_profile_escapes() {
    let xml = profile_xml(&net("Café & <Co>", true, DOT11_AUTH_ALGO_RSNA_PSK), Some("p&ss<word>")).unwrap();
    assert!(xml.contains("<name>Café &amp; &lt;Co&gt;</name>"));
    assert!(xml.contains("<hex>436166C3A92026203C436F3E</hex>"));
    assert!(xml.contains("<authentication>WPA2PSK</authentication><encryption>AES</encryption>"));
    assert!(xml.contains("<keyMaterial>p&amp;ss&lt;word&gt;</keyMaterial>"));
  }

  #[test]
  fn wpa3_open_and_errors() {
    let xml = profile_xml(&net("x", true, DOT11_AUTH_ALGO_WPA3_SAE), Some("12345678")).unwrap();
    assert!(xml.contains("WPA3SAE"));
    let open = profile_xml(&net("x", false, DOT11_AUTH_ALGO_80211_OPEN), None).unwrap();
    assert!(open.contains("<authentication>open</authentication>") && !open.contains("sharedKey"));
    assert!(profile_xml(&net("x", true, DOT11_AUTH_ALGO_RSNA_PSK), Some("short")).is_err());
    assert!(profile_xml(&net("x", true, DOT11_AUTH_ALGO_RSNA), Some("12345678")).is_err());
  }
}
