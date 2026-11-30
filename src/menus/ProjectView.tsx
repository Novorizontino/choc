import { useRef, useState, type ReactNode } from 'react'
import { shell, type DisplayMode } from '../shell'
import { isTauri, run } from '../util'
import { mockDisplayCount, mockDisplayMode } from '../mock'
import { usePanelEnter } from '../usePanelEnter'
import { useGlassPointer } from '../useGlassPointer'
import { useSettings } from '../settings/useSettings'
import { hideMenu, useMenu } from './useMenu'

const Mon = ({ children }: { children: ReactNode }) => (
  <svg width="46" height="34" viewBox="0 0 46 34" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    {children}
  </svg>
)

const MODES: { mode: DisplayMode; label: string; multi: boolean; glyph: ReactNode }[] = [
  {
    mode: 'internal',
    label: 'Somente tela do PC',
    multi: false,
    glyph: (
      <Mon>
        <rect x="9" y="4" width="28" height="19" rx="2.5" />
        <path d="M16 29h14M23 23v6" />
      </Mon>
    ),
  },
  {
    mode: 'clone',
    label: 'Duplicar',
    multi: true,
    glyph: (
      <Mon>
        <rect x="3" y="7" width="23" height="16" rx="2.5" />
        <rect x="20" y="3" width="23" height="16" rx="2.5" opacity=".7" />
        <path d="M9 29h11" />
      </Mon>
    ),
  },
  {
    mode: 'extend',
    label: 'Estender',
    multi: true,
    glyph: (
      <Mon>
        <rect x="2" y="6" width="19" height="16" rx="2.5" />
        <rect x="25" y="6" width="19" height="16" rx="2.5" />
        <path d="M6 28h11M29 28h11" />
      </Mon>
    ),
  },
  {
    mode: 'external',
    label: 'Somente segunda tela',
    multi: true,
    glyph: (
      <Mon>
        <rect x="9" y="4" width="28" height="19" rx="2.5" strokeDasharray="3 3" opacity=".55" />
        <rect x="14" y="9" width="18" height="12" rx="2" fill="currentColor" opacity=".3" />
        <path d="M16 29h14M23 23v6" />
      </Mon>
    ),
  },
]

export function ProjectView() {
  useSettings()
  const panelRef = useRef<HTMLDivElement>(null)
  useGlassPointer(panelRef)
  usePanelEnter(panelRef)
  const [current, setCurrent] = useState<DisplayMode>(isTauri ? 'internal' : mockDisplayMode)
  const [count, setCount] = useState(isTauri ? 1 : mockDisplayCount)
  const single = count < 2

  const choose = (i: number) => {
    const m = MODES[i]
    if (single && m.multi) return
    run(() => shell.setDisplayMode(m.mode))
    hideMenu('project')
  }

  const [sel, setSel] = useMenu({
    label: 'project',
    count: MODES.length,
    cols: 2,
    onActivate: choose,
    refresh: () => {
      if (!isTauri) return
      shell.getDisplayMode().then(setCurrent).catch(console.error)
      shell.getDisplayCount().then(setCount).catch(console.error)
    },
    initialSel: () => Math.max(0, MODES.findIndex((m) => m.mode === current)),
  })

  return (
    <div className="menu menu--project glass panel" ref={panelRef}>
      <h1 className="menu__title">Projetar</h1>
      <div className="ptiles" role="listbox" aria-label="Modo de exibição">
        {MODES.map((m, i) => {
          const disabled = single && m.multi
          return (
            <button
              key={m.mode}
              type="button"
              role="option"
              className="ptile"
              aria-selected={i === sel}
              aria-current={m.mode === current || undefined}
              data-current={m.mode === current || undefined}
              disabled={disabled}
              onMouseMove={() => !disabled && i !== sel && setSel(i)}
              onClick={() => choose(i)}
            >
              {m.glyph}
              <span>{m.label}</span>
            </button>
          )
        })}
      </div>
      {single && <p className="menu__note">Só uma tela conectada</p>}
    </div>
  )
}
