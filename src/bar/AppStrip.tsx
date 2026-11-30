import { useRef, useState, type PointerEvent as RPointerEvent } from 'react'
import { shell, type PinnedApp } from '../shell'
import { run } from '../util'
import { launchTarget, type AppGroup } from '../useAppGroups'
import { AppButton } from './AppButton'

interface Props {
  groups: AppGroup[]
  onMenu: (key: string) => void
  onPinnedChange: (p: PinnedApp[]) => void
}

interface DragState {
  key: string
  from: number
  to: number
  dx: number
  slot: number
}

const DRAG_THRESHOLD = 5

/**
 * Click behaviour per group:
 *  - not running            -> launch the pinned target
 *  - one window             -> toggleWindow (focus / restore, or minimize if already active)
 *  - several windows        -> if one of them is active, minimize it; otherwise focus the
 *                              next window of the group (round robin, remembered per group)
 * Middle click launches a new instance. Right click opens the inline action strip.
 * Pinned buttons can be dragged horizontally to reorder (pointer events, no library).
 */
export function AppStrip({ groups, onMenu, onPinnedChange }: Props) {
  const stripRef = useRef<HTMLDivElement>(null)
  const cycle = useRef(new Map<string, number>())
  const suppressClick = useRef(false)
  const dragRef = useRef<{
    key: string
    startX: number
    from: number
    centers: number[]
    slot: number
    moved: boolean
  } | null>(null)
  const [drag, setDrag] = useState<DragState | null>(null)

  const click = (g: AppGroup) => {
    if (suppressClick.current) return
    if (!g.running) {
      if (g.pinned) run(() => shell.launch(g.pinned!.target))
      return
    }
    if (g.windows.length === 1) {
      run(() => shell.toggleWindow(g.windows[0].hwnd))
      return
    }
    const active = g.windows.find((w) => w.isActive)
    if (active) {
      run(() => shell.minimizeWindow(active.hwnd))
      return
    }
    const next = ((cycle.current.get(g.key) ?? -1) + 1) % g.windows.length
    cycle.current.set(g.key, next)
    run(() => shell.focusWindow(g.windows[next].hwnd))
  }

  const middle = (g: AppGroup) => {
    const target = launchTarget(g)
    if (target) run(() => shell.launch(target))
  }

  const pinnedCount = groups.filter((g) => g.pinned).length

  const onDown = (e: RPointerEvent<HTMLButtonElement>, g: AppGroup, index: number) => {
    if (e.button !== 0 || !g.pinned || pinnedCount < 2) return
    const els = stripRef.current?.querySelectorAll<HTMLElement>('[data-pin]') ?? []
    const rects = Array.from(els, (el) => el.getBoundingClientRect())
    if (rects.length < 2) return
    dragRef.current = {
      key: g.key,
      startX: e.clientX,
      from: index,
      centers: rects.map((r) => r.left + r.width / 2),
      slot: rects[1].left - rects[0].left,
      moved: false,
    }
    e.currentTarget.setPointerCapture(e.pointerId)
  }

  const onMove = (e: RPointerEvent<HTMLButtonElement>) => {
    const d = dragRef.current
    if (!d) return
    const dx = e.clientX - d.startX
    if (!d.moved && Math.abs(dx) < DRAG_THRESHOLD) return
    d.moved = true
    const x = d.centers[d.from] + dx
    let to = 0
    d.centers.forEach((c, i) => {
      if (Math.abs(c - x) < Math.abs(d.centers[to] - x)) to = i
    })
    setDrag({ key: d.key, from: d.from, to, dx, slot: d.slot })
  }

  const onUp = () => {
    const d = dragRef.current
    dragRef.current = null
    if (!d?.moved) return
    // the click that follows pointerup must not trigger the app
    suppressClick.current = true
    setTimeout(() => (suppressClick.current = false), 0)
    const cur = drag
    setDrag(null)
    if (!cur || cur.from === cur.to) return
    const ids = groups.filter((g) => g.pinned).map((g) => g.pinned!.id)
    const [moved] = ids.splice(cur.from, 1)
    ids.splice(cur.to, 0, moved)
    onPinnedChange(groups.filter((g) => g.pinned).map((g) => g.pinned!).sort((a, b) => ids.indexOf(a.id) - ids.indexOf(b.id)))
    run(() => shell.reorderPinned(ids).then(onPinnedChange))
  }

  const onCancel = () => {
    dragRef.current = null
    setDrag(null)
  }

  /** Visual offset while dragging: the dragged item follows the pointer, the ones it passes slide aside. */
  const transformFor = (g: AppGroup, i: number): string | undefined => {
    if (!drag || !g.pinned) return undefined
    if (g.key === drag.key) return `translateX(${drag.dx}px)`
    if (drag.from < i && i <= drag.to) return `translateX(${-drag.slot}px)`
    if (drag.to <= i && i < drag.from) return `translateX(${drag.slot}px)`
    return undefined
  }

  return (
    <div className="strip" ref={stripRef} role="toolbar" aria-label="Aplicativos">
      {groups.map((g, i) => (
        <AppButton
          key={g.key}
          group={g}
          dragging={drag?.key === g.key}
          shifted={!!drag && g.key !== drag.key}
          style={{ transform: transformFor(g, i) }}
          {...(g.pinned ? { 'data-pin': '' } : {})}
          onClick={() => click(g)}
          onMouseDown={(e) => e.button === 1 && e.preventDefault()}
          onAuxClick={(e) => e.button === 1 && middle(g)}
          onContextMenu={(e) => {
            e.preventDefault()
            onMenu(g.key)
          }}
          onPointerDown={(e) => onDown(e, g, i)}
          onPointerMove={onMove}
          onPointerUp={onUp}
          onPointerCancel={onCancel}
        />
      ))}
    </div>
  )
}
