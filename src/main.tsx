import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import '@fontsource-variable/geist'
import './glass.css'
import './ui/controls.css'
import './bar/bar.css'
import './tray.css'
import './settings/settings.css'
import './launcher/launcher.css'
import './center/center.css'
import './quick/quick.css'
import './menus/menus.css'
import { GlassFilters } from './GlassFilters'
import { GelBackdrop } from './GelBackdrop'
import { Bar } from './bar/Bar'
import { TrayView } from './TrayView'
import { SettingsView } from './settings/SettingsView'
import { LauncherView } from './launcher/LauncherView'
import { CenterView } from './center/CenterView'
import { QuickView } from './quick/QuickView'
import { ProjectView } from './menus/ProjectView'
import { CastView } from './menus/CastView'
import { ClipboardView } from './menus/ClipboardView'
import { PowerMenuView } from './menus/PowerMenuView'

const view = new URLSearchParams(location.search).get('view')

// Gel refraction (SVG filter in backdrop-filter) only works in Chromium (WebView2).
if (/Chrome|Edg/.test(navigator.userAgent)) document.documentElement.classList.add('refract')

// We render our own menus: suppress the webview's default one.
window.addEventListener('contextmenu', (e) => e.preventDefault())

const screens: Record<string, () => React.JSX.Element> = {
  tray: () => <TrayView />,
  settings: () => <SettingsView />,
  launcher: () => <LauncherView />,
  center: () => <CenterView />,
  quick: () => <QuickView />,
  project: () => <ProjectView />,
  cast: () => <CastView />,
  clipboard: () => <ClipboardView />,
  powermenu: () => <PowerMenuView />,
}
const Screen = screens[view ?? ''] ?? (() => <Bar />)

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <GlassFilters />
    <GelBackdrop />
    <Screen />
  </StrictMode>,
)
