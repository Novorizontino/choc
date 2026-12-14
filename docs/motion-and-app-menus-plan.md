# Plan: open/close motion everywhere and the front app's own menus (2026-12-14)

## Rules (from the research)

- Enter: 150-200 ms, decelerate `cubic-bezier(0, 0, 0, 1)`; opacity 0→1 + 6-8 px translate toward
  the final place (no scale on anything that holds an image: the software renderer scales nearest).
- Exit: ~60% of the enter (100-120 ms), accelerate `cubic-bezier(0.3, 0, 0.8, 0.15)`, opacity + small
  translate back. A close started during the enter reverses from the current value.
- Large surfaces (settings window, launcher): 220-250 ms in, 140 ms out. Pages: 200 ms crossfade +
  20 px offset. List items: 150-200 ms fade + neighbours slide; no stagger beyond ~6 items.
- High-frequency actions are instant: hover highlight, arrow keys, switching between open menus.
- Windows "Animation effects" off (SPI_GETCLIENTAREAANIMATION, re-read on WM_SETTINGCHANGE): every
  duration is 0.
- Performance: animate only opacity and position; no window resize per frame; no idle timers.
  Budget: Choc under 100 MB RAM, measured before and after.

## Phase 1: motion foundation

- `theme.slint`: tokens `enter-time`, `exit-time`, `page-time`, curves `ease-enter`, `ease-exit`,
  and `Theme.motion` (bool, false = all durations 0) set from Rust.
- Rust `motion.rs`: reads SPI_GETCLIENTAREAANIMATION at start and on WM_SETTINGCHANGE, pushes it to
  every window's Theme global.
- `popups.rs`: deferred hide. `hide_inner` sets `open=false` (the Slint exit plays), then hides the
  OS window after `exit-time` with a Timer. A pending hide is cancelled when the same popup opens
  again; another popup opening never waits for it. `has_open_on`, blur guard and focus give-back
  keep working on the logical state, not on window visibility.
- One shared `PopupSurface` Slint component with the enter/exit animation, replacing the 5
  copy-pasted enter blocks (launcher, quick, tray, center, MenuPanel).

## Phase 2: every open/close in the UI

- All popups (launcher, tray, quick, center, clipboard, cast, power, project, context menus): exit.
- Launcher power sheet (CtxSheet): exit before the `if` removes it.
- Tooltip: 400 ms show delay, fade in 120 ms, fade out 80 ms.
- Settings window: fade + 12 px rise in, fade out before hide; page switch crossfade; tour steps
  slide; welcome ↔ settings crossfade.
- Quick settings sub-pages: the leaving page slides out; expanded Wi-Fi network fades/grows.
- Notification center "Limpar tudo": cards leave one after another (short stagger).
- Bar app buttons: new button fades/grows in, closed one fades/shrinks out (via a leaving set, as
  the notification cards do). Tray icons the same. Update button fades in/out.
- Menu bar app name: short crossfade when the front app changes.

## Phase 3: menu bar behavior

- Title shows pressed while its menu is open (`open` on MenuTitle, set from Rust).
- Click the open title again: closes (exit animation).
- While a menu is open, hovering another title switches to it instantly (no exit/enter replay;
  the panel jumps to the new title with a 60 ms crossfade at most).
- Esc closes; Left/Right switch menus; Up/Down/Home/End/Enter inside the menu.
- Press-drag-release: mouse down on a title, release on an item runs it.
- Click outside closes; the click is not passed through.

## Phase 4: the front window's own menus (no UI Automation: RAM, and it wakes Chromium's a11y tree)

New `native/src/app_menus.rs` producing `Menu { title, items[label, accel, enabled, checked, action] }`.

1. Curated profiles for browsers, sent as keyboard shortcuts after the foreground is back on the
   window (checked, never blind): Chrome base (menus: app name, Arquivo, Editar, Visualizar,
   Histórico, Favoritos, Guia, Janela, Ajuda), with Edge, Brave, Vivaldi, Opera and Firefox
   overrides. Settings pages open in a new tab (Ctrl+T, type the URL, Enter). PWAs fall to tier 3.
2. Real HMENU when the window has one (regedit, Notepad++, 7-Zip...): read cross-process, run with
   WM_COMMAND; WM_INITMENUPOPUP sent with a timeout on a worker thread to refresh states.
3. Fallback: today's Arquivo/Janela plus the window's system menu.

Elevated windows: items disabled (UIPI drops input). The keyboard hook ignores injected keys.
Menus need submenus (Desenvolvedor ▸), check marks and right-aligned shortcuts in the context menu.

## Order and checks

One commit per phase part; clippy + tests each time; RAM measured after phases 1, 2 and 4; manual
test list for the user at the end (can't screenshot Choc while Gel is on).
