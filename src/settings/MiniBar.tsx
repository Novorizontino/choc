import type { CSSProperties } from 'react'
import type { Settings } from '../shell'
import { useIcon } from '../iconCache'
import { SearchIcon, StartIcon, TaskViewIcon } from '../icons'

function App({ k, active }: { k: string; active?: boolean }) {
  const icon = useIcon(k)
  return (
    <span className="gbtn app" data-active={active} data-running="true">
      {icon ? <img src={icon} alt="" /> : <span className="app__ph" />}
      <span className="app__ind" />
    </span>
  )
}

/** Small live preview of the bar over a colourful backdrop, to judge tint and opacity. */
export function MiniBar({ s }: { s: Settings }) {
  const vertical = s.barPosition === 'left' || s.barPosition === 'right'
  const style = { '--bar-h': `${s.barHeight}px` } as CSSProperties
  return (
    <div className="mini" aria-hidden="true" data-edge={s.barPosition}>
      <div
        className="mini__bar glass"
        style={style}
        data-align={s.appAlignment}
        data-edge={s.barPosition}
        data-v={s.barPosition === 'left' || s.barPosition === 'right' || undefined}
      >
        <span className="gbtn">
          <StartIcon />
        </span>
        {s.showSearchButton && (
          <span className="gbtn">
            <SearchIcon />
          </span>
        )}
        {s.showTaskViewButton && (
          <span className="gbtn">
            <TaskViewIcon />
          </span>
        )}
        <span className="mini__apps">
          <App k="explorer" />
          <App k="code" active />
          <App k="spotify" />
        </span>
        <span className="mini__clock">
          {vertical ? (
            <>
              <b>{s.clock24h ? '14' : '02'}</b>
              <b>32</b>
              {s.showDate && <span>29/11</span>}
            </>
          ) : (
            <>
              <b>{s.clock24h ? '14:32' : '02:32 PM'}</b>
              {s.showDate && <span>29/11/2026</span>}
            </>
          )}
        </span>
      </div>
    </div>
  )
}
