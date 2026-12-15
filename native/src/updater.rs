//! Self-update, a port of the Tauri app's updater (removed in phase 8): the same latest.json on the
//! releases of the public repo, the same minisign key as the web versions ([`PUBKEY`]) and the
//! same NSIS launch (`/P /UPDATE /R /ARGS`, like tauri-plugin-updater in passive mode).
//!
//! The native build reads only its own platform key, [`PLATFORM`] (`windows-x86_64-native`): the
//! web releases publish `windows-x86_64`, and their installer must never be installed by the
//! native app (contract in docs/native-rewrite.md, phase 8). A release without the native key is
//! treated as "up to date".
//!
//! HTTP is WinHTTP (system TLS and proxy, no extra crate), blocking, on a worker thread. The
//! status lives here; the settings window shows it (`settings_view::update_status`). Like the web,
//! one silent check runs 15 s after start; then one every [`CHECK_EVERY`], so a Choc that stays
//! open for days still learns of a release. Plus the manual "Procurar atualizações" button. An
//! available update also shows as a button on the bars (`bar::Controller::update_status`).

use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use minisign_verify::{PublicKey, Signature};

/// latest.json of the releases repo. Phase 8 publishes the native releases here too.
pub const ENDPOINT: &str = "https://github.com/Novorizontino/choc/releases/latest/download/latest.json";
/// The platform key the native build reads in latest.json (the web reads `windows-x86_64`).
pub const PLATFORM: &str = "windows-x86_64-native";
/// Base64 of the minisign public key file: the key of the Tauri days (its tauri.conf.json >
/// plugins.updater.pubkey, the one web v0.1.x checks); scripts/release.ps1 signs with its pair.
const PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEEzMzZCOTlEQTE1OTAyMTcKUldRWEFsbWhuYmsybzZhLzZwNWIvK0I5ZVRpaGQwMlV1NEhxU25wZ05zSEFGdEtwaWNaekNVQkgK";
/// The silent check runs this long after start (the web: 15 s).
const START_DELAY: Duration = Duration::from_secs(15);
/// Time between two silent checks after the first.
const CHECK_EVERY: Duration = Duration::from_secs(4 * 60 * 60);
const MAX_MANIFEST: usize = 1 << 20;
const MAX_INSTALLER: usize = 512 << 20;
const NO_PENDING: &str = "Nenhuma atualização encontrada; procure de novo.";

/// The native asset of a release.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
  pub version: String,
  pub notes: Option<String>,
  pub url: String,
  /// Base64 of the minisign signature file (the `.sig` the Tauri bundler writes).
  pub signature: String,
}

/// What the settings window shows (src/settings/Sections.tsx UpdState).
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
  Idle,
  Checking,
  Latest,
  Available { version: String, notes: Option<String> },
  Installing(Option<u32>),
  Error(String),
}

/// The status line, verbatim from the web.
pub fn status_text(s: &Status) -> String {
  match s {
    Status::Idle if cfg!(feature = "store") => "Atualizações pela Microsoft Store.".into(),
    Status::Idle => "O ChocBar procura atualizações sozinho, ao iniciar e a cada 4 horas.".into(),
    Status::Checking => "Procurando atualizações…".into(),
    Status::Latest => "Você está na versão mais recente.".into(),
    Status::Available { version, .. } => format!("Versão {version} disponível."),
    Status::Installing(Some(pct)) => format!("Baixando {pct}% O ChocBar vai fechar e abrir de novo."),
    Status::Installing(None) => "Baixando… O ChocBar vai fechar e abrir de novo.".into(),
    Status::Error(msg) => format!("Não foi possível atualizar: {msg}"),
  }
}

// --- Pure parts (tested) --------------------------------------------------------------------------------

/// Parses latest.json. `Ok(None)`: the release has no native asset (a web-only release), so the
/// native app must not install it.
pub fn parse_manifest(text: &str) -> Result<Option<Release>, String> {
  let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("latest.json inválido: {e}"))?;
  let version = v["version"].as_str().ok_or("latest.json sem \"version\"")?.trim().to_string();
  parse_version(&version)?;
  let Some(asset) = v["platforms"].get(PLATFORM) else { return Ok(None) };
  let url = asset["url"].as_str().ok_or("latest.json: plataforma sem \"url\"")?.to_string();
  let signature = asset["signature"].as_str().ok_or("latest.json: plataforma sem \"signature\"")?.trim().to_string();
  if split_https(&url).is_none() {
    return Err(format!("endereço do instalador inválido: {url}"));
  }
  if !url.to_ascii_lowercase().ends_with(".exe") {
    return Err(format!("o instalador não é um .exe: {url}"));
  }
  let notes = v["notes"].as_str().map(str::trim).filter(|n| !n.is_empty()).map(String::from);
  Ok(Some(Release { version, notes, url, signature }))
}

type Version = ((u64, u64, u64), Vec<String>);

/// Semver `MAJOR.MINOR.PATCH[-pre][+build]`, an optional leading `v` allowed.
fn parse_version(s: &str) -> Result<Version, String> {
  let bad = || format!("versão inválida: {s}");
  let s = s.trim().trim_start_matches('v');
  let s = s.split('+').next().unwrap_or("");
  let (core, pre) = match s.split_once('-') {
    Some((c, p)) => (c, p.split('.').map(String::from).collect::<Vec<_>>()),
    None => (s, Vec::new()),
  };
  if pre.iter().any(|p| p.is_empty()) {
    return Err(bad());
  }
  let nums: Vec<u64> = core.split('.').map(|n| n.parse::<u64>().map_err(|_| bad())).collect::<Result<_, _>>()?;
  match nums[..] {
    [a, b, c] => Ok(((a, b, c), pre)),
    _ => Err(bad()),
  }
}

/// Semver precedence of the pre-release identifiers (an empty list is the release).
fn cmp_pre(a: &[String], b: &[String]) -> std::cmp::Ordering {
  use std::cmp::Ordering::*;
  match (a.is_empty(), b.is_empty()) {
    (true, true) => return Equal,
    (true, false) => return Greater,
    (false, true) => return Less,
    _ => {}
  }
  for (x, y) in a.iter().zip(b) {
    let o = match (x.parse::<u64>(), y.parse::<u64>()) {
      (Ok(m), Ok(n)) => m.cmp(&n),
      (Ok(_), Err(_)) => Less,
      (Err(_), Ok(_)) => Greater,
      (Err(_), Err(_)) => x.cmp(y),
    };
    if o != Equal {
      return o;
    }
  }
  a.len().cmp(&b.len())
}

/// `remote` is a newer version than `current`.
pub fn is_newer(remote: &str, current: &str) -> Result<bool, String> {
  let (rc, rp) = parse_version(remote)?;
  let (cc, cp) = parse_version(current)?;
  Ok(rc.cmp(&cc).then_with(|| cmp_pre(&rp, &cp)) == std::cmp::Ordering::Greater)
}

/// Verifies `data` against a base64 minisign signature with a base64 minisign public key, like
/// tauri-plugin-updater (legacy, non-prehashed signatures allowed).
pub fn verify(data: &[u8], signature_b64: &str, pubkey_b64: &str) -> Result<(), String> {
  let b64 = |s: &str| -> Result<String, String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(s.trim()).map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
  };
  let key = PublicKey::decode(&b64(pubkey_b64)?).map_err(|e| format!("chave pública inválida: {e}"))?;
  let sig = Signature::decode(&b64(signature_b64)?).map_err(|e| format!("assinatura inválida: {e}"))?;
  key.verify(data, &sig, true).map_err(|e| format!("assinatura não confere: {e}"))
}

/// `https://host[:port]/path` → (host, port, path). Only https.
fn split_https(url: &str) -> Option<(String, u16, String)> {
  let rest = url.strip_prefix("https://")?;
  let (authority, path) = match rest.find('/') {
    Some(i) => (&rest[..i], &rest[i..]),
    None => (rest, "/"),
  };
  if authority.is_empty() || authority.contains('@') {
    return None;
  }
  let (host, port) = match authority.rsplit_once(':') {
    Some((h, p)) => (h, p.parse().ok()?),
    None => (authority, 443),
  };
  if host.is_empty() {
    return None;
  }
  Some((host.to_string(), port, path.to_string()))
}

/// The installer's file name from its URL (last segment, only safe characters).
fn file_name(url: &str) -> String {
  let last = url.split(['?', '#']).next().unwrap_or("").rsplit('/').next().unwrap_or("");
  let clean: String = last.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')).collect();
  if clean.to_ascii_lowercase().ends_with(".exe") && clean.len() > 4 { clean } else { "Choc-setup.exe".into() }
}

/// NSIS arguments, as tauri-plugin-updater builds them for `installMode: passive` with restart.
fn installer_args(current: &[String]) -> String {
  let mut args = String::from("/P /UPDATE /R /ARGS");
  for a in current {
    args.push(' ');
    if a.is_empty() || a.contains([' ', '\t', '"']) {
      args.push('"');
      args.push_str(&a.replace('"', "\\\""));
      args.push('"');
    } else {
      args.push_str(a);
    }
  }
  args
}

// --- State and the UI glue ------------------------------------------------------------------------------

static STATUS: Mutex<Status> = Mutex::new(Status::Idle);
/// The release found by the last check, kept for install().
static PENDING: Mutex<Option<Release>> = Mutex::new(None);

pub fn status() -> Status {
  STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_status(s: Status) {
  *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = s.clone();
  let _ = slint::invoke_from_event_loop(move || {
    crate::settings_view::update_status(&s);
    crate::bar::with_ctl(|c| c.update_status(&s));
  });
}

fn busy() -> bool {
  matches!(status(), Status::Checking | Status::Installing(_))
}

/// Fetches latest.json: the native release when it is newer than this build.
fn fetch_update() -> Result<Option<Release>, String> {
  // Debug builds only: CHOC_FAKE_UPDATE=1 pretends a release is out, to see the update button
  // and its tooltip without publishing one (installing it fails at the download).
  #[cfg(debug_assertions)]
  if std::env::var_os("CHOC_FAKE_UPDATE").is_some() {
    return Ok(Some(Release {
      version: "99.0.0".into(),
      notes: Some("Atualização de teste.".into()),
      url: "https://127.0.0.1/Choc_99.0.0_x64-setup.exe".into(),
      signature: String::new(),
    }));
  }
  let body = http::get(ENDPOINT, MAX_MANIFEST, |_, _| {})?;
  let text = String::from_utf8(body).map_err(|e| e.to_string())?;
  match parse_manifest(&text)? {
    Some(r) if is_newer(&r.version, env!("CARGO_PKG_VERSION"))? => Ok(Some(r)),
    Some(_) => Ok(None),
    None => {
      log::info!("[update] latest.json has no {PLATFORM} asset: nothing to install");
      Ok(None)
    }
  }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
  if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
    log::warn!("[update] could not start {name}: {e}");
  }
}

/// The update button's tooltip on the bar; None when the button does not show.
pub fn tip_text(s: &Status) -> Option<String> {
  match s {
    Status::Available { version, .. } => Some(format!("ChocBar {version} disponível. Clique para instalar.")),
    Status::Installing(Some(p)) => Some(format!("Baixando a atualização… {p}%")),
    Status::Installing(None) => Some("Baixando a atualização…".into()),
    _ => None,
  }
}

/// One silent check: only an available update is shown (like the web). Worker thread.
fn silent_check() {
  if busy() {
    return;
  }
  match fetch_update() {
    Ok(Some(r)) => {
      let available = Status::Available { version: r.version.clone(), notes: r.notes.clone() };
      // The user may have started a check or an install while this one was on the network.
      if !busy() {
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
        if status() != available {
          set_status(available);
        }
      }
    }
    Ok(None) => {}
    Err(e) => log::warn!("[update] check failed: {e}"),
  }
}

/// Silent checks for as long as Choc runs: shortly after start, then every `CHECK_EVERY`.
pub fn start_auto_check() {
  // The Store updates the app: no network check, no installer.
  if cfg!(feature = "store") {
    return;
  }
  spawn("choc-update-auto", || {
    std::thread::sleep(START_DELAY);
    loop {
      silent_check();
      std::thread::sleep(CHECK_EVERY);
    }
  });
}

/// The "Procurar atualizações" button. UI thread; the work runs on a worker.
pub fn check() {
  if cfg!(feature = "store") || busy() {
    return;
  }
  set_status(Status::Checking);
  spawn("choc-update-check", || {
    let next = match fetch_update() {
      Ok(Some(r)) => {
        let s = Status::Available { version: r.version.clone(), notes: r.notes.clone() };
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
        s
      }
      Ok(None) => Status::Latest,
      Err(e) => Status::Error(e),
    };
    set_status(next);
  });
}

/// The "Atualizar agora" button: downloads, verifies, then quits Choc (shell given back) and
/// starts the installer, which reopens Choc. UI thread; the download runs on a worker.
pub fn install() {
  if cfg!(feature = "store") || busy() {
    return;
  }
  let Some(release) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take() else {
    set_status(Status::Error(NO_PENDING.into()));
    return;
  };
  set_status(Status::Installing(Some(0)));
  spawn("choc-update-install", move || match download(&release) {
    Ok(path) => {
      let _ = slint::invoke_from_event_loop(move || launch(&path));
    }
    Err(e) => set_status(Status::Error(e)),
  });
}

/// Downloads and verifies the installer, writes it to %TEMP%\choc-update\. Worker thread.
fn download(r: &Release) -> Result<std::path::PathBuf, String> {
  let mut last = None;
  let bytes = http::get(&r.url, MAX_INSTALLER, |done, total| {
    let pct = total.filter(|t| *t > 0).map(|t| (done.saturating_mul(100) / t).min(100) as u32);
    if pct != last {
      last = pct;
      set_status(Status::Installing(pct));
    }
  })?;
  verify(&bytes, &r.signature, PUBKEY)?;
  let dir = std::env::temp_dir().join("choc-update");
  std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
  let path = dir.join(file_name(&r.url));
  std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
  Ok(path)
}

/// Starts the installer, then gives the shell back and quits (the installer would otherwise kill
/// Choc without the normal exit path). UI thread.
fn launch(path: &std::path::Path) {
  use windows::Win32::UI::Shell::ShellExecuteW;
  use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
  use windows::core::{HSTRING, w};

  // Start the installer first: it waits for Choc to exit (quit event, up to 8 s), so Choc only
  // goes away once the update really runs. When it cannot start (an antivirus removed or locked
  // the downloaded file, a blocked exe), Choc stays and shows why instead of just closing.
  let current = crate::watchdog::strip_crash_args(&std::env::args().skip(1).collect::<Vec<_>>());
  let file = HSTRING::from(path.as_os_str());
  let params = HSTRING::from(installer_args(&current));
  let r = unsafe { ShellExecuteW(None, w!("open"), &file, &params, None, SW_SHOW) };
  let code = r.0 as isize;
  if code <= 32 {
    log::warn!("[update] could not start the installer {} (code {code})", path.display());
    set_status(Status::Error(format!(
      "Não foi possível abrir o instalador (código {code}). Talvez o antivírus o tenha bloqueado. Baixe o ChocBar pelo site e instale por cima: suas configurações ficam."
    )));
    return;
  }
  log::info!("[update] installer started: {}", path.display());
  crate::quit();
}

// --- WinHTTP --------------------------------------------------------------------------------------------

mod http {
  use windows::Win32::Networking::WinHttp::*;
  use windows::core::{HSTRING, PCWSTR, w};

  struct Handle(*mut core::ffi::c_void);

  impl Drop for Handle {
    fn drop(&mut self) {
      if !self.0.is_null() {
        unsafe {
          let _ = WinHttpCloseHandle(self.0);
        }
      }
    }
  }

  fn open(h: *mut core::ffi::c_void, what: &str) -> Result<Handle, String> {
    if h.is_null() { Err(format!("{what}: {}", windows::core::Error::from_thread())) } else { Ok(Handle(h)) }
  }

  fn query_number(req: &Handle, info: u32) -> Option<u64> {
    let mut v: u32 = 0;
    let mut len = size_of::<u32>() as u32;
    unsafe {
      WinHttpQueryHeaders(
        req.0,
        info | WINHTTP_QUERY_FLAG_NUMBER,
        PCWSTR::null(),
        Some(&mut v as *mut u32 as *mut _),
        &mut len,
        std::ptr::null_mut(),
      )
      .ok()?;
    }
    Some(v as u64)
  }

  /// GET over https, following redirects (WinHTTP's default). `progress(done, total)` after each
  /// chunk. Fails above `max` bytes or on a status other than 200.
  pub fn get(url: &str, max: usize, mut progress: impl FnMut(u64, Option<u64>)) -> Result<Vec<u8>, String> {
    let (host, port, path) = super::split_https(url).ok_or_else(|| format!("endereço inválido: {url}"))?;
    let agent = HSTRING::from(format!("Choc-native/{}", env!("CARGO_PKG_VERSION")));
    unsafe {
      let session = open(
        WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0),
        "WinHttpOpen",
      )?;
      let _ = WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 30_000);
      let conn = open(WinHttpConnect(session.0, &HSTRING::from(host), port, 0), "WinHttpConnect")?;
      let req = open(
        WinHttpOpenRequest(conn.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE),
        "WinHttpOpenRequest",
      )?;
      WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(|e| format!("sem conexão: {e}"))?;
      WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|e| format!("sem resposta: {e}"))?;
      let status = query_number(&req, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
      if status != 200 {
        return Err(format!("HTTP {status}"));
      }
      let total = query_number(&req, WINHTTP_QUERY_CONTENT_LENGTH);
      if total.is_some_and(|t| t as usize > max) {
        return Err("arquivo grande demais".into());
      }
      let mut body = Vec::with_capacity(total.unwrap_or(0) as usize);
      let mut buf = vec![0u8; 64 * 1024];
      loop {
        let mut read = 0u32;
        WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut read).map_err(|e| format!("download interrompido: {e}"))?;
        if read == 0 {
          break;
        }
        body.extend_from_slice(&buf[..read as usize]);
        if body.len() > max {
          return Err("arquivo grande demais".into());
        }
        progress(body.len() as u64, total);
      }
      if total.is_some_and(|t| t != body.len() as u64) {
        return Err("download incompleto".into());
      }
      Ok(body)
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  // The public `test` payload vector from minisign-verify (also used by tauri-plugin-updater's tests).
  const TEST_PUBKEY: &str = "untrusted comment: minisign public key E7620F1842B4E81F\nRWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
  const TEST_SIG: &str = "untrusted comment: signature from minisign secret key\nRUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\ntrusted comment: timestamp:1633700835\tfile:test\tprehashed\nwLMDjy9FLAuxZ3q4NlEvkgtyhrr0gtTu6KC4KBJdITbbOeAi1zBIYo0v4iTgt8jJpIidRJnp94ABQkJAgAooBQ==";

  fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
  }

  #[test]
  fn versions_compare_like_semver() {
    assert!(is_newer("0.2.0", "0.1.9").unwrap());
    assert!(is_newer("1.0.0", "0.99.99").unwrap());
    assert!(is_newer("0.1.10", "0.1.9").unwrap());
    assert!(is_newer("v0.1.1", "0.1.0").unwrap());
    assert!(!is_newer("0.1.0", "0.1.0").unwrap());
    assert!(!is_newer("0.1.0", "0.2.0").unwrap());
    assert!(is_newer("1.0.0", "1.0.0-beta.2").unwrap());
    assert!(!is_newer("1.0.0-beta.2", "1.0.0").unwrap());
    assert!(is_newer("1.0.0-beta.11", "1.0.0-beta.2").unwrap());
    assert!(is_newer("1.0.0-beta", "1.0.0-alpha.9").unwrap());
    assert!(is_newer("1.0.0-alpha.1", "1.0.0-alpha").unwrap());
    assert!(!is_newer("1.0.0+build.5", "1.0.0").unwrap());
    assert!(is_newer("1.0", "0.1.0").is_err());
    assert!(is_newer("1.0.x", "0.1.0").is_err());
    assert!(is_newer("1.0.0-", "0.1.0").is_err());
    // The native build's own version parses.
    assert!(parse_version(env!("CARGO_PKG_VERSION")).is_ok());
  }

  const NATIVE: &str = r#"{
    "version": "0.2.0",
    "notes": "Barra nativa",
    "pub_date": "2026-12-01T00:00:00Z",
    "platforms": {
      "windows-x86_64": { "signature": "d2Vi", "url": "https://github.com/Novorizontino/choc/releases/download/v0.2.0/Choc_0.2.0_x64-setup.exe" },
      "windows-x86_64-native": { "signature": "bmF0aXZl", "url": "https://github.com/Novorizontino/choc/releases/download/v0.2.0/Choc-native_0.2.0_x64-setup.exe" }
    }
  }"#;

  #[test]
  fn manifest_picks_the_native_asset() {
    let r = parse_manifest(NATIVE).unwrap().unwrap();
    assert_eq!(r.version, "0.2.0");
    assert_eq!(r.notes.as_deref(), Some("Barra nativa"));
    assert_eq!(r.signature, "bmF0aXZl");
    assert!(r.url.ends_with("/Choc-native_0.2.0_x64-setup.exe"));
  }

  #[test]
  fn web_only_releases_are_skipped() {
    // What the web releases (v0.1.x) published: only the web installer.
    let web = r#"{"version":"0.1.0","notes":"","pub_date":"2026-11-01T00:00:00Z",
      "platforms":{"windows-x86_64":{"signature":"c2ln","url":"https://github.com/Novorizontino/choc/releases/download/v0.1.0/Choc_0.1.0_x64-setup.exe"}}}"#;
    assert_eq!(parse_manifest(web).unwrap(), None);
    assert_eq!(parse_manifest(r#"{"version":"9.0.0"}"#).unwrap(), None);
  }

  #[test]
  fn bad_manifests_are_errors() {
    assert!(parse_manifest("not json").is_err());
    assert!(parse_manifest(r#"{"platforms":{}}"#).is_err());
    assert!(parse_manifest(r#"{"version":"x"}"#).is_err());
    let no_sig = r#"{"version":"1.0.0","platforms":{"windows-x86_64-native":{"url":"https://a.b/c.exe"}}}"#;
    assert!(parse_manifest(no_sig).is_err());
    let http = r#"{"version":"1.0.0","platforms":{"windows-x86_64-native":{"url":"http://a.b/c.exe","signature":"x"}}}"#;
    assert!(parse_manifest(http).is_err());
    let msi = r#"{"version":"1.0.0","platforms":{"windows-x86_64-native":{"url":"https://a.b/c.msi","signature":"x"}}}"#;
    assert!(parse_manifest(msi).is_err());
    let empty_notes = r#"{"version":"1.0.0","notes":"  ","platforms":{"windows-x86_64-native":{"url":"https://a.b/c.exe","signature":"x"}}}"#;
    assert_eq!(parse_manifest(empty_notes).unwrap().unwrap().notes, None);
  }

  #[test]
  fn signatures_verify_and_tampering_fails() {
    verify(b"test", &b64(TEST_SIG), &b64(TEST_PUBKEY)).unwrap();
    assert!(verify(b"tampered", &b64(TEST_SIG), &b64(TEST_PUBKEY)).is_err());
    // Choc's real key did not make this signature.
    assert!(verify(b"test", &b64(TEST_SIG), PUBKEY).is_err());
    assert!(verify(b"test", "not base64!", &b64(TEST_PUBKEY)).is_err());
    assert!(verify(b"test", &b64("garbage"), &b64(TEST_PUBKEY)).is_err());
  }

  /// scripts/release.ps1 runs this on the installer it just signed (CHOC_VERIFY_FILE and
  /// CHOC_VERIFY_SIG, the `.sig` file): the updater's own check, with the real key.
  #[test]
  #[ignore = "run by scripts/release.ps1 on a built installer"]
  fn release_artifact_verifies() {
    let file = std::env::var("CHOC_VERIFY_FILE").expect("CHOC_VERIFY_FILE");
    let sig = std::env::var("CHOC_VERIFY_SIG").expect("CHOC_VERIFY_SIG");
    let data = std::fs::read(&file).unwrap();
    let sig = std::fs::read_to_string(&sig).unwrap();
    verify(&data, &sig, PUBKEY).unwrap();
    let mut tampered = data;
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    assert!(verify(&tampered, &sig, PUBKEY).is_err());
  }

  #[test]
  fn the_real_public_key_decodes() {
    let text = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(PUBKEY).unwrap()).unwrap();
    assert!(PublicKey::decode(&text).is_ok());
  }

  #[test]
  fn urls_split_into_host_port_path() {
    assert_eq!(
      split_https("https://github.com/a/b/latest.json"),
      Some(("github.com".into(), 443, "/a/b/latest.json".into()))
    );
    assert_eq!(split_https("https://h:8443"), Some(("h".into(), 8443, "/".into())));
    assert_eq!(split_https("http://github.com/x"), None);
    assert_eq!(split_https("https://user@h/x"), None);
    assert_eq!(split_https("https:///x"), None);
    assert_eq!(split_https(ENDPOINT).map(|s| s.0), Some("github.com".into()));
  }

  #[test]
  fn bar_tip_only_while_an_update_is_ready_or_downloading() {
    let ready = Status::Available { version: "0.4.0".into(), notes: None };
    assert_eq!(tip_text(&ready).as_deref(), Some("ChocBar 0.4.0 disponível. Clique para instalar."));
    assert_eq!(tip_text(&Status::Installing(Some(40))).as_deref(), Some("Baixando a atualização… 40%"));
    assert!(tip_text(&Status::Installing(None)).is_some());
    for s in [Status::Idle, Status::Checking, Status::Latest, Status::Error("x".into())] {
      assert_eq!(tip_text(&s), None);
    }
  }

  #[test]
  fn installer_file_name_and_args() {
    assert_eq!(file_name("https://x/y/Choc-native_0.2.0_x64-setup.exe"), "Choc-native_0.2.0_x64-setup.exe");
    assert_eq!(file_name("https://x/y/..%5C..%5Cevil.exe"), "..5C..5Cevil.exe");
    assert_eq!(file_name("https://x/y/z"), "Choc-setup.exe");
    assert_eq!(installer_args(&[]), "/P /UPDATE /R /ARGS");
    assert_eq!(installer_args(&["--diag".into(), "a b".into()]), "/P /UPDATE /R /ARGS --diag \"a b\"");
  }

  #[test]
  fn status_texts_match_the_web() {
    let idle = if cfg!(feature = "store") { "Atualizações pela Microsoft Store." } else { "O ChocBar procura atualizações sozinho, ao iniciar e a cada 4 horas." };
    assert_eq!(status_text(&Status::Idle), idle);
    assert_eq!(status_text(&Status::Checking), "Procurando atualizações…");
    assert_eq!(status_text(&Status::Latest), "Você está na versão mais recente.");
    assert_eq!(status_text(&Status::Available { version: "0.2.0".into(), notes: None }), "Versão 0.2.0 disponível.");
    assert_eq!(status_text(&Status::Installing(Some(42))), "Baixando 42% O ChocBar vai fechar e abrir de novo.");
    assert_eq!(status_text(&Status::Installing(None)), "Baixando… O ChocBar vai fechar e abrir de novo.");
    assert_eq!(status_text(&Status::Error("x".into())), "Não foi possível atualizar: x");
  }
}
