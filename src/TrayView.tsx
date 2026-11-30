import { useEffect, useRef, useState, type MouseEvent } from 'react'
import { events, shell, type TrayButton, type TrayIcon } from './shell'
import { isTauri, listenSafe, run } from './util'
import { mockTray } from './mock'
import { usePanelEnter } from './usePanelEnter'
import { useGlassPointer } from './useGlassPointer'
import { emitTrayOpen } from './trayState'
import { useSettings } from './settings/useSettings'

const BUTTONS: Record<number, TrayButton> = { 0: 'left', 1: 'middle', 2: 'right' }

export function TrayView() {
  const panelRef = useRef<HTMLDivElement>(null)
  const contentRef = useRef<HTMLDivElement>(null)
  const [icons, setIcons] = useState<TrayIcon[]>(isTauri ? [] : mockTray)
  useGlassPointer(panelRef)
  usePanelEnter(panelRef)
  useSettings()

  useEffect(() => {
    if (!isTauri) return
    shell.getTrayIcons().then(setIcons).catch(console.error)
    return listenSafe(() => events.onTrayChanged(setIcons))
  }, [])

  // Fit the flyout window to the content, after layout and whenever it changes.
  useEffect(() => {
    const el = contentRef.current
    if (!el) return
    let last = ''
    const fit = () => {
      const w = Math.ceil(el.offsetWidth)
      const h = Math.ceil(el.offsetHeight)
      const sig = `${w}x${h}`
      if (sig === last) return
      last = sig
      run(() => shell.resizeTrayFlyout(w, h))
    }
    fit()
    const ro = new ResizeObserver(fit)
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  // Tell the bars when the flyout is open: it is focused while shown and hides on blur.
  useEffect(() => {
    if (!isTauri) return
    const open = () => void emitTrayOpen(true)
    const close = () => void emitTrayOpen(false)
    const vis = () => (document.visibilityState === 'visible' ? undefined : close())
    if (document.hasFocus()) open()
    window.addEventListener('focus', open)
    window.addEventListener('blur', close)
    document.addEventListener('visibilitychange', vis)
    return () => {
      window.removeEventListener('focus', open)
      window.removeEventListener('blur', close)
      document.removeEventListener('visibilitychange', vis)
    }
  }, [])

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === 'Escape' && run(shell.hideTrayFlyout)
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])

  // x/y are physical screen pixels
  const click = (e: MouseEvent, id: string, button: TrayButton) =>
    run(() =>
      shell.trayClick(id, button, Math.round(e.screenX * devicePixelRatio), Math.round(e.screenY * devicePixelRatio)),
    )

  return (
    <div className="tray glass" ref={panelRef}>
      <div className="tray__content" ref={contentRef}>
        {icons.length === 0 ? (
          <p className="tray__empty">Nenhum ícone na bandeja</p>
        ) : (
          <div className="tray__grid" role="group" aria-label="Ícones da bandeja">
            {icons.map((t) => (
              <button
                key={t.id}
                type="button"
                className="gbtn tray__cell"
                aria-label={t.tooltip || 'Ícone da bandeja'}
                title={t.tooltip}
                onMouseUp={(e) => {
                  const b = BUTTONS[e.button]
                  if (b) click(e, t.id, b)
                }}
                onDoubleClick={(e) => click(e, t.id, 'double')}
              >
                <img src={t.icon} alt="" draggable={false} />
              </button>
            ))}
          </div>
        )}
      </div>
    </div>
  )
}
