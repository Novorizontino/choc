import { useEffect, useState } from 'react'
import { events, shell } from '../shell'
import { isTauri, listenSafe, run } from '../util'
import { TaskbarIcon } from '../icons'

/** Hides / shows the native Windows taskbar. */
export function TaskbarToggle() {
  const [hidden, setHidden] = useState(false)

  useEffect(() => {
    if (!isTauri) return
    shell.getWindowsTaskbarHidden().then(setHidden).catch(console.error)
    return listenSafe(() => events.onTaskbarHiddenChanged(setHidden))
  }, [])

  const label = hidden ? 'Mostrar barra do Windows' : 'Ocultar barra do Windows'
  return (
    <button
      type="button"
      className="gbtn tb-toggle"
      aria-label={label}
      aria-pressed={hidden}
      title={label}
      onClick={() => {
        if (!isTauri) setHidden(!hidden)
        run(() => shell.setWindowsTaskbarHidden(!hidden).then(setHidden))
      }}
    >
      <TaskbarIcon hidden={hidden} />
    </button>
  )
}
