//! Popup windows built on first use and destroyed after they stay hidden for a while, so idle
//! Choc keeps only the bars and the launcher (needed instantly on Win) as live webviews. Each
//! WebView2 page costs tens of MB in the renderer and GPU processes even while hidden.
//!
//! Also drives the WebView2 memory target: hidden webviews (the launcher between uses, popups
//! waiting to be reaped) run at `Low`, shown ones at `Normal`.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Sender, channel};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::popups::{CAST, CENTER, CLIPBOARD, LAUNCHER, POWERMENU, PROJECT, QUICK, SETTINGS, TRAY};

/// WebView2 browser arguments of every Choc webview. All webviews must use the exact same
/// string (and data directory) to share one browser process: keep it in sync with
/// `additionalBrowserArgs` in tauri.conf.json.
/// - the first three disabled features are wry's defaults (mini menu, PDF, SmartScreen), the
///   rest and the three --disable-* switches are background services a taskbar never uses;
/// - GPU and network service run inside the browser process: two fewer processes (~25 MB);
/// - one renderer process for every window (all pages are the same origin): each extra
///   renderer costs ~30 MB;
/// - software rendering: the GPU process drops from ~180 MB to ~20-90 MB; transparency and the
///   gel filters render the same (Skia), at a small CPU cost only while the gel animates;
/// - V8 lite mode (no optimizing JIT): ~30 MB less in the renderer; the UI's JS is light.
pub const BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,AutofillServerCommunication,msEdgeShoppingUI,Translate,OptimizationHints,MediaRouter,SpareRendererForSitePerProcess --process-per-site --renderer-process-limit=1 --disable-gpu --js-flags=--lite-mode --disable-background-networking --disable-component-update --disable-extensions --in-process-gpu --enable-features=NetworkServiceInProcess2";

/// How long a lazily created popup may stay hidden before it is destroyed.
fn grace(label: &str) -> Duration {
  match label {
    // Settings is opened rarely and is the heaviest page.
    SETTINGS => Duration::from_secs(10),
    _ => Duration::from_secs(60),
  }
}

/// Native setup and size of each lazily created window (the old tauri.conf.json entries).
struct Spec {
  label: &'static str,
  title: &'static str,
  view: &'static str,
  size: (f64, f64),
}

const SPECS: [Spec; 8] = [
  Spec { label: TRAY, title: "Choc Tray", view: "tray", size: (280.0, 200.0) },
  Spec { label: CENTER, title: "Choc Notifications", view: "center", size: (380.0, 600.0) },
  Spec { label: QUICK, title: "Choc Quick Settings", view: "quick", size: (360.0, 520.0) },
  Spec { label: PROJECT, title: "Choc Project", view: "project", size: (360.0, 300.0) },
  Spec { label: CAST, title: "Choc Cast", view: "cast", size: (380.0, 460.0) },
  Spec { label: CLIPBOARD, title: "Choc Clipboard", view: "clipboard", size: (400.0, 520.0) },
  Spec { label: POWERMENU, title: "Choc Power Menu", view: "powermenu", size: (280.0, 560.0) },
  Spec { label: SETTINGS, title: "Choc Settings", view: "settings", size: (760.0, 560.0) },
];

/// Labels being built right now, so a second toggle doesn't build a duplicate.
static CREATING: LazyLock<Mutex<HashSet<&'static str>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
/// Page-load waiters, by label.
static LOADED: LazyLock<Mutex<HashMap<String, Sender<()>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Last time each lazy window was seen visible (or created).
static SEEN: LazyLock<Mutex<HashMap<&'static str, Instant>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Memory target currently applied per webview (true = Low).
static LOW: LazyLock<Mutex<HashMap<String, bool>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Called from `on_page_load` (Finished): wakes the thread waiting to show that window.
pub fn page_loaded(label: &str) {
  if let Some(tx) = LOADED.lock().unwrap().remove(label) {
    let _ = tx.send(());
  }
}

/// The window if it exists. Otherwise starts building it on a worker thread and returns None;
/// once its page has loaded, `then` runs on that worker thread (typically: the toggle that
/// asked for the window, again). Callable from any thread, including the main one.
pub fn get_or_create<F>(app: &AppHandle, label: &'static str, then: F) -> Option<WebviewWindow>
where
  F: FnOnce(&AppHandle) + Send + 'static,
{
  if let Some(w) = app.get_webview_window(label) {
    return Some(w);
  }
  if !CREATING.lock().unwrap().insert(label) {
    return None;
  }
  let app = app.clone();
  // Building a webview from the main thread deadlocks on Windows (wry#583): build on a worker;
  // Tauri hands the creation to the event loop.
  let spawned = std::thread::Builder::new().name("choc-lazy-window".into()).spawn(move || {
    let (tx, rx) = channel();
    LOADED.lock().unwrap().insert(label.to_string(), tx);
    let built = create(&app, label);
    CREATING.lock().unwrap().remove(label);
    match built {
      Ok(_) => {
        // The page finished loading; give React a moment to mount and subscribe to events.
        let _ = rx.recv_timeout(Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(120));
        then(&app);
      }
      Err(e) => {
        LOADED.lock().unwrap().remove(label);
        log::warn!("creating {label} failed: {e}");
      }
    }
  });
  if let Err(e) = spawned {
    CREATING.lock().unwrap().remove(label);
    log::warn!("lazy window thread failed to start: {e}");
  }
  None
}

fn create(app: &AppHandle, label: &'static str) -> Result<WebviewWindow, String> {
  let spec = SPECS.iter().find(|s| s.label == label).ok_or_else(|| format!("no spec for {label}"))?;
  let settings = label == SETTINGS;
  let mut b = WebviewWindowBuilder::new(app, label, WebviewUrl::App(format!("index.html?view={}", spec.view).into()))
    .title(spec.title)
    .inner_size(spec.size.0, spec.size.1)
    .decorations(false)
    .transparent(true)
    .resizable(settings)
    .maximizable(settings)
    .minimizable(settings)
    .always_on_top(!settings)
    .skip_taskbar(!settings)
    .shadow(true)
    .focused(true)
    .visible(false)
    .additional_browser_args(BROWSER_ARGS);
  if settings {
    b = b.min_inner_size(560.0, 420.0).center();
  }
  if let Some(fx) = crate::material::material_effects(&crate::settings::current().material) {
    b = b.effects(fx);
  }
  let w = b.build().map_err(|e| e.to_string())?;
  SEEN.lock().unwrap().insert(label, Instant::now());
  if label == TRAY {
    crate::tray_flyout::setup_flyout(&w).map_err(|e| e.to_string())?;
  } else {
    crate::popups::setup_window(&w, label);
  }
  crate::backdrop::update_targets(app);
  Ok(w)
}

/// Sets a webview's WebView2 memory target. No-op if it is already at that level.
fn set_low(w: &WebviewWindow, low: bool) {
  {
    let mut map = LOW.lock().unwrap();
    if map.get(w.label()).copied().unwrap_or(false) == low {
      return;
    }
    map.insert(w.label().to_string(), low);
  }
  let _ = w.with_webview(move |pw| {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
      COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, ICoreWebView2_19,
    };
    use windows::core::Interface;
    unsafe {
      let Ok(core) = pw.controller().CoreWebView2() else { return };
      let Ok(v19) = core.cast::<ICoreWebView2_19>() else { return };
      let level =
        if low { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL };
      let _ = v19.SetMemoryUsageTargetLevel(level);
    }
  });
}

/// Call right before showing a popup: back to the normal memory target.
pub fn normal(w: &WebviewWindow) {
  set_low(w, false);
}

/// Every few seconds: hidden popups go to the low memory target, popups hidden longer than
/// their grace period are destroyed.
pub fn start(app: &AppHandle) {
  let app = app.clone();
  let _ = std::thread::Builder::new().name("choc-lazy-reaper".into()).spawn(move || {
    loop {
      std::thread::sleep(Duration::from_secs(3));
      let now = Instant::now();
      let mut destroyed = false;
      for label in std::iter::once(LAUNCHER).chain(SPECS.iter().map(|s| s.label)) {
        let Some(w) = app.get_webview_window(label) else { continue };
        if crate::popups::is_shown(label) {
          SEEN.lock().unwrap().insert(label, now);
          continue;
        }
        if label != LAUNCHER && CREATING.lock().unwrap().contains(label) {
          continue;
        }
        let seen = *SEEN.lock().unwrap().entry(label).or_insert(now);
        if label != LAUNCHER && now - seen >= grace(label) {
          SEEN.lock().unwrap().remove(label);
          LOW.lock().unwrap().remove(label);
          if label == SETTINGS {
            crate::popups::forget_settings_hwnd();
          }
          if let Err(e) = w.destroy() {
            log::warn!("destroying {label} failed: {e}");
          }
          destroyed = true;
        } else if now - seen >= Duration::from_secs(2) {
          set_low(&w, true);
        }
      }
      if destroyed {
        crate::backdrop::update_targets(&app);
      }
    }
  });
}
