interface Props {
  value: number
  min: number
  max: number
  step?: number
  onChange: (v: number) => void
  label: string
  /** Text shown at the right, e.g. "35%". */
  display: string
  hint?: string
}

export function Slider({ value, min, max, step = 1, onChange, label, display, hint }: Props) {
  const pct = ((value - min) / (max - min)) * 100
  return (
    <div className="row row--stack">
      <div className="row__head">
        <div className="row__text">
          <label className="row__label" htmlFor={`s-${label}`}>
            {label}
          </label>
          {hint && <span className="row__hint">{hint}</span>}
        </div>
        <output className="row__value" htmlFor={`s-${label}`}>
          {display}
        </output>
      </div>
      <input
        id={`s-${label}`}
        type="range"
        className="range"
        min={min}
        max={max}
        step={step}
        value={value}
        style={{ '--pct': `${pct}%` } as React.CSSProperties}
        onChange={(e) => onChange(Number(e.target.value))}
      />
    </div>
  )
}
