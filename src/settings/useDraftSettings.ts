import { useCallback, useEffect, useRef, useState } from 'react'
import { shell, type Settings } from '../shell'
import { isTauri } from '../util'
import { applyTheme, useSettings } from './useSettings'

/**
 * Local copy of the settings for the editor: changes show up instantly and are sent to
 * the backend right away (toggles) or after `delay` ms (sliders). Outside Tauri there is
 * no backend to echo the change, so the theme is applied from the draft.
 */
export function useDraftSettings() {
  const stored = useSettings()
  const [draft, setDraft] = useState(stored)
  const latest = useRef(draft)
  const timer = useRef<number | undefined>(undefined)

  useEffect(() => {
    if (timer.current === undefined) {
      latest.current = stored
      setDraft(stored)
    }
  }, [stored])

  useEffect(() => {
    if (!isTauri) applyTheme(draft, window.matchMedia('(prefers-color-scheme: dark)').matches)
  }, [draft])

  const update = useCallback((patch: Partial<Settings>, delay = 0) => {
    latest.current = { ...latest.current, ...patch }
    setDraft(latest.current)
    window.clearTimeout(timer.current)
    const send = () => {
      timer.current = undefined
      if (isTauri) shell.setSettings(latest.current).catch(console.error)
    }
    if (delay > 0) timer.current = window.setTimeout(send, delay)
    else {
      timer.current = undefined
      send()
    }
  }, [])

  return [draft, update] as const
}
