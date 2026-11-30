import { useState, type ReactNode } from 'react'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { isTauri } from '../util'
import { usePanelEnter } from '../usePanelEnter'
import { useGlassPointer } from '../useGlassPointer'
import { useRef } from 'react'
import { CloseIcon, MinusIcon } from '../icons'
import { useDraftSettings } from './useDraftSettings'
import { About, Appearance, BarSection, ClockSection, Notifications, Shortcuts } from './Sections'

type Id = 'appearance' | 'bar' | 'clock' | 'shortcuts' | 'notifications' | 'about'
const NAV: { id: Id; label: string }[] = [
  { id: 'appearance', label: 'Aparência' },
  { id: 'bar', label: 'Barra' },
  { id: 'clock', label: 'Relógio' },
  { id: 'shortcuts', label: 'Atalhos' },
  { id: 'notifications', label: 'Notificações' },
  { id: 'about', label: 'Sobre' },
]

const win = () => (isTauri ? getCurrentWindow() : null)

export function SettingsView() {
  const [s, set] = useDraftSettings()
  const [page, setPage] = useState<Id>('appearance')
  const ref = useRef<HTMLDivElement>(null)
  useGlassPointer(ref)
  usePanelEnter(ref, { persistent: true })

  const content: Record<Id, ReactNode> = {
    appearance: <Appearance s={s} set={set} />,
    bar: <BarSection s={s} set={set} />,
    clock: <ClockSection s={s} set={set} />,
    shortcuts: <Shortcuts s={s} set={set} />,
    notifications: <Notifications />,
    about: <About />,
  }

  return (
    <div className="settings glass panel" ref={ref}>
      <header className="settings__title" data-tauri-drag-region>
        <span data-tauri-drag-region>Configurações do Choc</span>
        <div className="settings__wc">
          <button type="button" className="gbtn" aria-label="Minimizar" title="Minimizar" onClick={() => win()?.minimize()}>
            <MinusIcon />
          </button>
          <button
            type="button"
            className="gbtn gbtn--close"
            aria-label="Fechar"
            title="Fechar"
            onClick={() => win()?.hide()}
          >
            <CloseIcon />
          </button>
        </div>
      </header>
      <div className="settings__body">
        <nav className="settings__nav" aria-label="Seções">
          {NAV.map((n) => (
            <button
              key={n.id}
              type="button"
              className="navitem"
              aria-current={page === n.id ? 'page' : undefined}
              onClick={() => setPage(n.id)}
            >
              {n.label}
            </button>
          ))}
        </nav>
        <main className="settings__page">
          <div className="settings__section" key={page}>
            <h1>{NAV.find((n) => n.id === page)!.label}</h1>
            <div className="settings__stack">{content[page]}</div>
          </div>
        </main>
      </div>
    </div>
  )
}
