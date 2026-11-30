import { useEffect, useMemo, useState } from 'react'
import { events, shell, type AppWindow, type PinnedApp } from './shell'
import { isTauri, listenSafe } from './util'
import { mockPinned, mockWindows } from './mock'

export interface AppGroup {
  /** Stable React key: `p:<pinId>` for pinned apps, `w:<appId>` otherwise. */
  key: string
  name: string
  iconKey: string
  pinned: PinnedApp | null
  windows: AppWindow[]
  running: boolean
  /** True if any window of the group is the foreground window. */
  active: boolean
}

/** Merges pinned apps and running windows: pinned first (in pin order), then unpinned running apps. */
export function buildGroups(pinned: PinnedApp[], windows: AppWindow[]): AppGroup[] {
  const byApp = new Map<string, AppWindow[]>()
  for (const w of windows) {
    const list = byApp.get(w.appId)
    if (list) list.push(w)
    else byApp.set(w.appId, [w])
  }
  const used = new Set<string>()
  const groups: AppGroup[] = []
  const make = (key: string, name: string, iconKey: string, p: PinnedApp | null, ws: AppWindow[]): AppGroup => ({
    key,
    name,
    iconKey,
    pinned: p,
    windows: ws,
    running: ws.length > 0,
    active: ws.some((w) => w.isActive),
  })
  // A pin owns the window groups whose appId equals its appId, or (for exe-path pins) whose
  // exe has the same file name: versioned installs run from app-1.2.3\foo.exe.
  const baseName = (s: string) => s.slice(s.lastIndexOf('\\') + 1).toLowerCase()
  const isExePath = (s: string) => /^[a-z]:\\.*\.exe$/i.test(s)
  for (const p of pinned) {
    const ws: AppWindow[] = []
    for (const [appId, list] of byApp) {
      if (used.has(appId)) continue
      const exe = list[0].exe
      const pinExe = p.exe || (isExePath(p.appId) ? p.appId : '')
      if (appId === p.appId || (pinExe && exe && baseName(exe) === baseName(pinExe))) {
        ws.push(...list)
        used.add(appId)
      }
    }
    groups.push(make(`p:${p.id}`, p.name, p.iconKey, p, ws))
  }
  for (const [appId, ws] of byApp) {
    if (used.has(appId)) continue
    groups.push(make(`w:${appId}`, ws[0].appName, ws[0].iconKey, null, ws))
  }
  return groups
}

export function useAppGroups() {
  const [pinned, setPinned] = useState<PinnedApp[]>(isTauri ? [] : mockPinned)
  const [windows, setWindows] = useState<AppWindow[]>(isTauri ? [] : mockWindows)

  useEffect(() => {
    if (!isTauri) return
    shell.getPinned().then(setPinned).catch(console.error)
    shell.getWindows().then(setWindows).catch(console.error)
    const offs = [
      listenSafe(() => events.onWindowsChanged(setWindows)),
      listenSafe(() => events.onPinnedChanged(setPinned)),
    ]
    return () => offs.forEach((f) => f())
  }, [])

  const groups = useMemo(() => buildGroups(pinned, windows), [pinned, windows])
  return { groups, setPinned }
}

/** What to run for a new instance: the pin, else the AUMID (packaged/UWP apps), else the exe. */
export function launchTarget(g: AppGroup): string | undefined {
  if (g.pinned) return g.pinned.target
  const w = g.windows[0]
  if (!w) return undefined
  const isPath = /^[a-z]:\\/i.test(w.appId) || w.appId === w.exe
  return isPath ? w.exe : `shell:AppsFolder\\${w.appId}`
}
