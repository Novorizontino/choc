import { useMemo, useState } from 'react'
import { ChevronLeftIcon, ChevronRightIcon } from '../icons'

const WEEK = ['D', 'S', 'T', 'Q', 'Q', 'S', 'S']

/** Month grid, Sunday first, today in the accent colour. */
export function Calendar() {
  const [view, setView] = useState(() => {
    const d = new Date()
    return new Date(d.getFullYear(), d.getMonth(), 1)
  })
  const [today] = useState(() => new Date())

  const cells = useMemo(() => {
    const y = view.getFullYear()
    const m = view.getMonth()
    const lead = view.getDay()
    const days = new Date(y, m + 1, 0).getDate()
    return Array.from({ length: Math.ceil((lead + days) / 7) * 7 }, (_, i) => {
      const day = i - lead + 1
      return day >= 1 && day <= days ? day : 0
    })
  }, [view])

  const shift = (n: number) => setView(new Date(view.getFullYear(), view.getMonth() + n, 1))
  const label = view.toLocaleDateString('pt-BR', { month: 'long', year: 'numeric' })
  const isToday = (d: number) =>
    d === today.getDate() && view.getMonth() === today.getMonth() && view.getFullYear() === today.getFullYear()

  return (
    <section className="cal" aria-label="Calendário">
      <div className="cal__head">
        <span className="cal__title">{label}</span>
        <div>
          <button type="button" className="gbtn" aria-label="Mês anterior" onClick={() => shift(-1)}>
            <ChevronLeftIcon />
          </button>
          <button type="button" className="gbtn" aria-label="Próximo mês" onClick={() => shift(1)}>
            <ChevronRightIcon />
          </button>
        </div>
      </div>
      <div className="cal__grid" role="grid">
        {WEEK.map((w, i) => (
          <span key={i} className="cal__wd" role="columnheader">
            {w}
          </span>
        ))}
        {cells.map((d, i) => (
          <span key={i} className="cal__day" role="gridcell" data-today={(d && isToday(d)) || undefined}>
            {d || ''}
          </span>
        ))}
      </div>
    </section>
  )
}
