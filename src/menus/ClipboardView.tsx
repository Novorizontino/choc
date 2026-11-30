import { useEffect, useRef, useState } from 'react'
import { events, shell, type ClipboardHistory, type ClipboardItem } from '../shell'
import { isTauri, listenSafe, run } from '../util'
import { mockClipboard } from '../mock'
import { usePanelEnter } from '../usePanelEnter'
import { useGlassPointer } from '../useGlassPointer'
import { useSettings } from '../settings/useSettings'
import { CloseIcon, TrashIcon } from '../icons'
import { hideMenu, useMenu } from './useMenu'

function ago(iso: string): string {
  const min = Math.max(0, Math.round((Date.now() - new Date(iso).getTime()) / 60_000))
  if (min < 1) return 'agora'
  if (min < 60) return `${min} min`
  const h = Math.round(min / 60)
  return h < 24 ? `${h} h` : `${Math.round(h / 24)} d`
}

export function ClipboardView() {
  useSettings()
  const panelRef = useRef<HTMLDivElement>(null)
  const listRef = useRef<HTMLDivElement>(null)
  useGlassPointer(panelRef)
  usePanelEnter(panelRef)
  const [hist, setHist] = useState<ClipboardHistory>(isTauri ? { enabled: true, items: [] } : mockClipboard)
  const items = hist.items

  useEffect(() => listenSafe(() => events.onClipboardChanged(setHist)), [])

  const remove = (it: ClipboardItem) => {
    setHist((h) => ({ ...h, items: h.items.filter((x) => x.id !== it.id) }))
    run(() => shell.deleteClipboardItem(it.id))
  }
  const clear = () => {
    setHist((h) => ({ ...h, items: [] }))
    run(shell.clearClipboardHistory)
  }

  const [sel, setSel] = useMenu({
    label: 'clipboard',
    count: items.length,
    onActivate: (i) => items[i] && run(() => shell.pasteClipboardItem(items[i].id)),
    onDelete: (i) => items[i] && remove(items[i]),
    refresh: () => {
      listRef.current?.scrollTo({ top: 0 })
      if (isTauri) shell.getClipboardHistory().then(setHist).catch(console.error)
    },
  })

  useEffect(() => {
    listRef.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' })
  }, [sel, items.length])

  return (
    <div className="menu menu--clip glass panel" ref={panelRef}>
      <header className="menu__head">
        <h1 className="menu__title">Área de transferência</h1>
        {hist.enabled && items.length > 0 && (
          <button type="button" className="gbtn ibtn" aria-label="Limpar tudo" title="Limpar tudo" onClick={clear}>
            <TrashIcon />
          </button>
        )}
      </header>

      {!hist.enabled ? (
        <div className="menu__empty menu__empty--col">
          <p>O histórico da área de transferência está desligado</p>
          <button
            type="button"
            className="btn btn--accent"
            onClick={() => {
              run(() => shell.launch('ms-settings:clipboard'))
              hideMenu('clipboard')
            }}
          >
            Ativar nas configurações
          </button>
        </div>
      ) : items.length === 0 ? (
        <p className="menu__empty">Nada copiado ainda</p>
      ) : (
        <div className="menu__list" role="listbox" aria-label="Histórico" ref={listRef}>
          {items.map((it, i) => (
            <div
              key={it.id}
              role="option"
              className="crow"
              aria-selected={i === sel}
              onMouseMove={() => i !== sel && setSel(i)}
              onClick={() => run(() => shell.pasteClipboardItem(it.id))}
            >
              <div className="crow__body">
                {it.kind === 'image' && it.image ? (
                  <img src={it.image} alt="Imagem copiada" draggable={false} />
                ) : it.text ? (
                  <span className="crow__text">{it.text}</span>
                ) : (
                  <span className="crow__text crow__text--dim">Conteúdo não textual</span>
                )}
                <span className="crow__time">{ago(it.time)}</span>
              </div>
              <button
                type="button"
                className="gbtn crow__del"
                aria-label="Excluir item"
                title="Excluir"
                onClick={(e) => {
                  e.stopPropagation()
                  remove(it)
                }}
              >
                <CloseIcon />
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  )
}
