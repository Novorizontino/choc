import { useCallback, useRef, useState } from 'react'
import { shell } from '../shell'
import { run } from '../util'
import { useGlassPointer } from '../useGlassPointer'
import { useAppGroups } from '../useAppGroups'
import { useSettings } from '../settings/useSettings'
import { AppStrip } from './AppStrip'
import { ActionStrip } from './ActionStrip'
import { TrayButton } from './TrayButton'
import { Clock } from './Clock'
import { TaskbarToggle } from './TaskbarToggle'
import { StatusGroup } from './StatusGroup'
import { GearIcon, SearchIcon, StartIcon, TaskViewIcon } from '../icons'

export function Bar() {
  const settings = useSettings()
  const barRef = useRef<HTMLDivElement>(null)
  useGlassPointer(barRef)
  const { groups, setPinned } = useAppGroups()
  const [menuKey, setMenuKey] = useState<string | null>(null)
  const closeMenu = useCallback(() => setMenuKey(null), [])
  const menuGroup = menuKey ? groups.find((g) => g.key === menuKey) : undefined

  return (
    <div className="bar glass" ref={barRef} data-align={settings.appAlignment}>
      <div className="bar__side">
        <button type="button" className="gbtn" aria-label="Iniciar" title="Iniciar" onClick={() => run(shell.openStart)}>
          <StartIcon />
        </button>
        {settings.showSearchButton && (
          <button type="button" className="gbtn" aria-label="Pesquisar" title="Pesquisar" onClick={() => run(shell.openSearch)}>
            <SearchIcon />
          </button>
        )}
        {settings.showTaskViewButton && (
          <button
            type="button"
            className="gbtn"
            aria-label="Visão de tarefas"
            title="Visão de tarefas"
            onClick={() => run(shell.openTaskView)}
          >
            <TaskViewIcon />
          </button>
        )}
      </div>

      {menuGroup ? (
        <ActionStrip group={menuGroup} onClose={closeMenu} onPinnedChange={setPinned} />
      ) : (
        <AppStrip groups={groups} onMenu={setMenuKey} onPinnedChange={setPinned} />
      )}

      <div className="bar__side">
        <TrayButton />
        <StatusGroup settings={settings} />
        <Clock clock24h={settings.clock24h} clockSeconds={settings.clockSeconds} showDate={settings.showDate} />
        <button
          type="button"
          className="gbtn"
          aria-label="Configurações do Choc"
          title="Configurações do Choc"
          onClick={() => run(shell.openSettings)}
        >
          <GearIcon />
        </button>
        {settings.showTaskbarToggle && <TaskbarToggle />}
        <button
          type="button"
          className="sliver"
          aria-label="Mostrar a área de trabalho"
          title="Mostrar a área de trabalho"
          onClick={() => run(shell.showDesktop)}
        />
      </div>
    </div>
  )
}
