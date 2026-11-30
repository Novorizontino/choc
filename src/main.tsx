import { StrictMode, Suspense, lazy } from 'react'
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
const view = new URLSearchParams(location.search).get('view')

// Gel refraction (SVG filter in backdrop-filter) only works in Chromium (WebView2).
if (/Chrome|Edg/.test(navigator.userAgent)) document.documentElement.classList.add('refract')

// We render our own menus: suppress the webview's default one.
window.addEventListener('contextmenu', (e) => e.preventDefault())

// Each window loads only its own view's code (one chunk per view): less JS to parse and keep
// per webview.
const screens: Record<string, React.LazyExoticComponent<() => React.JSX.Element>> = {
  tray: lazy(() => import('./TrayView').then((m) => ({ default: m.TrayView }))),
  settings: lazy(() => import('./settings/SettingsView').then((m) => ({ default: m.SettingsView }))),
  launcher: lazy(() => import('./launcher/LauncherView').then((m) => ({ default: m.LauncherView }))),
  center: lazy(() => import('./center/CenterView').then((m) => ({ default: m.CenterView }))),
  quick: lazy(() => import('./quick/QuickView').then((m) => ({ default: m.QuickView }))),
  project: lazy(() => import('./menus/ProjectView').then((m) => ({ default: m.ProjectView }))),
  cast: lazy(() => import('./menus/CastView').then((m) => ({ default: m.CastView }))),
  clipboard: lazy(() => import('./menus/ClipboardView').then((m) => ({ default: m.ClipboardView }))),
  powermenu: lazy(() => import('./menus/PowerMenuView').then((m) => ({ default: m.PowerMenuView }))),
}
const Screen = screens[view ?? ''] ?? lazy(() => import('./bar/Bar').then((m) => ({ default: m.Bar })))

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <GlassFilters />
    <GelBackdrop />
    <Suspense fallback={null}>
      <Screen />
    </Suspense>
  </StrictMode>,
)
