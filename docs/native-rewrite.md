# Native rewrite: Rust + Slint

Decided 2026-11-30. The React/WebView2 UI goes away and is replaced by Slint, keeping the
Rust system code.

Why: WebView2 costs about 160 MB (Task Manager, gel material) even after every trim. The trims
(software rendering, popups built on first use) made the animations slow and the popups slow
to open.

Targets:
- under 60 MB total in Task Manager while idle;
- 60 fps animations;
- popups open in under 50 ms (they are kept alive and only hidden).

## Architecture

Two crates (after phase 8): `core/` (`choc-core`) and `native/` (`choc-native`, path dependency on core):

- `choc-core` (lib): every UI-independent system module, moved as-is.
  - audio, brightness, power, radios, media, network, notifications, clipboard, display, cast;
  - icons, launcher, pinned, powermenu, shellexec, startguard, winrt, taskbar, windows_list,
    keyhook, tray (host part), settings (model + JSON).
  - `crate::emit(event, payload)` becomes a typed `Event` enum sent on a channel. The UI thread
    drains it with `slint::invoke_from_event_loop`.
- `choc` (bin, Slint): windows, appbar, autohide, popups, shortcuts, updater, single instance
  (named mutex), gel renderer.
  - `.slint` files live in `ui/`, one component per view, plus `ui/theme.slint` (glass tokens,
    accent, light/dark) and `ui/widgets/` (Slider, Toggle, Segmented, icon set as SVG paths).
- The Tauri app keeps building from the same `choc-core` until the native app reaches parity.
  The user keeps the installed web version in the meantime.

## Fixed rules

- **Keyboard hook:** no raw input in the Choc process: raw input kills the LL hook. winit
  registers mouse and keyboard raw input when its event loop is created.
  - Fix, verified in phase 0: call `event_loop.listen_device_events(DeviceEvents::Never)` in
    a `CustomApplicationHandler::new_events`, installed with
    `BackendSelector::with_winit_custom_application_handler` (feature `unstable-winit-030`).
  - `GetRegisteredRawInputDevices` then returns 0, and the hook survives the windows and popup
    toggles.
- **Renderer: software** (phase 0 numbers, Task Manager memory):
  - software: 4 MB, about 240 fps, popup shown in 7-13 ms;
  - femtovg: 102 MB; skia: 100-140 MB (both mostly GPU driver memory).
- **winit window quirks** (handled in native/src/dwm.rs):
  - winit re-adds the caption styles and `WS_EX_APPWINDOW` on every show: filter them in
    `WM_STYLECHANGING`;
  - with the frame extended, DWM repaints its caption over our pixels: swallow `WM_NCPAINT`
    and `WM_NCACTIVATE(lParam=-1)`.
- **Slint animations:** bindings are lazy, so an enter animation replays only if the closed
  state is evaluated before reopening. Closing uses `duration: 0ms` and Rust reads an out
  property before setting `open = true`.
- Taskbar restore on panic, exit and update stays exactly as it is (taskbar.rs, panic hook,
  `--restore-taskbar`).
- Popups are created once at startup and only hidden. The bar and popups are tool windows: no
  activation on the bar, always on top, DWM rounded corners on popups.
  - winit creates the OS window a few event-loop turns after `show`: never read the HWND right
    after `show`. popups.rs polls for it (`attach_pending`) and only then sets the corners, the
    material, the tool-window style and the gel target (reading it at once left every popup
    without any of them).
  - Slint content of popups clips to `Theme.radius-panel` (8 px, the DWM radius).
- The software renderer ignores `transform-rotation` (its `rotate` is a TODO in Slint 1.19):
  rotate by moving the path's points (the tray chevron in ui/bar/bar.slint, GearIcon in
  ui/widgets/icons.slint; src/gear_render_test.rs renders it offscreen to prove it turns).
- Context menus: `context_menu.rs` (`PopupKind::ContextMenu`, items = id + label + glyph, one
  callback with the chosen id) for menus that need their own window (an app button's right
  click); `CtxSheet` (ui/widgets/context-menu.slint) for one drawn inside a popup (the
  launcher's power menu).
- Materials:
  - acrylic, mica and blur use `DWMWA_SYSTEMBACKDROP_TYPE` on a transparent Slint window, with
    the tint and accent drawn by Slint.
  - gel keeps `WDA_EXCLUDEFROMCAPTURE` but replaces the DXGI duplication (backdrop.rs) with a GDI
    `BitBlt` of each gel window's area from the screen DC (no JPEG round trip). Why: same pixels
    (BitBlt honours the exclusion), but a D3D11 device costs ~50 MB private in the driver and
    is not given back on release (see phase 7). Raw BGRA goes to an image filter in Rust: blur,
    a precomputed noise displacement map, saturation. The filter runs at low resolution (2x to 3x downscale) and is shown
    stretched as a `slint::Image`.
- Icons are handed over as BGRA `slint::Image` with an LRU cache. No PNG data URLs.
- Launcher usage history (now in the frontend's rank.ts) moves to Rust, persisted in
  `usage.json`.

## Phases

Each phase is its own session: run `/clear` between phases, commit at the end of each.

0. **Spike (go/no-go). Done: GO** (crate `native/`). A minimal Slint bar (transparent, acrylic, tool window, registered as
   an AppBar on one monitor) running alongside keyhook.rs, with one animated popup.
   - Measure Task Manager memory and fps.
   - Check whether the hook survives with `DeviceEvents::Never`.
   - Pick the renderer by memory: femtovg, skia or software.
1. **Workspace split. Done** (`src-tauri/core`). Create `choc-core`, move the system modules, add the `Event` channel.
   - `choc_core::events::subscribe()` returns the `Event` receiver; `Event::name()`/`payload()`
     give the web event name and JSON, `target()` the window for targeted ones (clipboard).
   - `choc_core::host::install(Host {..})` takes the UI callbacks the core needs (menu shown,
     settings hwnd, appbar redock/sync/zorder/reregister); `keyhook::set_handler` takes the
     hotkey actions. `settings-changed` is still emitted by the app after applying the material.
   - The Tauri `#[tauri::command]` wrappers live in `src-tauri/src/commands.rs`.
   The Tauri app still builds and works unchanged.
2. **Bar. Done** (2a elements, 2b edges/monitors/autohide/DPI). `layout::apply_layout()` re-applies
   edge, monitors, autohide and height: the settings window (phase 6) calls it after a change.
   Not yet verified: DPI change between monitors of different DPI, monitor hot-plug.
   - Every element of src/bar: AppStrip with drag reorder, ActionStrip, TrayButton,
     StatusGroup (wheel sets volume), Clock, gear, TaskbarToggle.
   - The 4 edges, one bar per monitor, autohide slide, DPI changes.
3. **Launcher. Done** (3a engine in `native/src/launcher/`, 3b view in `launcher_view.rs` +
   `ui/launcher/`). Apps and search modes, ranking, file search, keyboard navigation, web
   search, usage history (`usage.json`).
   Not yet: scrollbar, search row fade-in, theme follow on `settings-changed`, opening on the
   clicked bar's monitor (uses the primary), browse rows not virtualized. The gear and
   "Configurações do Choc" only log until phase 6.
4. **Tray flyout, quick settings (with the Wi-Fi and audio pages), notification center**
   (cards, media, volume, calendar). **Done** (4a `popups.rs` + `tray_view.rs`, 4b
   `quick_view.rs`, 4c `center_view.rs`). New popups register with `popups::register` (see
   the doc comment in popups.rs). Not yet: page slide and dismiss animations, scrollbars,
   tray tooltips, theme follow on settings change.
5. **Menus. Done** (`native/src/menus/`, shared `Nav`). Project, cast, clipboard, power menu
   (shared keyboard navigation). Open by hotkey only (Win+P/K/V/X): the web bar has no
   buttons for them. The clipboard history now records in the native app.
6. **Settings window, updater, single instance, quit. Done** (6a `settings_view.rs`, 6b
   `updater.rs` (WinHTTP, minisign-verify), instance mutex `Local\ChocNativeInstance` and the
   one quit path `quit()` in main.rs).
7. **Gel material** in Rust, tuned against the web version's look. **Built** (`native/src/gel/`),
   not yet tuned on screen. Filter 0.5-2.7 ms/frame in release. Tuning constants in
   gel/filter.rs and gel/capture.rs.
   Capture backend, measured 2026-11-30 (release, RTX 4070 S, 1920x1080 + a second display,
   Win 11 26300): D3D11CreateDevice alone is +49 MB private (same with SINGLETHREADED, feature
   level 9_1, no BGRA flag); the first frame adds ~10 MB (full-desktop copy). Releasing the
   device frees only ~34 MB, each re-create leaks ~8-10 MB more and takes 160-210 ms (too slow
   for a popup), so releasing DXGI when idle is no fix. Windows.Graphics.Capture needs a D3D11
   device too (ruled out). GDI BitBlt: +1.4 MB, honours `WDA_EXCLUDEFROMCAPTURE` (excluded
   window: 0 of 268,800 px leaked), pixels identical to DXGI (max diff 0 on an SDR display;
   HDR not tested). BitBlt takes ~4 ms wall / 0.3-0.4 ms CPU per region, bar or popup.
   Choc with gel, private memory: DXGI ~81 MB, GDI ~16 MB (acrylic ~15 MB). CPU (one core),
   static / animated backdrop under both bars: DXGI 0.3 % / 16.7 %, GDI 0.9 % / 8.3 %
   (acrylic 0.3 %). **Decision: GDI** (gel/capture.rs). It has no dirty rects, so each window
   is polled at its frame interval (bar 33 ms, panels 66 ms) with the pixel-hash skip, and at
   a third of that rate after 15 unchanged polls; a popup gets its first frame within ~25 ms.
8. **Switch. Done** (2026-11-30, native 0.2.0). Notes:
   - `src-tauri/core` moved to `core/` (own Cargo.lock; the D3D11/DXGI features and windows-future,
     used only by the Tauri app, dropped). src/, src-tauri/, Vite, npm and webview2-com deleted.
   - `packaging/`: installer.nsi, the sparse package (AppxManifest.xml, register.ps1) and icons. The
     exe embeds the icon and the `<msix>` identity (native/res, embed-resource in build.rs). The
     installer does not register the sparse package (admin + SDK), like the web installer.
   - Installer: per user in `$LOCALAPPDATA\Choc` as `choc.exe`, same uninstall key and
     `HKCU\Software\choc\Choc` as Tauri's NSIS, so it replaces the web install in place. Closes
     Choc (quit event, then taskkill, then /F), handles `/P /UPDATE /R /ARGS`, deletes the WebView2
     profile (`%LOCALAPPDATA%\dev.choc.bar`). The uninstaller runs `--restore-taskbar` first.
   - scripts/release.ps1: version from native/Cargo.toml, `-TargetDir`, `-DryRun`. Signs with
     tools/sign (minisign =0.7.3 like the Tauri CLI, same `.sig` format), checks the result with
     the updater test `release_artifact_verifies`, writes both platform keys.
   - Not verified on screen: running the installer over the installed web 0.1.0 / 0.1.1 and the
     update from the web app.
   Original plan:
   - Delete src/ (React), Tauri, tauri.conf.json and webview2-com.
   - The installer and release script build the native binary, keeping the sparse-package
     identity for notifications.
   - Updater migration: the last web release installs the native one.
   - latest.json contract (native/src/updater.rs, phase 6b). Same endpoint
     (`updater::ENDPOINT`), same minisign key, same top-level `version` and `notes`. The native
     app reads only `platforms["windows-x86_64-native"]` (`url` to an NSIS `.exe` over https,
     `signature` = base64 of the `.sig`); the web reads only `windows-x86_64`. A release without
     the native key counts as "up to date" for the native app, so it never installs a web
     installer. From phase 8 the release script writes both keys: `windows-x86_64-native` with
     the native installer, and, in the last web release, `windows-x86_64` pointing at the native
     installer too (the migration). The native `version` in Cargo.toml must then be above the
     last web version (0.1.0 today; the native crate is 0.0.1). The installer runs with
     `/P /UPDATE /R /ARGS` like the Tauri updater in passive mode, after the shell is given back.

The full feature inventory (views, commands, events, settings) was taken from src/shell.ts and
src-tauri/src at commit time. Check it against the code at the start of each phase.
