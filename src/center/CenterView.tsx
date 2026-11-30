import { useEffect, useRef, useState } from 'react'
import { shell } from '../shell'
import { run } from '../util'
import { usePanelEnter } from '../usePanelEnter'
import { useGlassPointer } from '../useGlassPointer'
import { useSettings } from '../settings/useSettings'
import { NotificationList } from './NotificationList'
import { MediaCard } from './MediaCard'
import { VolumeRow } from './VolumeRow'
import { Calendar } from './Calendar'

const fullDate = (d: Date) => {
  const s = d.toLocaleDateString('pt-BR', { weekday: 'long', day: 'numeric', month: 'long' })
  return s.charAt(0).toLowerCase() + s.slice(1)
}

export function CenterView() {
  useSettings()
  const ref = useRef<HTMLDivElement>(null)
  useGlassPointer(ref)
  usePanelEnter(ref)
  const [now, setNow] = useState(() => new Date())
  const [canClear, setCanClear] = useState(false)

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === 'Escape' && run(shell.hideNotificationCenter)
    window.addEventListener('keydown', onKey)
    const t = window.setInterval(() => setNow(new Date()), 60_000)
    return () => {
      window.removeEventListener('keydown', onKey)
      window.clearInterval(t)
    }
  }, [])

  return (
    <div className="center glass panel" ref={ref}>
      <header className="center__head">
        <h1>{fullDate(now)}</h1>
        {canClear && (
          <button type="button" className="chip" onClick={() => run(shell.clearNotifications)}>
            Limpar tudo
          </button>
        )}
      </header>
      <div className="center__scroll">
        <NotificationList onCanClear={setCanClear} />
      </div>
      <div className="center__bottom">
        <MediaCard />
        <VolumeRow />
        <Calendar />
      </div>
    </div>
  )
}
