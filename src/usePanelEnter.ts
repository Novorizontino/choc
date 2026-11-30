import { useEffect, type RefObject } from 'react'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { events } from './shell'
import { isTauri, listenSafe } from './util'

interface Opts {
  /** Window that stays alive when closed (settings): a plain focus is not a "show". */
  persistent?: boolean
}

/**
 * One enter animation for every popup: the panel scales .96 -> 1, fades and slides 8px in
 * from the bar's edge (direction comes from --enter-x/y, set by data-edge on <html>).
 * Replays whenever the window is shown: mount, visibilitychange to visible, window focus
 * (non-persistent windows hide on blur, so any focus is a new show), 'menu-shown' and
 * 'launcher-shown'. Persistent windows replay on focus only after they were hidden or
 * minimized. Triggers that land within 120 ms of each other collapse into one play.
 */
export function usePanelEnter(ref: RefObject<HTMLElement | null>, { persistent = false }: Opts = {}) {
  useEffect(() => {
    const el = ref.current
    if (!el) return
    let last = -1000
    let wasAway = false
    const play = () => {
      const now = performance.now()
      if (now - last < 120) return
      last = now
      el.classList.remove('panel-enter')
      void el.offsetWidth // restart the animation
      el.classList.add('panel-enter')
    }
    const onEnd = (e: AnimationEvent) => e.target === el && el.classList.remove('panel-enter')
    const onVisible = () => document.visibilityState === 'visible' && play()
    const onFocus = () => {
      if (!persistent) return play()
      if (wasAway) {
        wasAway = false
        play()
      }
    }
    const onBlur = () => {
      if (!persistent || !isTauri) return
      // after a blur, find out whether the window was hidden or minimized (vs. just unfocused)
      window.setTimeout(async () => {
        try {
          const w = getCurrentWindow()
          if (!(await w.isVisible()) || (await w.isMinimized())) wasAway = true
        } catch {
          /* not fatal: the animation just will not replay */
        }
      }, 150)
    }
    play()
    el.addEventListener('animationend', onEnd)
    document.addEventListener('visibilitychange', onVisible)
    window.addEventListener('focus', onFocus)
    window.addEventListener('blur', onBlur)
    const offs = [
      listenSafe(() => events.onMenuShown(play)),
      listenSafe(() => events.onLauncherShown(play)),
    ]
    return () => {
      el.removeEventListener('animationend', onEnd)
      document.removeEventListener('visibilitychange', onVisible)
      window.removeEventListener('focus', onFocus)
      window.removeEventListener('blur', onBlur)
      offs.forEach((o) => o())
    }
  }, [ref, persistent])
}
