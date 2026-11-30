import { useCallback, useEffect, useRef, useState } from 'react'
import { events, shell } from '../shell'
import { listenSafe, run } from '../util'

export type MenuLabel = 'project' | 'cast' | 'clipboard' | 'powermenu'

export const hideMenu = (label: MenuLabel) => run(() => shell.hideMenu(label))

interface Opts {
  label: MenuLabel
  /** Number of selectable entries. */
  count: number
  /** Columns when the entries form a grid (arrows left/right move by one, up/down by cols). */
  cols?: number
  onActivate: (index: number) => void
  onDelete?: (index: number) => void
  /** Called on mount and every time the backend shows the menu. */
  refresh: () => void
  /** Selection after refresh (default 0). */
  initialSel?: () => number
}

/** Shared behaviour of the four small menus: Esc closes, arrows + Enter, refresh on show. */
export function useMenu({ label, count, cols = 1, onActivate, onDelete, refresh, initialSel }: Opts) {
  const [sel, setSel] = useState(0)
  const live = useRef({ count, cols, onActivate, onDelete, refresh, initialSel, sel })
  useEffect(() => {
    live.current = { count, cols, onActivate, onDelete, refresh, initialSel, sel }
  })

  const shown = useCallback(() => {
    live.current.refresh()
    setSel(live.current.initialSel?.() ?? 0)
  }, [])

  useEffect(() => {
    shown()
    return listenSafe(() => events.onMenuShown(shown))
  }, [shown])

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const { count: n, cols: c, sel: cur } = live.current
      const move = (d: number) => {
        e.preventDefault()
        if (n > 0) setSel((((cur + d) % n) + n) % n)
      }
      switch (e.key) {
        case 'Escape':
          e.preventDefault()
          hideMenu(label)
          break
        case 'ArrowDown':
          move(c)
          break
        case 'ArrowUp':
          move(-c)
          break
        case 'ArrowRight':
          if (c > 1) move(1)
          break
        case 'ArrowLeft':
          if (c > 1) move(-1)
          break
        case 'Enter':
        case ' ':
          if ((e.target as HTMLElement | null)?.closest('button, a, input')) break
          e.preventDefault()
          if (n > 0) live.current.onActivate(cur)
          break
        case 'Delete':
          if (live.current.onDelete && n > 0) {
            e.preventDefault()
            live.current.onDelete(cur)
          }
          break
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [label])

  return [sel, setSel] as const
}
