import type { ReactNode } from 'react'

interface Props<T extends string> {
  value: T
  options: { value: T; label: ReactNode; title?: string }[]
  onChange: (v: T) => void
  label: string
}

/** Radio-group segmented control with arrow-key navigation. */
export function Segmented<T extends string>({ value, options, onChange, label }: Props<T>) {
  const onKey = (e: React.KeyboardEvent) => {
    const i = options.findIndex((o) => o.value === value)
    const d = e.key === 'ArrowRight' || e.key === 'ArrowDown' ? 1 : e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? -1 : 0
    if (!d) return
    e.preventDefault()
    onChange(options[(i + d + options.length) % options.length].value)
  }
  return (
    <div className="row row--stack">
      <span className="row__label" id={`g-${label}`}>
        {label}
      </span>
      <div className="seg" role="radiogroup" aria-labelledby={`g-${label}`} onKeyDown={onKey}>
        {options.map((o) => (
          <button
            key={o.value}
            type="button"
            role="radio"
            aria-checked={o.value === value}
            tabIndex={o.value === value ? 0 : -1}
            className="seg__opt"
            title={o.title}
            onClick={() => onChange(o.value)}
          >
            {o.label}
          </button>
        ))}
      </div>
    </div>
  )
}
