// Contract between the React UI and the Rust shell backend (src-tauri).
// Every command and event the backend exposes is typed here; the UI calls
// only these wrappers. Rust structs use #[serde(rename_all = "camelCase")].
import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow'

/** A top-level window that would appear on the Windows taskbar. */
export interface AppWindow {
  hwnd: number
  title: string
  /** Full lowercase path of the process executable. */
  exe: string
  /** Grouping key: AppUserModelID when the window has one, else `exe`. */
  appId: string
  /** Display name of the app (file description or exe name). */
  appName: string
  /** Key for getIcon(). */
  iconKey: string
  isActive: boolean
  isMinimized: boolean
}

/** An app pinned to the bar. */
export interface PinnedApp {
  /** Stable id (uuid-ish string). */
  id: string
  name: string
  /** What launch() runs: an exe path, a .lnk path or `shell:AppsFolder\<AUMID>`. */
  target: string
  /** Matches AppWindow.appId (AUMID or lowercase exe path) to group running windows. */
  appId: string
  iconKey: string
  /** Lowercase exe path of the app, '' if unknown. Also used to match running windows. */
  exe: string
}

/** An icon in the notification area, collected by the backend's tray host. */
export interface TrayIcon {
  /** `${hwnd}:${uid}` or the item GUID. */
  id: string
  tooltip: string
  /** PNG data URL. */
  icon: string
}

/** User settings, stored by the backend (settings.json) and broadcast to every window. */
export interface Settings {
  /** Characteristic colour, hex `#rrggbb`. Drives the accent and the tint of the glass. */
  accent: string
  /** Opacity of the bar's own colour layer over the native material, 0..1. */
  tintOpacity: number
  /** How strongly the accent colours the glass, 0..1 (0 = neutral grey glass). */
  accentTint: number
  /** Native window material behind the webview. 'none' = fully transparent.
   *  'gel' = no native material; the backend streams a capture of what is behind each Choc
   *  window (`backdrop` event) and the UI refracts and blurs it like the Novorizontino gel.
   *  While 'gel' is on, Choc windows are excluded from screen capture (screenshots, OBS). */
  material: 'acrylic' | 'mica' | 'blur' | 'none' | 'gel'
  /** Gel refraction strength, 0..1 (displacement of the backdrop). */
  gelRefraction: number
  /** Gel blur, 0..1 (0 = sharp, 1 = heavily frosted). */
  gelBlur: number
  theme: 'auto' | 'dark' | 'light'
  /** Bar height in logical px, 32..56. The backend re-docks the AppBar when it changes. */
  barHeight: number
  appAlignment: 'left' | 'center'
  showSearchButton: boolean
  showTaskViewButton: boolean
  showTaskbarToggle: boolean
  clock24h: boolean
  clockSeconds: boolean
  showDate: boolean
  /** The Windows key (pressed alone) opens Choc's launcher instead of Start. */
  replaceStartMenu: boolean
  /** Win+S opens Choc's launcher in search mode. */
  replaceSearch: boolean
  /** Win+N and the clock open Choc's notification center. */
  replaceNotifications: boolean
  webSearch: 'google' | 'bing' | 'duckduckgo'
  /** Win+A and the bar's status icons open Choc's quick settings instead of Windows'. */
  replaceQuickSettings: boolean
  /** Show the battery percentage next to the battery icon on the bar. */
  showBatteryPercent: boolean
  /** Win+P opens Choc's display-mode menu (PC only / duplicate / extend / second only). */
  replaceProjectMenu: boolean
  /** Win+X opens Choc's power-user menu. */
  replacePowerMenu: boolean
  /** Win+K opens Choc's cast / connect menu. */
  replaceCastMenu: boolean
  /** Win+V opens Choc's clipboard history. */
  replaceClipboard: boolean
  /** Screen edge the bar docks to. Left/right make a vertical bar whose width is barHeight. */
  barPosition: 'top' | 'bottom' | 'left' | 'right'
  /** Show a bar on every monitor (secondary bars are windows 'bar-1', 'bar-2', ... created at
   *  runtime with url index.html?view=bar&secondary=1). Popups open on the monitor of the bar
   *  they were opened from. */
  barAllMonitors: boolean
  /** The bar reserves no screen space and slides out of view; touching the edge with the mouse
   *  brings it back (see events.onBarReveal). */
  barAutoHide: boolean
}

/** A newer Choc release (from the public releases repo). */
export interface UpdateInfo {
  version: string
  currentVersion: string
  notes: string | null
  date: string | null
}

/** Windows display topology (what Win+P switches). */
export type DisplayMode = 'internal' | 'clone' | 'extend' | 'external'

export interface CastDevice {
  id: string
  name: string
  /** Wireless display (Miracast) or Bluetooth/wireless audio. */
  kind: 'display' | 'audio'
  connected: boolean
  /** The backend can connect/disconnect it itself; when false the UI offers the system flow. */
  canConnect: boolean
}

export interface ClipboardItem {
  id: string
  kind: 'text' | 'image' | 'other'
  /** Text content (trimmed to ~2000 chars), or null. */
  text: string | null
  /** PNG/JPEG data URL thumbnail for images, or null. */
  image: string | null
  /** ISO 8601. */
  time: string
}

export interface ClipboardHistory {
  /** Windows' clipboard history setting is on (Settings > System > Clipboard). */
  enabled: boolean
  items: ClipboardItem[]
}

export interface NetworkStatus {
  /** What carries the internet connection right now. */
  kind: 'wifi' | 'ethernet' | 'none'
  /** Connected Wi-Fi network name, or null. */
  ssid: string | null
  /** Wi-Fi signal 0..100 (0 when not on Wi-Fi). */
  signal: number
  /** A Wi-Fi adapter exists. */
  wifiAvailable: boolean
  /** The Wi-Fi radio is on. */
  wifiEnabled: boolean
  /** The connection reaches the internet (not just the local network). */
  internet: boolean
}

export interface WifiNetwork {
  ssid: string
  /** 0..100 */
  signal: number
  secured: boolean
  connected: boolean
  /** Windows already has a saved profile for it (connect needs no password). */
  known: boolean
}

export interface BatteryStatus {
  /** False on desktops: hide the battery UI. */
  present: boolean
  /** 0..100 */
  percent: number
  charging: boolean
  pluggedIn: boolean
  /** Estimated seconds left on battery, or null if unknown / plugged in. */
  secondsLeft: number | null
  saver: boolean
}

export interface AudioDevice {
  id: string
  name: string
  isDefault: boolean
}

export interface BluetoothStatus {
  available: boolean
  enabled: boolean
}

export type PowerMode = 'efficiency' | 'balanced' | 'performance'

/** An installed app (from shell:AppsFolder: Win32 + Store apps). */
export interface LaunchItem {
  /** Parsing name inside AppsFolder (AUMID or path). Stable id. */
  id: string
  name: string
  /** For launch(): `shell:AppsFolder\<id>`. */
  target: string
  iconKey: string
}

export interface FileItem {
  name: string
  path: string
  /** Folder or file. */
  isDir: boolean
  iconKey: string
}

export type NotificationAccess = 'allowed' | 'denied' | 'unspecified' | 'unavailable'

export interface Notification {
  id: number
  appName: string
  /** PNG data URL of the app logo, or null. */
  appIcon: string | null
  title: string
  body: string
  /** ISO 8601 creation time. */
  time: string
}

export interface MediaInfo {
  title: string
  artist: string
  /** Source app display name. */
  app: string
  playing: boolean
  /** Album art as data URL, or null. */
  thumbnail: string | null
}

export interface VolumeInfo {
  /** 0..1 */
  level: number
  muted: boolean
}

export type PowerAction = 'shutdown' | 'restart' | 'sleep' | 'lock' | 'signout'

/** What is behind one Choc window, for the gel material. */
export interface Backdrop {
  /** JPEG data URL of the screen area under the window (may be downscaled). */
  image: string
  /** Logical size of the window it covers (draw the image stretched to this). */
  width: number
  height: number
}

export type TrayButton = 'left' | 'right' | 'double' | 'middle'

export const shell = {
  // windows
  getWindows: () => invoke<AppWindow[]>('get_windows'),
  /** Restores and focuses; if it is already the active window, minimizes it. */
  toggleWindow: (hwnd: number) => invoke<void>('toggle_window', { hwnd }),
  focusWindow: (hwnd: number) => invoke<void>('focus_window', { hwnd }),
  minimizeWindow: (hwnd: number) => invoke<void>('minimize_window', { hwnd }),
  closeWindow: (hwnd: number) => invoke<void>('close_window', { hwnd }),
  /** Starts a program: exe path, .lnk or shell:AppsFolder\<AUMID>. */
  launch: (target: string) => invoke<void>('launch', { target }),

  // icons: PNG data URL, cached by the backend; null if none could be read
  getIcon: (iconKey: string) => invoke<string | null>('get_icon', { iconKey }),

  // pinned (stored by the backend; first run is seeded from the Windows taskbar pins)
  getPinned: () => invoke<PinnedApp[]>('get_pinned'),
  /** Pins the app a running window belongs to. Returns the new list. */
  pinWindowApp: (hwnd: number) => invoke<PinnedApp[]>('pin_window_app', { hwnd }),
  unpin: (id: string) => invoke<PinnedApp[]>('unpin', { id }),
  reorderPinned: (ids: string[]) => invoke<PinnedApp[]>('reorder_pinned', { ids }),

  // tray
  getTrayIcons: () => invoke<TrayIcon[]>('get_tray_icons'),
  /** x/y are screen coordinates in physical pixels (pass event.screenX * devicePixelRatio). */
  trayClick: (id: string, button: TrayButton, x: number, y: number) =>
    invoke<void>('tray_click', { id, button, x, y }),
  /** Shows the tray flyout window under the bar, horizontally centered on `anchorX`
   *  (logical px, relative to the bar window), or hides it if visible. */
  /** anchorX: position along the bar's main axis in logical px of the calling bar window (x for a
   *  horizontal bar, y for a vertical one); the backend opens the flyout next to the bar's edge
   *  on that bar's monitor. Same convention for every anchorX below. */
  toggleTrayFlyout: (anchorX: number) => invoke<void>('toggle_tray_flyout', { anchorX }),
  /** Asks the flyout window to fit its content (logical px). */
  resizeTrayFlyout: (width: number, height: number) =>
    invoke<void>('resize_tray_flyout', { width, height }),
  hideTrayFlyout: () => invoke<void>('hide_tray_flyout'),

  // system shortcuts
  openStart: () => invoke<void>('open_start'),
  openSearch: () => invoke<void>('open_search'),
  openTaskView: () => invoke<void>('open_task_view'),
  openQuickSettings: () => invoke<void>('open_quick_settings'),
  openNotifications: () => invoke<void>('open_notifications'),
  showDesktop: () => invoke<void>('show_desktop'),

  // Windows taskbar
  getWindowsTaskbarHidden: () => invoke<boolean>('get_windows_taskbar_hidden'),
  setWindowsTaskbarHidden: (hidden: boolean) =>
    invoke<boolean>('set_windows_taskbar_hidden', { hidden }),

  // settings (window label 'settings', url index.html?view=settings)
  getSettings: () => invoke<Settings>('get_settings'),
  /** Saves and applies (material, bar height) and emits settings-changed. Returns what was stored. */
  setSettings: (settings: Settings) => invoke<Settings>('set_settings', { settings }),
  openSettings: () => invoke<void>('open_settings'),

  // launcher (window label 'launcher', url index.html?view=launcher, centered, ~680x460)
  /** Shows (and focuses) or hides the launcher. mode 'search' asks the UI to focus search
   *  with an empty query; the backend emits launcher-shown with the mode each time it shows. */
  toggleLauncher: (mode: 'apps' | 'search') => invoke<void>('toggle_launcher', { mode }),
  hideLauncher: () => invoke<void>('hide_launcher'),
  /** All installed apps, sorted by name. Cached by the backend; refreshed when it changes. */
  listApps: () => invoke<LaunchItem[]>('list_apps'),
  /** Files and folders matching the query (Windows Search index), at most `limit`. */
  searchFiles: (query: string, limit: number) => invoke<FileItem[]>('search_files', { query, limit }),
  /** Opens the folder containing the path with the item selected. */
  revealPath: (path: string) => invoke<void>('reveal_path', { path }),
  power: (action: PowerAction) => invoke<void>('power', { action }),

  // notification center (window label 'center', url index.html?view=center, right edge under the bar)
  toggleNotificationCenter: () => invoke<void>('toggle_notification_center'),
  hideNotificationCenter: () => invoke<void>('hide_notification_center'),
  getNotificationAccess: () => invoke<NotificationAccess>('get_notification_access'),
  requestNotificationAccess: () => invoke<NotificationAccess>('request_notification_access'),
  getNotifications: () => invoke<Notification[]>('get_notifications'),
  dismissNotification: (id: number) => invoke<void>('dismiss_notification', { id }),
  clearNotifications: () => invoke<void>('clear_notifications'),

  // media + volume
  getMedia: () => invoke<MediaInfo | null>('get_media'),
  mediaControl: (action: 'playpause' | 'next' | 'previous') => invoke<void>('media_control', { action }),
  getVolume: () => invoke<VolumeInfo>('get_volume'),
  setVolume: (level: number) => invoke<void>('set_volume', { level }),
  setMuted: (muted: boolean) => invoke<void>('set_muted', { muted }),

  // quick settings (window label 'quick', url index.html?view=quick, under the bar, ~360x520)
  /** anchorX: logical px relative to the bar window, like toggleTrayFlyout. */
  toggleQuickSettings: (anchorX: number) => invoke<void>('toggle_quick_settings', { anchorX }),
  hideQuickSettings: () => invoke<void>('hide_quick_settings'),
  resizeQuickSettings: (width: number, height: number) =>
    invoke<void>('resize_quick_settings', { width, height }),
  getNetworkStatus: () => invoke<NetworkStatus>('get_network_status'),
  /** Triggers a scan and returns visible networks, strongest first, one entry per SSID. */
  scanWifi: () => invoke<WifiNetwork[]>('scan_wifi'),
  /** Connects using the saved profile, or creates one with `password` (WPA2/WPA3-Personal).
   *  Rejects with a pt-BR message on failure (wrong password, out of range...). */
  connectWifi: (ssid: string, password: string | null) => invoke<void>('connect_wifi', { ssid, password }),
  disconnectWifi: () => invoke<void>('disconnect_wifi'),
  setWifiEnabled: (enabled: boolean) => invoke<void>('set_wifi_enabled', { enabled }),
  getBattery: () => invoke<BatteryStatus>('get_battery'),
  getAudioDevices: () => invoke<AudioDevice[]>('get_audio_devices'),
  setDefaultAudioDevice: (id: string) => invoke<void>('set_default_audio_device', { id }),
  /** 0..1, or null when the display has no software brightness control (most desktops). */
  getBrightness: () => invoke<number | null>('get_brightness'),
  setBrightness: (level: number) => invoke<void>('set_brightness', { level }),
  getBluetooth: () => invoke<BluetoothStatus>('get_bluetooth'),
  setBluetoothEnabled: (enabled: boolean) => invoke<void>('set_bluetooth_enabled', { enabled }),
  getPowerMode: () => invoke<PowerMode>('get_power_mode'),
  setPowerMode: (mode: PowerMode) => invoke<void>('set_power_mode', { mode }),

  // Win+P display mode menu (window 'project', url index.html?view=project)
  getDisplayMode: () => invoke<DisplayMode>('get_display_mode'),
  setDisplayMode: (mode: DisplayMode) => invoke<void>('set_display_mode', { mode }),
  /** Number of connected displays (the menu can say there is only one). */
  getDisplayCount: () => invoke<number>('get_display_count'),

  // Win+K cast menu (window 'cast', url index.html?view=cast)
  /** Starts discovery while the menu is open; results stream via cast-devices-changed. */
  getCastDevices: () => invoke<CastDevice[]>('get_cast_devices'),
  connectCastDevice: (id: string) => invoke<void>('connect_cast_device', { id }),
  disconnectCastDevice: (id: string) => invoke<void>('disconnect_cast_device', { id }),

  // Win+V clipboard history (window 'clipboard', url index.html?view=clipboard)
  getClipboardHistory: () => invoke<ClipboardHistory>('get_clipboard_history'),
  /** Puts the item on the clipboard, hides the menu, gives focus back to the previous app and
   *  sends Ctrl+V to it. */
  pasteClipboardItem: (id: string) => invoke<void>('paste_clipboard_item', { id }),
  deleteClipboardItem: (id: string) => invoke<void>('delete_clipboard_item', { id }),
  clearClipboardHistory: () => invoke<void>('clear_clipboard_history'),

  // Win+X power-user menu (window 'powermenu', url index.html?view=powermenu)
  /** Runs a program/document with optional args, elevated (UAC prompt) when asked.
   *  Covers control panel items (e.g. 'appwiz.cpl'), mmc snap-ins ('devmgmt.msc'),
   *  'wt.exe', 'taskmgr.exe', 'ms-settings:...' URIs, etc. */
  runCommand: (file: string, args: string | null, elevated: boolean) =>
    invoke<void>('run_command', { file, args, elevated }),

  /** Hides any of the four menus above: 'project' | 'cast' | 'clipboard' | 'powermenu'. */
  hideMenu: (label: 'project' | 'cast' | 'clipboard' | 'powermenu') => invoke<void>('hide_menu', { label }),

  // Self-update
  /** null when Choc is up to date. */
  checkUpdate: () => invoke<UpdateInfo | null>('check_update'),
  /** Downloads and installs the update found by checkUpdate; Choc closes and reopens. */
  installUpdate: () => invoke<void>('install_update'),

  quit: () => invoke<void>('quit'),
}

export const events = {
  /** Full snapshot of open windows, emitted (debounced) whenever something changes. */
  onWindowsChanged: (cb: (w: AppWindow[]) => void): Promise<UnlistenFn> =>
    listen<AppWindow[]>('windows-changed', (e) => cb(e.payload)),
  onPinnedChanged: (cb: (p: PinnedApp[]) => void): Promise<UnlistenFn> =>
    listen<PinnedApp[]>('pinned-changed', (e) => cb(e.payload)),
  onTrayChanged: (cb: (t: TrayIcon[]) => void): Promise<UnlistenFn> =>
    listen<TrayIcon[]>('tray-changed', (e) => cb(e.payload)),
  onTaskbarHiddenChanged: (cb: (hidden: boolean) => void): Promise<UnlistenFn> =>
    listen<boolean>('taskbar-hidden-changed', (e) => cb(e.payload)),
  /** Gel material only: emitted to each visible Choc window when what is behind it changes. */
  /** Listens on the current window only (global `listen` would also get other windows' frames).
   *  The backend sends with `emit_to(<window label>, "backdrop", ..)`. */
  onBackdrop: (cb: (b: Backdrop) => void): Promise<UnlistenFn> =>
    getCurrentWebviewWindow().listen<Backdrop>('backdrop', (e) => cb(e.payload)),
  onSettingsChanged: (cb: (s: Settings) => void): Promise<UnlistenFn> =>
    listen<Settings>('settings-changed', (e) => cb(e.payload)),
  onLauncherShown: (cb: (mode: 'apps' | 'search') => void): Promise<UnlistenFn> =>
    listen<'apps' | 'search'>('launcher-shown', (e) => cb(e.payload)),
  onNotificationsChanged: (cb: (n: Notification[]) => void): Promise<UnlistenFn> =>
    listen<Notification[]>('notifications-changed', (e) => cb(e.payload)),
  onMediaChanged: (cb: (m: MediaInfo | null) => void): Promise<UnlistenFn> =>
    listen<MediaInfo | null>('media-changed', (e) => cb(e.payload)),
  onVolumeChanged: (cb: (v: VolumeInfo) => void): Promise<UnlistenFn> =>
    listen<VolumeInfo>('volume-changed', (e) => cb(e.payload)),
  onNetworkChanged: (cb: (n: NetworkStatus) => void): Promise<UnlistenFn> =>
    listen<NetworkStatus>('network-changed', (e) => cb(e.payload)),
  onBatteryChanged: (cb: (b: BatteryStatus) => void): Promise<UnlistenFn> =>
    listen<BatteryStatus>('battery-changed', (e) => cb(e.payload)),
  onAudioDevicesChanged: (cb: (d: AudioDevice[]) => void): Promise<UnlistenFn> =>
    listen<AudioDevice[]>('audio-devices-changed', (e) => cb(e.payload)),
  onBluetoothChanged: (cb: (b: BluetoothStatus) => void): Promise<UnlistenFn> =>
    listen<BluetoothStatus>('bluetooth-changed', (e) => cb(e.payload)),
  onBrightnessChanged: (cb: (level: number | null) => void): Promise<UnlistenFn> =>
    listen<number | null>('brightness-changed', (e) => cb(e.payload)),
  /** Auto-hide only, current bar window only: true when the bar must slide in (mouse at the
   *  edge, a popup of this bar open, or a key/hover keeping it), false when it must slide out.
   *  The backend keeps the window in place and click-through while hidden, so the slide is pure
   *  CSS; it waits ~250 ms after sending false before making the window click-through. */
  onBarReveal: (cb: (revealed: boolean) => void): Promise<UnlistenFn> =>
    getCurrentWebviewWindow().listen<boolean>('bar-reveal', (e) => cb(e.payload)),
  /** Sent once ~15 s after start when a newer version exists. */
  onUpdateAvailable: (cb: (u: UpdateInfo) => void): Promise<UnlistenFn> =>
    listen<UpdateInfo>('update-available', (e) => cb(e.payload)),
  onUpdateProgress: (cb: (p: { downloaded: number; total: number | null }) => void): Promise<UnlistenFn> =>
    listen<{ downloaded: number; total: number | null }>('update-progress', (e) => cb(e.payload)),
  onCastDevicesChanged: (cb: (d: CastDevice[]) => void): Promise<UnlistenFn> =>
    listen<CastDevice[]>('cast-devices-changed', (e) => cb(e.payload)),
  onClipboardChanged: (cb: (h: ClipboardHistory) => void): Promise<UnlistenFn> =>
    listen<ClipboardHistory>('clipboard-changed', (e) => cb(e.payload)),
  /** Sent to a menu window each time the backend shows it (refresh state, reset selection). */
  onMenuShown: (cb: () => void): Promise<UnlistenFn> =>
    getCurrentWebviewWindow().listen('menu-shown', () => cb()),
}
