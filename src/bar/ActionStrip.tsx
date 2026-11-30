import { useEffect, useRef } from 'react'
import { events, shell, type PinnedApp } from '../shell'
import { listenSafe, run } from '../util'
import { launchTarget, type AppGroup } from '../useAppGroups'
import { useIcon } from '../iconCache'
import { CloseIcon, PinIcon, PlusIcon } from '../icons'

interface Props {
  group: AppGroup
  onClose: () => void
  onPinnedChange: (p: PinnedApp[]) => void
}

/**
 * Inline "context menu". The bar window is only 40px tall, so a drop-down menu
 * cannot exist: the app strip is temporarily replaced by this row of chips.
 * Dismissed by Escape, a pointer press outside, the window losing focus, the
 * foreground app changing, or 8 s without use. The bar is WS_EX_NOACTIVATE, so it
 * rarely has focus: blur/Escape alone would leave the strip stuck open.
 */
export function ActionStrip({ group, onClose, onPinnedChange }: Props) {
  const ref = useRef<HTMLDivElement>(null)
  const icon = useIcon(group.iconKey)

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === 'Escape' && onClose()
    const onDown = (e: PointerEvent) => {
      if (!ref.current?.contains(e.target as Node)) onClose()
    }
    window.addEventListener('keydown', onKey)
    window.addEventListener('pointerdown', onDown, true)
    window.addEventListener('blur', onClose)
    const idle = window.setTimeout(onClose, 8000)
    // Close when another app comes to the foreground (not on mere title changes).
    let activeHwnd: number | undefined
    const offFg = listenSafe(() =>
      events.onWindowsChanged((ws) => {
        const now = ws.find((w) => w.isActive)?.hwnd ?? 0
        if (activeHwnd === undefined) activeHwnd = now
        else if (now !== activeHwnd) onClose()
      }),
    )
    return () => {
      window.clearTimeout(idle)
      offFg()
      window.removeEventListener('keydown', onKey)
      window.removeEventListener('pointerdown', onDown, true)
      window.removeEventListener('blur', onClose)
    }
  }, [onClose])

  const { pinned, windows } = group
  const act = (fn: () => void) => () => {
    fn()
    onClose()
  }

  return (
    <div className="actions" ref={ref} role="menu" aria-label={`Ações de ${group.name}`}>
      <span className="actions__who">
        {icon ? <img src={icon} alt="" /> : <span className="app__ph" />}
        <span>{group.name}</span>
      </span>

      {pinned ? (
        <button
          type="button"
          role="menuitem"
          className="chip"
          title="Desafixar"
          autoFocus
          onClick={act(() => run(() => shell.unpin(pinned.id).then(onPinnedChange)))}
        >
          <PinIcon /> Desafixar
        </button>
      ) : (
        <button
          type="button"
          role="menuitem"
          className="chip"
          title="Fixar"
          autoFocus
          onClick={act(() => run(() => shell.pinWindowApp(windows[0].hwnd).then(onPinnedChange)))}
        >
          <PinIcon /> Fixar
        </button>
      )}

      <button
        type="button"
        role="menuitem"
        className="chip"
        title="Nova janela"
        onClick={act(() => {
          const target = launchTarget(group)
          if (target) run(() => shell.launch(target))
        })}
      >
        <PlusIcon /> Nova janela
      </button>

      {windows.length > 0 && (
        <button
          type="button"
          role="menuitem"
          className="chip chip--danger"
          title={windows.length > 1 ? 'Fechar todas' : 'Fechar janela'}
          onClick={act(() => windows.forEach((w) => run(() => shell.closeWindow(w.hwnd))))}
        >
          <CloseIcon /> {windows.length > 1 ? 'Fechar todas' : 'Fechar janela'}
        </button>
      )}

      <button type="button" className="chip chip--icon" aria-label="Cancelar" title="Cancelar" onClick={onClose}>
        <CloseIcon />
      </button>
    </div>
  )
}
