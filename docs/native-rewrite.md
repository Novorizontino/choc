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

Cargo workspace in `src-tauri/` (renamed to `native/` in the last phase):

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

- **Keyboard hook:** no raw input registration in the Choc process (see memory: raw input
  kills the LL hook). winit registers raw input for device events, so the event loop must run
  with `DeviceEvents::Never`. If Slint can't guarantee that, the hook moves to a tiny helper
  process (`choc-hook.exe`) that talks over a pipe. Phase 0 decides.
- Taskbar restore on panic, exit and update stays exactly as it is (taskbar.rs, panic hook,
  `--restore-taskbar`).
- Popups are created once at startup and only hidden. The bar and popups are tool windows: no
  activation on the bar, always on top, DWM rounded corners on popups.
- Materials:
  - acrylic, mica and blur use `DWMWA_SYSTEMBACKDROP_TYPE` on a transparent Slint window, with
    the tint and accent drawn by Slint.
  - gel keeps the DXGI duplication (backdrop.rs) and `WDA_EXCLUDEFROMCAPTURE`, but drops the JPEG
    round trip. Raw BGRA goes to an image filter in Rust: blur, a precomputed noise displacement
    map, saturation. The filter runs at low resolution (2x to 3x downscale) and is shown
    stretched as a `slint::Image`.
- Icons are handed over as BGRA `slint::Image` with an LRU cache. No PNG data URLs.
- Launcher usage history (now in the frontend's rank.ts) moves to Rust, persisted in
  `usage.json`.

## Phases

Each phase is its own session: run `/clear` between phases, commit at the end of each.

0. **Spike (go/no-go).** A minimal Slint bar (transparent, acrylic, tool window, registered as
   an AppBar on one monitor) running alongside keyhook.rs, with one animated popup.
   - Measure Task Manager memory and fps.
   - Check whether the hook survives with `DeviceEvents::Never`.
   - Pick the renderer by memory: femtovg, skia or software.
1. **Workspace split.** Create `choc-core`, move the system modules, add the `Event` channel.
   The Tauri app still builds and works unchanged.
2. **Bar.**
   - Every element of src/bar: AppStrip with drag reorder, ActionStrip, TrayButton,
     StatusGroup (wheel sets volume), Clock, gear, TaskbarToggle.
   - The 4 edges, one bar per monitor, autohide slide, DPI changes.
3. **Launcher.** Apps and search modes, ranking, file search, keyboard navigation, web
   search, usage history.
4. **Tray flyout, quick settings (with the Wi-Fi and audio pages), notification center**
   (cards, media, volume, calendar).
5. **Menus.** Project, cast, clipboard, power menu (shared keyboard navigation).
6. **Settings window, updater, single instance, quit.**
7. **Gel material** in Rust, tuned against the web version's look.
8. **Switch.**
   - Delete src/ (React), Tauri, tauri.conf.json and webview2-com.
   - The installer and release script build the native binary, keeping the sparse-package
     identity for notifications.
   - Updater migration: the last web release installs the native one.

The full feature inventory (views, commands, events, settings) was taken from src/shell.ts and
src-tauri/src at commit time. Check it against the code at the start of each phase.
