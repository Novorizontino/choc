import { useEffect, useState } from 'react'
import { shell, type Settings } from '../shell'
import { run } from '../util'

type Props = Pick<Settings, 'clock24h' | 'clockSeconds' | 'showDate'> & { vertical?: boolean }

const date = (d: Date) => d.toLocaleDateString('pt-BR', { day: '2-digit', month: '2-digit', year: 'numeric' })

/** Time over date, following the clock settings. Click opens the notification center. */
export function Clock({ clock24h, clockSeconds, showDate, vertical }: Props) {
  const [now, setNow] = useState(() => new Date())
  useEffect(() => {
    let t: ReturnType<typeof setTimeout>
    const tick = () => {
      const d = new Date()
      setNow(d)
      const step = clockSeconds ? 1000 : 60_000
      const into = clockSeconds ? d.getMilliseconds() : d.getSeconds() * 1000 + d.getMilliseconds()
      t = setTimeout(tick, step - into + 30)
    }
    tick()
    return () => clearTimeout(t)
  }, [clockSeconds])

  const time = now.toLocaleTimeString('pt-BR', {
    hour: '2-digit',
    minute: '2-digit',
    second: clockSeconds ? '2-digit' : undefined,
    hour12: !clock24h,
  })

  if (vertical) {
    // narrow bar: hours over minutes over day/month
    const hh = now.toLocaleTimeString('pt-BR', { hour: '2-digit', hour12: !clock24h }).replace(/\D+/g, '')
    const mm = String(now.getMinutes()).padStart(2, '0')
    const dm = now.toLocaleDateString('pt-BR', { day: '2-digit', month: '2-digit' })
    const full = `${time}${showDate ? ', ' + date(now) : ''}`
    return (
      <button
        type="button"
        className="gbtn clock clock--v"
        title={full}
        aria-label={`${full}. Abrir central de notificações`}
        onClick={() => run(shell.openNotifications)}
      >
        <b>{hh}</b>
        <b>{mm}</b>
        {showDate && <span>{dm}</span>}
      </button>
    )
  }

  return (
    <button
      type="button"
      className="gbtn clock"
      data-compact={!showDate || undefined}
      aria-label={`${time}${showDate ? ', ' + date(now) : ''}. Abrir central de notificações`}
      onClick={() => run(shell.openNotifications)}
    >
      <b>{time}</b>
      {showDate && <span>{date(now)}</span>}
    </button>
  )
}
