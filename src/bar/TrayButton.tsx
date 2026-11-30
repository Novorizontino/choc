import { useRef } from 'react'
import { shell } from '../shell'
import { run } from '../util'
import { ChevronUpIcon } from '../icons'

/** Chevron that toggles the tray flyout, centered under this button. */
export function TrayButton() {
  const ref = useRef<HTMLButtonElement>(null)
  return (
    <button
      ref={ref}
      type="button"
      className="gbtn tray-btn"
      aria-label="Mostrar ícones ocultos"
      title="Ícones ocultos"
      onClick={() => {
        const r = ref.current!.getBoundingClientRect()
        run(() => shell.toggleTrayFlyout(r.left + r.width / 2))
      }}
    >
      <ChevronUpIcon style={{ transform: 'rotate(180deg)' }} />
    </button>
  )
}
