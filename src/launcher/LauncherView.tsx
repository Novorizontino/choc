import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from 'react'
import { events, shell, type FileItem, type LaunchItem, type PinnedApp } from '../shell'
import { isTauri, listenSafe, run } from '../util'
import { mockApps, mockFiles, mockPinned } from '../mock'
import { useGlassPointer } from '../useGlassPointer'
import { useSettings } from '../settings/useSettings'
import { FileIcon, FolderIcon, GearIcon, GlobeIcon, PowerIcon, SearchIcon } from '../icons'
import { LazyIcon } from './LazyIcon'
import { SystemGlyph } from './SystemGlyph'
import { matchSystem, runSysAction } from './systemItems'
import { POWER_ACTIONS, matchActions, norm, rank, shortPath, webUrl, type ActionId } from './search'

interface Entry {
  id: string
  label: string
  sub?: string
  badge?: string
  icon: ReactNode
  /** reveal = Ctrl+Enter */
  activate: (reveal: boolean) => void
}
interface Section {
  title: string
  entries: Entry[]
  /** Group by first letter (the "all apps" list). */
  letters?: boolean
  tiles?: boolean
}

const letterOf = (name: string) => {
  const c = norm(name)[0] ?? '#'
  return /[a-z]/.test(c) ? c.toUpperCase() : '#'
}

export function LauncherView() {
  const settings = useSettings()
  const panelRef = useRef<HTMLDivElement>(null)
  const inputRef = useRef<HTMLInputElement>(null)
  const listRef = useRef<HTMLDivElement>(null)
  useGlassPointer(panelRef)

  const [mode, setMode] = useState<'apps' | 'search'>('search')
  const [query, setQuery] = useState('')
  const [apps, setApps] = useState<LaunchItem[]>(isTauri ? [] : mockApps)
  const [pinned, setPinned] = useState<PinnedApp[]>(isTauri ? [] : mockPinned)
  const [files, setFiles] = useState<FileItem[]>([])
  const [sel, setSel] = useState(0)
  const [powerOpen, setPowerOpen] = useState(false)

  const hide = useCallback(() => run(shell.hideLauncher), [])
  const launch = useCallback(
    (target: string) => {
      run(() => shell.launch(target))
      hide()
    },
    [hide],
  )

  // data
  const load = useCallback(() => {
    if (!isTauri) return
    shell.listApps().then(setApps).catch(console.error)
    shell.getPinned().then(setPinned).catch(console.error)
  }, [])
  useEffect(() => {
    load()
    return listenSafe(() => events.onPinnedChanged(setPinned))
  }, [load])

  // each time the backend shows the launcher: fresh query, focus, refreshed data
  const reset = useCallback(
    (m: 'apps' | 'search') => {
      setMode(m)
      setQuery('')
      setFiles([])
      setSel(0)
      setPowerOpen(false)
      listRef.current?.scrollTo({ top: 0 })
      inputRef.current?.focus()
      load()
    },
    [load],
  )
  useEffect(() => {
    inputRef.current?.focus()
    const onFocus = () => inputRef.current?.focus()
    window.addEventListener('focus', onFocus)
    const off = listenSafe(() => events.onLauncherShown(reset))
    return () => {
      window.removeEventListener('focus', onFocus)
      off()
    }
  }, [reset])

  // files, debounced
  const q = query.trim()
  useEffect(() => {
    if (!q) return
    let alive = true
    const t = window.setTimeout(() => {
      const res = isTauri
        ? shell.searchFiles(q, 8)
        : Promise.resolve(mockFiles.filter((f) => norm(f.name).includes(norm(q))).slice(0, 8))
      res.then((r) => alive && setFiles(r)).catch(() => alive && setFiles([]))
    }, 200)
    return () => {
      alive = false
      window.clearTimeout(t)
    }
  }, [q])

  const sections = useMemo<Section[]>(() => {
    const appEntry = (a: LaunchItem): Entry => ({
      id: `app:${a.id}`,
      label: a.name,
      icon: <LazyIcon iconKey={a.iconKey} />,
      activate: () => launch(a.target),
    })
    if (!q) {
      return [
        {
          title: 'Fixados',
          tiles: true,
          entries: pinned.map((p) => ({
            id: `pin:${p.id}`,
            label: p.name,
            icon: <LazyIcon iconKey={p.iconKey} />,
            activate: () => launch(p.target),
          })),
        },
        { title: 'Todos os apps', letters: true, entries: apps.map(appEntry) },
      ].filter((s) => s.entries.length > 0)
    }
    const out: Section[] = []
    const matchedApps = rank(apps, q, (a) => a.name, 8)
    if (matchedApps.length) out.push({ title: 'Apps', entries: matchedApps.map(appEntry) })
    const matchedSys = matchSystem(q, 6)
    if (matchedSys.length)
      out.push({
        title: 'Configurações',
        entries: matchedSys.map((it) => ({
          id: `sys:${it.id}`,
          label: it.name,
          badge: it.admin ? 'Admin' : undefined,
          icon: (
            <span className="licon">
              <SystemGlyph glyph={it.glyph} />
            </span>
          ),
          activate: () => {
            runSysAction(it.action)
            hide()
          },
        })),
      })
    const matchedFiles = files.slice(0, 8)
    if (matchedFiles.length)
      out.push({
        title: 'Arquivos',
        entries: matchedFiles.map((f) => ({
          id: `file:${f.path}`,
          label: f.name,
          sub: shortPath(f.path),
          icon: <LazyIcon iconKey={f.iconKey} fallback={f.isDir ? <FolderIcon /> : <FileIcon />} />,
          activate: (reveal) => {
            if (reveal) run(() => shell.revealPath(f.path))
            else run(() => shell.launch(f.path))
            hide()
          },
        })),
      })
    const acts = matchActions(q)
    if (acts.length)
      out.push({
        title: 'Ações',
        entries: acts.map((a) => ({
          id: `act:${a.id}`,
          label: a.label,
          icon: a.id === 'settings' || a.id === 'winsettings' ? <GearIcon /> : <PowerIcon />,
          activate: () => runAction(a.id, hide),
        })),
      })
    out.push({
      title: 'Web',
      entries: [
        {
          id: 'web',
          label: `Pesquisar na web: ${q}`,
          icon: <GlobeIcon />,
          activate: () => launch(webUrl(settings.webSearch, q)),
        },
      ],
    })
    return out
  }, [q, apps, pinned, files, settings.webSearch, launch, hide])

  const flat = useMemo(() => sections.flatMap((s) => s.entries), [sections])
  const pinnedCount = !q && sections[0]?.tiles ? sections[0].entries.length : 0
  const cur = Math.min(sel, Math.max(0, flat.length - 1))

  useEffect(() => {
    listRef.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' })
  }, [cur, sections])

  const onKey = (e: KeyboardEvent) => {
    const n = flat.length
    switch (e.key) {
      case 'ArrowDown':
        e.preventDefault()
        setSel((cur + 1) % Math.max(n, 1))
        break
      case 'ArrowUp':
        e.preventDefault()
        setSel((cur - 1 + n) % Math.max(n, 1))
        break
      case 'ArrowRight':
      case 'ArrowLeft':
        if (cur < pinnedCount) {
          e.preventDefault()
          const d = e.key === 'ArrowRight' ? 1 : -1
          setSel((cur + d + pinnedCount) % pinnedCount)
        }
        break
      case 'Enter':
        e.preventDefault()
        flat[cur]?.activate(e.ctrlKey)
        break
      case 'Escape':
        e.preventDefault()
        if (powerOpen) setPowerOpen(false)
        else if (query) {
          setQuery('')
          setSel(0)
        }
        else hide()
        break
    }
  }

  let counter = 0
  return (
    <div className="launcher glass panel" ref={panelRef} onKeyDown={onKey}>
      <div className="launcher__search">
        <SearchIcon />
        <input
          ref={inputRef}
          autoFocus
          type="text"
          role="combobox"
          aria-expanded="true"
          aria-controls="lq-list"
          aria-activedescendant={flat[cur] ? `lq-${cur}` : undefined}
          aria-label="Pesquisar"
          spellCheck={false}
          autoComplete="off"
          placeholder={mode === 'search' ? 'Pesquisar apps, arquivos e web' : 'Digite para pesquisar ou escolha um app'}
          value={query}
          onChange={(e) => {
            setQuery(e.target.value)
            setSel(0)
          }}
        />
      </div>

      <div className="launcher__list" id="lq-list" role="listbox" ref={listRef}>
        {sections.map((s) => {
          let lastLetter = ''
          return (
            <section key={s.title} className="lsec" aria-label={s.title}>
              <h2>{s.title}</h2>
              <div className={s.tiles ? 'tiles' : undefined}>
                {s.entries.map((en) => {
                  const idx = counter++
                  const letter = s.letters ? letterOf(en.label) : ''
                  const header = s.letters && letter !== lastLetter
                  lastLetter = letter || lastLetter
                  return (
                    <Fragment key={en.id}>
                      {header && <div className="lletter">{letter}</div>}
                      <div
                        id={`lq-${idx}`}
                        role="option"
                        aria-selected={idx === cur}
                        className={s.tiles ? 'tile' : 'lrow'}
                        title={en.label}
                        onMouseMove={() => idx !== cur && setSel(idx)}
                        onClick={(e) => en.activate(e.ctrlKey)}
                      >
                        {en.icon}
                        <span className="lrow__text">
                          <span className="lrow__label">{en.label}</span>
                          {en.sub && <span className="lrow__sub">{en.sub}</span>}
                        </span>
                        {en.badge && <span className="lbadge">{en.badge}</span>}
                      </div>
                    </Fragment>
                  )
                })}
              </div>
            </section>
          )
        })}
      </div>

      <footer className="launcher__foot">
        {powerOpen ? (
          <div className="powerrow" role="group" aria-label="Energia">
            {POWER_ACTIONS.slice(0, 4).map((a) => (
              <button key={a.id} type="button" className="chip" onClick={() => runAction(a.id, hide)}>
                {a.label}
              </button>
            ))}
          </div>
        ) : (
          <div className="hints" aria-hidden="true">
            <span>
              <kbd>↵</kbd> abrir
            </span>
            <span>
              <kbd>Ctrl ↵</kbd> mostrar na pasta
            </span>
            <span>
              <kbd>Esc</kbd> fechar
            </span>
          </div>
        )}
        <div className="foot__btns">
          <button
            type="button"
            className="gbtn"
            aria-label="Energia"
            title="Energia"
            aria-expanded={powerOpen}
            onClick={() => setPowerOpen(!powerOpen)}
          >
            <PowerIcon />
          </button>
          <button
            type="button"
            className="gbtn"
            aria-label="Configurações do Choc"
            title="Configurações do Choc"
            onClick={() => {
              run(shell.openSettings)
              hide()
            }}
          >
            <GearIcon />
          </button>
        </div>
      </footer>
    </div>
  )
}

function runAction(id: ActionId, hide: () => void) {
  if (id === 'settings') run(shell.openSettings)
  else if (id === 'winsettings') run(() => shell.launch('ms-settings:'))
  else run(() => shell.power(id))
  hide()
}
