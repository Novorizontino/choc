import type { ButtonHTMLAttributes } from 'react'
import type { AppGroup } from '../useAppGroups'
import { useIcon } from '../iconCache'

interface Props extends ButtonHTMLAttributes<HTMLButtonElement> {
  group: AppGroup
  dragging?: boolean
  shifted?: boolean
}

function groupTooltip(g: AppGroup): string {
  if (!g.running) return g.name
  if (g.windows.length === 1) return g.windows[0].title || g.name
  return `${g.name} (${g.windows.length} janelas)`
}

/** One app button: icon + running/active indicator. Events are wired by AppStrip. */
export function AppButton({ group, dragging, shifted, ...rest }: Props) {
  const icon = useIcon(group.iconKey)
  return (
    <button
      type="button"
      className={group.active ? 'gbtn app glass--gel' : 'gbtn app'}
      aria-label={group.name}
      title={groupTooltip(group)}
      data-running={group.running}
      data-active={group.active}
      data-multi={group.windows.length > 1}
      data-dragging={dragging || undefined}
      data-shifted={shifted || undefined}
      {...rest}
    >
      {icon ? <img src={icon} alt="" draggable={false} /> : <span className="app__ph" />}
      <span className="app__ind" />
    </button>
  )
}
