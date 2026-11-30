import { useEffect, useMemo, useRef, useState } from 'react'
import { events, shell, type CastDevice } from '../shell'
import { isTauri, listenSafe, run } from '../util'
import { mockCastDevices } from '../mock'
import { usePanelEnter } from '../usePanelEnter'
import { useGlassPointer } from '../useGlassPointer'
import { useSettings } from '../settings/useSettings'
import { SystemGlyph } from '../launcher/SystemGlyph'
import { CheckIcon } from '../icons'
import { hideMenu, useMenu } from './useMenu'

const SEARCH_MS = 10_000

export function CastView() {
  useSettings()
  const panelRef = useRef<HTMLDivElement>(null)
  useGlassPointer(panelRef)
  usePanelEnter(panelRef)
  const [devices, setDevices] = useState<CastDevice[]>(isTauri ? [] : mockCastDevices)
  const [searching, setSearching] = useState(true)
  const timer = useRef(0)

  const startSearch = () => {
    setSearching(true)
    window.clearTimeout(timer.current)
    timer.current = window.setTimeout(() => setSearching(false), SEARCH_MS)
  }
  useEffect(() => {
    const off = listenSafe(() => events.onCastDevicesChanged(setDevices))
    return () => {
      off()
      window.clearTimeout(timer.current)
    }
  }, [])

  const groups = useMemo(
    () => [
      { title: 'Telas sem fio', items: devices.filter((d) => d.kind === 'display') },
      { title: 'Áudio', items: devices.filter((d) => d.kind === 'audio') },
    ],
    [devices],
  )
  const flat = useMemo(() => groups.flatMap((g) => g.items), [groups])

  const toggle = (d: CastDevice) => {
    if (d.connected) run(() => shell.disconnectCastDevice(d.id))
    else {
      run(() => shell.connectCastDevice(d.id))
      if (!d.canConnect) hideMenu('cast')
    }
  }

  const [sel, setSel] = useMenu({
    label: 'cast',
    count: flat.length,
    onActivate: (i) => flat[i] && toggle(flat[i]),
    refresh: () => {
      startSearch()
      if (isTauri) shell.getCastDevices().then(setDevices).catch(console.error)
    },
  })

  let idx = 0
  return (
    <div className="menu menu--cast glass panel" ref={panelRef}>
      <header className="menu__head">
        <h1 className="menu__title">Transmitir</h1>
        {searching && (
          <span className="menu__search" role="status">
            <span className="spin" aria-hidden="true" />
            Procurando dispositivos…
          </span>
        )}
      </header>
      <div className="menu__list" role="listbox" aria-label="Dispositivos">
        {groups.map(
          (g) =>
            g.items.length > 0 && (
              <section key={g.title}>
                <h2 className="menu__sec">{g.title}</h2>
                {g.items.map((d) => {
                  const i = idx++
                  return (
                    <div
                      key={d.id}
                      role="option"
                      className="mrow"
                      aria-selected={i === sel}
                      onMouseMove={() => i !== sel && setSel(i)}
                      onClick={() => toggle(d)}
                    >
                      <SystemGlyph glyph={d.kind === 'display' ? 'display' : 'sound'} />
                      <span className="mrow__text">
                        <span className="mrow__label">{d.name}</span>
                        {d.connected && (
                          <span className="mbadge">
                            <CheckIcon /> Conectado
                          </span>
                        )}
                      </span>
                      <span className="mrow__act">{d.connected ? 'Desconectar' : d.canConnect ? 'Conectar' : 'Abrir no Windows'}</span>
                    </div>
                  )
                })}
              </section>
            ),
        )}
        {flat.length === 0 && !searching && <p className="menu__empty">Nenhum dispositivo encontrado</p>}
      </div>
      <footer className="menu__foot">
        <button
          type="button"
          className="mlink"
          onClick={() => {
            run(() => shell.launch('ms-settings:bluetooth'))
            hideMenu('cast')
          }}
        >
          Configurações de Bluetooth e dispositivos
        </button>
      </footer>
    </div>
  )
}
