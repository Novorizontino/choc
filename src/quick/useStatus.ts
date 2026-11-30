import { useEffect, useState } from 'react'
import { events, shell, type BatteryStatus, type NetworkStatus, type VolumeInfo } from '../shell'
import { isTauri, listenSafe } from '../util'
import { mockBattery, mockNetwork, mockVolume } from '../mock'

/** Live network / battery / volume for the bar's status icons (mocked outside Tauri). */
export function useStatus() {
  const [net, setNet] = useState<NetworkStatus>(mockNetwork)
  const [battery, setBattery] = useState<BatteryStatus>(mockBattery)
  const [volume, setVolume] = useState<VolumeInfo>(mockVolume)

  useEffect(() => {
    if (!isTauri) return
    shell.getNetworkStatus().then(setNet).catch(console.error)
    shell.getBattery().then(setBattery).catch(console.error)
    shell.getVolume().then(setVolume).catch(console.error)
    const offs = [
      listenSafe(() => events.onNetworkChanged(setNet)),
      listenSafe(() => events.onBatteryChanged(setBattery)),
      listenSafe(() => events.onVolumeChanged(setVolume)),
    ]
    return () => offs.forEach((o) => o())
  }, [])

  return { net, battery, volume, setVolume }
}

/** "2 h 15 min" from seconds. */
export function formatDuration(sec: number): string {
  const m = Math.max(1, Math.round(sec / 60))
  const h = Math.floor(m / 60)
  const r = m % 60
  if (h === 0) return `${r} min`
  return r === 0 ? `${h} h` : `${h} h ${r} min`
}

export const signalBars = (signal: number) => (signal <= 0 ? 0 : signal >= 75 ? 4 : signal >= 50 ? 3 : signal >= 25 ? 2 : 1)
