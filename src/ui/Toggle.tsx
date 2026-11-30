interface Props {
  checked: boolean
  onChange: (v: boolean) => void
  label: string
  hint?: string
}

/** Switch row: label on the left, role="switch" button on the right. */
export function Toggle({ checked, onChange, label, hint }: Props) {
  return (
    <div className="row">
      <div className="row__text">
        <span className="row__label" id={`t-${label}`}>
          {label}
        </span>
        {hint && <span className="row__hint">{hint}</span>}
      </div>
      <button
        type="button"
        role="switch"
        aria-checked={checked}
        aria-labelledby={`t-${label}`}
        className="switch"
        onClick={() => onChange(!checked)}
      >
        <span className="switch__thumb" />
      </button>
    </div>
  )
}
