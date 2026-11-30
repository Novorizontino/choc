import { useRef, type WheelEvent } from 'react'
import { shell, type Settings } from '../shell'
import { run } from '../util'
import { useStatus, formatDuration, signalBars } from '../quick/useStatus'
import { BatteryLevelIcon, EthernetIcon, GlobeOffIcon, SpeakerWavesIcon, WifiBarsIcon } from '../icons'

/** Wi-Fi / volume / battery icons; one button that opens the quick settings. */
export function StatusGroup({ settings, vertical }: { settings: Settings; vertical: boolean }) {
  const { net, battery, volume, setVolume } = useStatus()
  const btn = useRef<HTMLButtonElement>(null)
  const wheelAt = useRef(0)

  const open = () => {
    if (!settings.replaceQuickSettings) return run(shell.openQuickSettings)
    const r = btn.current?.getBoundingClientRect()
    run(() => shell.toggleQuickSettings(r ? Math.round(vertical ? r.top + r.height / 2 : r.left + r.width / 2) : 0))
  }

  // Wheel over the speaker: volume +-2%.
  const onWheel = (e: WheelEvent) => {
    const now = Date.now()
    if (now - wheelAt.current < 40) return
    wheelAt.current = now
    const level = Math.min(1, Math.max(0, Math.round((volume.level + (e.deltaY < 0 ? 0.02 : -0.02)) * 100) / 100))
    setVolume({ ...volume, level })
    run(() => shell.setVolume(level))
  }

  const pct = Math.round(volume.level * 100)
  const silent = volume.muted || pct === 0
  const waves = pct === 0 ? 0 : pct < 34 ? 1 : pct < 67 ? 2 : 3

  let netIcon
  let netTip: string
  if (net.kind === 'ethernet') {
    netIcon = net.internet ? <EthernetIcon /> : <WifiBarsIcon bars={0} warn />
    netTip = net.internet ? 'Ethernet' : 'Ethernet, sem internet'
  } else if (net.kind === 'wifi') {
    netIcon = <WifiBarsIcon bars={signalBars(net.signal)} warn={!net.internet} />
    netTip = `${net.ssid ?? 'Wi-Fi'}${net.internet ? '' : ' (sem internet)'}`
  } else {
    netIcon = <GlobeOffIcon />
    netTip = 'Desconectado'
  }

  let batTip = ''
  if (battery.present) {
    batTip = `Bateria ${battery.percent}%`
    if (battery.charging) batTip += ', carregando'
    else if (battery.pluggedIn) batTip += ', conectada'
    else if (battery.secondsLeft) batTip += `, ${formatDuration(battery.secondsLeft)} restantes`
  }
  const tip = [netTip, `Volume ${volume.muted ? 'silenciado' : pct + '%'}`, batTip].filter(Boolean).join('\n')

  return (
    <button type="button" ref={btn} className="gbtn sys" aria-label="Configurações rápidas" title={tip} onClick={open}>
      {netIcon}
      <span className="sys__spk" onWheel={onWheel}>
        <SpeakerWavesIcon waves={waves} muted={silent} />
      </span>
      {battery.present && (
        <span className="sys__bat">
          <BatteryLevelIcon
            percent={battery.percent}
            charging={battery.charging}
            low={battery.percent < 20 && !battery.charging}
          />
          {settings.showBatteryPercent && <span className="sys__pct">{battery.percent}%</span>}
        </span>
      )}
    </button>
  )
}
