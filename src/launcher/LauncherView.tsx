import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from 'react'
import { events, shell, type FileItem, type LaunchItem, type PinnedApp } from '../shell'
import { isTauri, listenSafe, run } from '../util'
import { mockApps, mockFiles, mockPinned } from '../mock'
import { usePanelEnter } from '../usePanelEnter'
import { useGlassPointer } from '../useGlassPointer'
import { useSettings } from '../settings/useSettings'
import { FileIcon, FolderIcon, GearIcon, GlobeIcon, PowerIcon, SearchIcon } from '../icons'
import { LazyIcon } from './LazyIcon'
import { SystemGlyph } from './SystemGlyph'
import { SYSTEM_ITEMS, runSysAction } from './systemItems'
import { POWER_ACTIONS, SYSTEM_ACTIONS, norm, shortPath, webUrl, type ActionId } from './search'
import {
  loadHistory,
  mostUsed,
  rankAll,
  rankSelfCheck,
  recordLaunch,
  type Candidate,
  type Source,
} from './rank'

interface Entry {
  id: string
  label: string
  sub?: string
  badge?: string
  icon: ReactNode
  /** Key in the usage history; entries without one (the web row) are not recorded. */
  usageId?: string
  /** reveal = Ctrl+Enter */
  activate: (reveal: boolean) => void
}
/** A ranking candidate that builds its row only when it is shown. */
type Cand = Candidate & { make: () => Entry }

const SECTION_TITLE: Record<Source, string> = { app: 'Apps', system: 'Configurações', action: 'Ações', file: 'Arquivos' }
const SECTION_CAP: Record<Source, number> = { app: 8, system: 6, action: 4, file: 8 }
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
  useEffect(() => {
    if (import.meta.env.DEV) rankSelfCheck().forEach((m) => console.warn('[choc] rank self-check:', m))
  }, [])
  usePanelEnter(panelRef)

  const webSearch = settings.webSearch
  const [mode, setMode] = useState<'apps' | 'search'>('search')
  const [query, setQuery] = useState('')
  const [apps, setApps] = useState<LaunchItem[]>(isTauri ? [] : mockApps)
  const [pinned, setPinned] = useState<PinnedApp[]>(isTauri ? [] : mockPinned)
  const [files, setFiles] = useState<FileItem[]>([])
  const [sel, setSel] = useState(0)
  const [powerOpen, setPowerOpen] = useState(false)
  const [history, setHistory] = useState(loadHistory)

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
      setHistory(loadHistory())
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
      usageId: `app:${a.id}`,
      label: a.name,
      icon: <LazyIcon iconKey={a.iconKey} />,
      activate: () => launch(a.target),
    })
    if (!q) {
      const used = mostUsed(
        apps.map((a) => `app:${a.id}`),
        history,
      )
      const byId = new Map(apps.map((a) => [`app:${a.id}`, a]))
      return [
        {
          title: 'Mais usados',
          tiles: true,
          entries: used.map((id) => ({ ...appEntry(byId.get(id)!), id: `top:${id}` })),
        },
        {
          title: 'Fixados',
          tiles: true,
          entries: pinned.map((p) => {
            const app = apps.find((a) => a.target === p.target)
            return {
              id: `pin:${p.id}`,
              usageId: app ? `app:${app.id}` : `pin:${p.id}`,
              label: p.name,
              icon: <LazyIcon iconKey={p.iconKey} />,
              activate: () => launch(p.target),
            }
          }),
        },
        { title: 'Todos os apps', letters: true, entries: apps.map(appEntry) },
      ].filter((s) => s.entries.length > 0)
    }

    // One pool for apps, settings, actions and files; one score (see rank.ts).
    const pool: Cand[] = []
    for (const a of apps) pool.push({ id: `app:${a.id}`, name: a.name, source: 'app', make: () => appEntry(a) })
    for (const it of SYSTEM_ITEMS)
      pool.push({
        id: `sys:${it.id}`,
        name: it.name,
        source: 'system',
        keywords: it.keywords,
        minMatch: 550,
        make: () => ({
          id: `sys:${it.id}`,
          usageId: `sys:${it.id}`,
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
        }),
      })
    for (const a of SYSTEM_ACTIONS)
      pool.push({
        id: `act:${a.id}`,
        name: a.label,
        source: 'action',
        keywords: a.keywords,
        minMatch: 550,
        make: () => ({
          id: `act:${a.id}`,
          usageId: `act:${a.id}`,
          label: a.label,
          icon: a.id === 'settings' || a.id === 'winsettings' ? <GearIcon /> : <PowerIcon />,
          activate: () => runAction(a.id, hide),
        }),
      })
    for (const f of files)
      pool.push({
        id: `file:${f.path}`,
        name: f.name,
        source: 'file',
        floor: 300, // the backend matched it (maybe on the path): keep it, ranked low
        make: () => ({
          id: `file:${f.path}`,
          usageId: `file:${f.path}`,
          label: f.name,
          sub: shortPath(f.path),
          icon: <LazyIcon iconKey={f.iconKey} fallback={f.isDir ? <FolderIcon /> : <FileIcon />} />,
          activate: (reveal) => {
            if (reveal) run(() => shell.revealPath(f.path))
            else run(() => shell.launch(f.path))
            hide()
          },
        }),
      })

    const ranked = rankAll(pool, q, history)
    const out: Section[] = []
    const best = ranked[0]
    if (best) out.push({ title: 'Melhor resultado', entries: [best.item.make()] })
    // remaining results grouped by source; groups ordered by their best score
    const groups = new Map<Source, Entry[]>()
    for (const r of ranked.slice(1)) {
      const g = groups.get(r.item.source) ?? []
      if (g.length < SECTION_CAP[r.item.source]) g.push(r.item.make())
      groups.set(r.item.source, g)
    }
    for (const [source, entries] of groups) out.push({ title: SECTION_TITLE[source], entries })
    out.push({
      title: 'Web',
      entries: [
        {
          id: 'web',
          label: `Pesquisar na web: ${q}`,
          icon: <GlobeIcon />,
          activate: () => launch(webUrl(webSearch, q)),
        },
      ],
    })
    return out
  }, [q, apps, pinned, files, history, webSearch, launch, hide])

  const flat = useMemo(() => sections.flatMap((s) => s.entries), [sections])
  // arrow left/right move inside the leading tile sections (most used + pinned)
  const pinnedCount = q ? 0 : sections.reduce((n, s, i) => (s.tiles && sections.slice(0, i).every((p) => p.tiles) ? n + s.entries.length : n), 0)
  const go = (en: Entry | undefined, reveal: boolean) => {
    if (!en) return
    if (en.usageId) recordLaunch(en.usageId, q)
    en.activate(reveal)
  }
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
        go(flat[cur], e.ctrlKey)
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
    <div className="launcher glass panel" ref={panelRef} onKeyDown={onKey} data-searching={q ? '' : undefined}>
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
            <section key={s.title} className={s.title === 'Melhor resultado' ? 'lsec lsec--best' : 'lsec'} aria-label={s.title}>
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
                        onClick={(e) => go(en, e.ctrlKey)}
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
