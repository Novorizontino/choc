import type { Settings } from '../shell'

/** Same defaults as the backend; used outside Tauri and until the first get_settings returns. */
export const defaultSettings: Settings = {
  accent: '#3b82f6',
  tintOpacity: 0.22,
  accentTint: 0.6,
  material: 'none',
  gelRefraction: 0.5,
  gelBlur: 0.4,
  theme: 'auto',
  barHeight: 40,
  appAlignment: 'center',
  showSearchButton: true,
  showTaskViewButton: true,
  showTaskbarToggle: true,
  clock24h: true,
  clockSeconds: false,
  showDate: true,
  replaceStartMenu: true,
  replaceSearch: true,
  replaceNotifications: true,
  webSearch: 'google',
  replaceQuickSettings: true,
  showBatteryPercent: true,
}
