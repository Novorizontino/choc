import { useEffect, useMemo, useState } from 'react'
import { events, shell, type Notification, type NotificationAccess } from '../shell'
import { isTauri, listenSafe, run } from '../util'
import { mockNotifications } from '../mock'
import { relativeTime } from './time'
import { BellIcon, CloseIcon } from '../icons'

function AppIcon({ src }: { src: string | null }) {
  return src ? <img src={src} alt="" draggable={false} /> : <BellIcon />
}

function Card({ n, now, leaving, onDismiss }: { n: Notification; now: Date; leaving: boolean; onDismiss: () => void }) {
  return (
    <article className="ncard" data-leaving={leaving || undefined}>
      <div className="ncard__main">
        <div className="ncard__title">{n.title}</div>
        {n.body && <p className="ncard__body">{n.body}</p>}
      </div>
      <time className="ncard__time" dateTime={n.time}>
        {relativeTime(n.time, now)}
      </time>
      <button type="button" className="ncard__x" aria-label={`Dispensar notificação de ${n.title}`} onClick={onDismiss}>
        <CloseIcon />
      </button>
    </article>
  )
}

function GroupHead({ name, icon }: { name: string; icon: string | null }) {
  return (
    <h2 className="ngroup__head">
      <AppIcon src={icon} />
      {name}
    </h2>
  )
}

/** Notifications grouped by app, with the access states of the Windows listener. */
export function NotificationList({ onCanClear }: { onCanClear: (v: boolean) => void }) {
  const [access, setAccess] = useState<NotificationAccess>(isTauri ? 'unspecified' : 'allowed')
  const [items, setItems] = useState<Notification[]>(isTauri ? [] : mockNotifications)
  const [leaving, setLeaving] = useState<Set<number>>(new Set())
  const [now, setNow] = useState(() => new Date())

  useEffect(() => {
    const t = window.setInterval(() => setNow(new Date()), 30_000)
    return () => window.clearInterval(t)
  }, [])

  useEffect(() => {
    if (!isTauri) return
    shell.getNotificationAccess().then(setAccess).catch(console.error)
    shell.getNotifications().then(setItems).catch(console.error)
    return listenSafe(() => events.onNotificationsChanged(setItems))
  }, [])

  useEffect(() => onCanClear(access === 'allowed' && items.length > 0), [access, items.length, onCanClear])

  const groups = useMemo(() => {
    const m = new Map<string, Notification[]>()
    for (const n of items) m.set(n.appName, [...(m.get(n.appName) ?? []), n])
    return [...m.entries()]
  }, [items])

  const dismiss = (id: number) => {
    setLeaving((s) => new Set(s).add(id))
    window.setTimeout(() => {
      setItems((l) => l.filter((n) => n.id !== id))
      setLeaving((s) => {
        const c = new Set(s)
        c.delete(id)
        return c
      })
      run(() => shell.dismissNotification(id))
    }, 220)
  }

  if (access === 'unavailable')
    return (
      <div className="ncard ncard--info">
        <div className="ncard__main">
          <div className="ncard__title">Notificações indisponíveis</div>
          <p className="ncard__body">O pacote do Choc ainda não está registrado no Windows, então a central não consegue ler as notificações.</p>
          <button type="button" className="chip" onClick={() => run(shell.openSettings)}>
            Abrir configurações
          </button>
        </div>
      </div>
    )

  if (access !== 'allowed')
    return (
      <div className="ncard ncard--info">
        <div className="ncard__main">
          <div className="ncard__title">Permitir acesso às notificações</div>
          <p className="ncard__body">O Choc precisa da sua permissão para mostrar as notificações do Windows aqui.</p>
          <button
            type="button"
            className="chip chip--accent"
            onClick={() => run(() => shell.requestNotificationAccess().then(setAccess))}
          >
            Permitir acesso
          </button>
        </div>
      </div>
    )

  if (groups.length === 0)
    return (
      <div className="nempty">
        <BellIcon />
        <span>Sem notificações novas</span>
      </div>
    )

  return (
    <div className="nlist">
      {groups.map(([app, list]) => (
        <section key={app} className="ngroup">
          <GroupHead name={app} icon={list[0].appIcon} />
          {list.map((n) => (
            <Card key={n.id} n={n} now={now} leaving={leaving.has(n.id)} onDismiss={() => dismiss(n.id)} />
          ))}
        </section>
      ))}
    </div>
  )
}

