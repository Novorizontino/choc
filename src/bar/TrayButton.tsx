import { useEffect, useRef, useState } from 'react'
import { shell } from '../shell'
import { listenSafe, run } from '../util'
import { onTrayOpen } from '../trayState'
import { ChevronUpIcon } from '../icons'

/** Chevron that toggles the tray flyout, centered along the bar's main axis on this button.
 *  It turns 180 degrees while the flyout is open (the flyout reports that, see trayState). */
export function TrayButton({ vertical }: { vertical: boolean }) {
  const ref = useRef<HTMLButtonElement>(null)
  const [open, setOpen] = useState(false)
  useEffect(() => listenSafe(() => onTrayOpen(setOpen)), [])
  return (
    <button
      ref={ref}
      type="button"
      className="gbtn tray-btn"
      aria-label="Mostrar ícones ocultos"
      aria-expanded={open}
      title="Ícones ocultos"
      data-open={open || undefined}
      onClick={() => {
        const r = ref.current!.getBoundingClientRect()
        const anchor = vertical ? r.top + r.height / 2 : r.left + r.width / 2
        run(() => shell.toggleTrayFlyout(anchor))
      }}
    >
      <ChevronUpIcon />
    </button>
  )
}
