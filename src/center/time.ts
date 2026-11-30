const hm = (d: Date) => d.toLocaleTimeString('pt-BR', { hour: '2-digit', minute: '2-digit' })

export function relativeTime(iso: string, now: Date): string {
  const t = new Date(iso)
  const min = Math.floor((now.getTime() - t.getTime()) / 60_000)
  if (min < 1) return 'agora'
  if (min < 60) return `há ${min} min`
  if (t.toDateString() === now.toDateString()) return `às ${hm(t)}`
  const y = new Date(now)
  y.setDate(y.getDate() - 1)
  if (t.toDateString() === y.toDateString()) return `ontem às ${hm(t)}`
  return `${t.toLocaleDateString('pt-BR', { day: '2-digit', month: '2-digit' })} às ${hm(t)}`
}

