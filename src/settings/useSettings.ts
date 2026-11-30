import { useEffect, useState } from 'react'
import { events, shell, type Settings } from '../shell'
import { isTauri, listenSafe } from '../util'
import { defaultSettings } from './defaults'
import { lerp, onAccent, oklabL, surfaceInk } from './contrast'

const clamp01 = (n: number) => Math.min(1, Math.max(0, n))

/** Writes the settings-derived design tokens on <html>. Runs in every window. */
export function applyTheme(s: Settings, dark: boolean) {
  const root = document.documentElement
  const st = root.style
  const isDark = s.theme === 'auto' ? dark : s.theme === 'dark'
  root.dataset.theme = isDark ? 'dark' : 'light'
  root.dataset.material = s.material
  root.dataset.edge = s.barPosition
  st.colorScheme = isDark ? 'dark' : 'light'

  st.setProperty('--accent', s.accent)
  st.setProperty('--accent-strong', `color-mix(in oklch, var(--accent), ${isDark ? 'white' : 'black'} 18%)`)
  st.setProperty('--accent-soft', 'color-mix(in oklch, var(--accent) 22%, transparent)')
  st.setProperty('--accent-ink', 'color-mix(in oklch, var(--accent), black 62%)')
  const accentL = oklabL(s.accent)
  st.setProperty('--on-accent', onAccent(accentL))

  // neutral base mixed with the accent by accentTint, then made translucent by tintOpacity
  const base = isDark ? 'oklch(0.2 0.012 255)' : 'oklch(0.98 0.004 250)'
  const tinted = `color-mix(in oklch, ${base}, var(--accent) ${Math.round(clamp01(s.accentTint) * 100)}%)`
  st.setProperty('--glass-tint', `color-mix(in oklch, ${tinted} ${Math.round(clamp01(s.tintOpacity) * 100)}%, transparent)`)
  // Panels (launcher, center, quick, tray, settings) follow the same slider, a step denser
  // so their text stays readable: 0% -> 20%, 22% -> 42%, 80%+ -> 100%.
  const panel = Math.min(1, clamp01(s.tintOpacity) + 0.2)
  st.setProperty('--panel-tint', `color-mix(in oklch, ${tinted} ${Math.round(panel * 100)}%, transparent)`)
  st.setProperty('--bar-h', `${s.barHeight}px`)

  // Text contrast (see contrast.ts): bar and panels have different effective opacities.
  const baseL = isDark ? 0.2 : 0.98
  const tintL = lerp(baseL, accentL, clamp01(s.accentTint))
  const flat = s.material === 'none' || s.material === 'gel'
  const barInk = surfaceInk(clamp01(s.tintOpacity), tintL, flat)
  const panelInk = surfaceInk(panel, tintL, flat)
  st.setProperty('--text', panelInk.text)
  st.setProperty('--muted', panelInk.muted)
  st.setProperty('--line', panelInk.line)
  st.setProperty('--field-bg', panelInk.fieldBg)
  st.setProperty('--card-bg', panelInk.fieldBg)
  st.setProperty('--panel-ts', panelInk.textShadow)
  st.setProperty('--bar-text', barInk.text)
  st.setProperty('--bar-muted', barInk.muted)
  st.setProperty('--bar-line', barInk.line)
  st.setProperty('--bar-ts', barInk.textShadow)
  st.setProperty('--bar-ics', barInk.iconShadow)

  // Gel: blur radii for the CSS filter chain (blur(a) url(#choc-gel) blur(b) saturate)
  const gb = clamp01(s.gelBlur)
  st.setProperty('--gel-a', `${(gb * 3).toFixed(2)}px`)
  st.setProperty('--gel-b', `${(gb * 14).toFixed(2)}px`)
}

/**
 * Settings of the running app: loaded from the backend, kept live through
 * `settings-changed`, and applied to <html> as CSS custom properties.
 */
export function useSettings(): Settings {
  const [settings, setSettings] = useState<Settings>(defaultSettings)
  const [dark, setDark] = useState(() => window.matchMedia('(prefers-color-scheme: dark)').matches)

  useEffect(() => {
    const mq = window.matchMedia('(prefers-color-scheme: dark)')
    const on = () => setDark(mq.matches)
    mq.addEventListener('change', on)
    return () => mq.removeEventListener('change', on)
  }, [])

  useEffect(() => {
    if (!isTauri) return
    shell.getSettings().then(setSettings).catch(console.error)
    return listenSafe(() => events.onSettingsChanged(setSettings))
  }, [])

  useEffect(() => applyTheme(settings, dark), [settings, dark])
  return settings
}
