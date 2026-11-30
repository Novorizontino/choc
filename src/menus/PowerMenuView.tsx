import { useMemo, useRef, useState } from 'react'
import { shell, type PowerAction } from '../shell'
import { run } from '../util'
import { usePanelEnter } from '../usePanelEnter'
import { useGlassPointer } from '../useGlassPointer'
import { useSettings } from '../settings/useSettings'
import { ChevronRightIcon } from '../icons'
import { SystemGlyph } from '../launcher/SystemGlyph'
import { runSysAction, systemItemById, type SysGlyph } from '../launcher/systemItems'
import { hideMenu, useMenu } from './useMenu'

interface Entry {
  id: string
  label: string
  glyph: SysGlyph
  /** Separator line above. */
  sep?: boolean
  admin?: boolean
  expand?: boolean
  indent?: boolean
  go: () => void
}

const sys = (id: string, label?: string, sep?: boolean): Entry => {
  const it = systemItemById(id)
  return { id, label: label ?? it.name, glyph: it.glyph, sep, admin: it.admin, go: () => runSysAction(it.action) }
}
const power = (action: PowerAction, label: string, glyph: SysGlyph, first?: boolean): Entry => ({
  id: action,
  label,
  glyph,
  indent: true,
  sep: first,
  go: () => run(() => shell.power(action)),
})

export function PowerMenuView() {
  useSettings()
  const panelRef = useRef<HTMLDivElement>(null)
  useGlassPointer(panelRef)
  usePanelEnter(panelRef)
  const [open, setOpen] = useState(false)

  const entries = useMemo<Entry[]>(() => {
    const list: Entry[] = [
      sys('apps', 'Aplicativos instalados'),
      sys('power', 'Opções de energia'),
      sys('eventvwr'),
      sys('about', 'Sistema'),
      sys('devmgmt'),
      sys('network', 'Conexões de rede'),
      sys('diskmgmt'),
      sys('compmgmt'),
      sys('wt', undefined, true),
      sys('wt-admin'),
      sys('taskmgr', undefined, true),
      { id: 'settings', label: 'Configurações', glyph: 'gear', go: () => run(() => shell.launch('ms-settings:')) },
      {
        id: 'explorer',
        label: 'Explorador de Arquivos',
        glyph: 'folder',
        go: () => run(() => shell.runCommand('explorer.exe', null, false)),
      },
      { id: 'search', label: 'Pesquisar', glyph: 'search', go: () => run(() => shell.toggleLauncher('search')) },
      sys('run', undefined, false),
      { id: 'shutdown-menu', label: 'Desligar ou sair', glyph: 'power', sep: true, expand: true, go: () => {} },
    ]
    if (open)
      list.push(
        power('lock', 'Bloquear', 'lock', true),
        power('signout', 'Sair', 'user'),
        power('sleep', 'Suspender', 'clock'),
        power('shutdown', 'Desligar', 'power'),
        power('restart', 'Reiniciar', 'update'),
      )
    list.push({ id: 'desktop', label: 'Área de trabalho', glyph: 'display', sep: true, go: () => run(shell.showDesktop) })
    return list
  }, [open])

  const activate = (i: number) => {
    const e = entries[i]
    if (!e) return
    if (e.expand) {
      setOpen((o) => !o)
      return
    }
    e.go()
    hideMenu('powermenu')
  }

  const [sel, setSel] = useMenu({
    label: 'powermenu',
    count: entries.length,
    onActivate: activate,
    refresh: () => setOpen(false),
  })

  return (
    <div className="menu menu--power glass panel" ref={panelRef}>
      <div className="menu__list menu__list--tight" role="menu" aria-label="Menu rápido">
        {entries.map((e, i) => (
          <div key={e.id}>
            {e.sep && <div className="msep" role="separator" />}
            <div
              role="menuitem"
              className={`prow${e.indent ? ' prow--sub' : ''}`}
              aria-selected={i === sel}
              aria-expanded={e.expand ? open : undefined}
              onMouseMove={() => i !== sel && setSel(i)}
              onClick={() => activate(i)}
            >
              <SystemGlyph glyph={e.glyph} />
              <span className="prow__label">{e.label}</span>
              {e.admin && <span className="lbadge">Admin</span>}
              {e.expand && (
                <span className={`prow__chev${open ? ' prow__chev--open' : ''}`}>
                  <ChevronRightIcon />
                </span>
              )}
            </div>
          </div>
        ))}
      </div>
    </div>
  )
}
