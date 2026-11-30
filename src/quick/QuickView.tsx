import { useCallback, useEffect, useRef, useState } from 'react'
import {
  events,
  shell,
  type AudioDevice,
  type BatteryStatus,
  type BluetoothStatus,
  type NetworkStatus,
  type PowerMode,
  type VolumeInfo,
} from '../shell'
import { isTauri, listenSafe, run } from '../util'
import {
  mockAudioDevices,
  mockBattery,
  mockBluetooth,
  mockBrightness,
  mockNetwork,
  mockPowerMode,
  mockVolume,
} from '../mock'
import { usePanelEnter } from '../usePanelEnter'
import { useGlassPointer } from '../useGlassPointer'
import { useSettings } from '../settings/useSettings'
import {
  BalanceIcon,
  BatteryLevelIcon,
  BluetoothIcon,
  BrightnessIcon,
  ChevronRightIcon,
  GearIcon,
  LeafIcon,
  MuteIcon,
  RocketIcon,
  SpeakerWavesIcon,
  WifiBarsIcon,
  GlobeOffIcon,
  EthernetIcon,
} from '../icons'
import { formatDuration, signalBars } from './useStatus'
import { useThrottled } from './useThrottled'
import { WifiPage } from './WifiPage'
import { AudioPage } from './AudioPage'

type Page = 'main' | 'wifi' | 'audio'

const MODES: PowerMode[] = ['efficiency', 'balanced', 'performance']
const MODE_LABEL: Record<PowerMode, string> = {
  efficiency: 'Eficiência',
  balanced: 'Equilibrado',
  performance: 'Desempenho',
}
const MODE_ICON = { efficiency: LeafIcon, balanced: BalanceIcon, performance: RocketIcon }

export function QuickView() {
  useSettings()
  const panelRef = useRef<HTMLDivElement>(null)
  const contentRef = useRef<HTMLDivElement>(null)
  useGlassPointer(panelRef)
  usePanelEnter(panelRef)

  const [page, setPage] = useState<Page>('main')
  const [net, setNet] = useState<NetworkStatus>(mockNetwork)
  const [bt, setBt] = useState<BluetoothStatus>(mockBluetooth)
  const [bright, setBright] = useState<number | null>(isTauri ? null : mockBrightness)
  const [mode, setMode] = useState<PowerMode>(mockPowerMode)
  const [vol, setVol] = useState<VolumeInfo>(mockVolume)
  const [battery, setBattery] = useState<BatteryStatus>(mockBattery)
  const [devices, setDevices] = useState<AudioDevice[]>(mockAudioDevices)

  const refresh = useCallback(() => {
    if (!isTauri) return
    const get = <T,>(p: Promise<T>, set: (v: T) => void) => p.then(set).catch(console.error)
    get(shell.getNetworkStatus(), setNet)
    get(shell.getBluetooth(), setBt)
    get(shell.getBrightness(), setBright)
    get(shell.getPowerMode(), setMode)
    get(shell.getVolume(), setVol)
    get(shell.getBattery(), setBattery)
    get(shell.getAudioDevices(), setDevices)
  }, [])

  useEffect(() => {
    refresh()
    const offs = [
      listenSafe(() => events.onNetworkChanged(setNet)),
      listenSafe(() => events.onBluetoothChanged(setBt)),
      listenSafe(() => events.onBrightnessChanged(setBright)),
      listenSafe(() => events.onVolumeChanged(setVol)),
      listenSafe(() => events.onBatteryChanged(setBattery)),
      listenSafe(() => events.onAudioDevicesChanged(setDevices)),
    ]
    // The backend shows and focuses the window on every toggle, and a hidden Tauri
    // window does not reliably fire visibilitychange: refresh on focus instead.
    const onShow = () => {
      setPage('main')
      refresh()
    }
    window.addEventListener('focus', onShow)
    return () => {
      offs.forEach((o) => o())
      window.removeEventListener('focus', onShow)
    }
  }, [refresh])

  // Fit the window to the content.
  useEffect(() => {
    const el = contentRef.current
    if (!el) return
    let last = ''
    const fit = () => {
      const w = Math.ceil(el.offsetWidth)
      const h = Math.ceil(el.offsetHeight)
      const sig = `${w}x${h}`
      if (sig === last) return
      last = sig
      run(() => shell.resizeQuickSettings(w, h))
    }
    fit()
    const ro = new ResizeObserver(fit)
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  // Esc: back from a sub-page, else close.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return
      if (page !== 'main') setPage('main')
      else run(shell.hideQuickSettings)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [page])

  // Move focus into the new page.
  useEffect(() => {
    contentRef.current?.querySelector<HTMLElement>('[data-autofocus]')?.focus({ preventScroll: true })
  }, [page])

  const sendVol = useThrottled((level: number) => run(() => shell.setVolume(level)))
  const sendBright = useThrottled((level: number) => run(() => shell.setBrightness(level)))

  const toggleWifi = () => {
    const enabled = !net.wifiEnabled
    setNet({ ...net, wifiEnabled: enabled })
    run(() => shell.setWifiEnabled(enabled))
  }
  const toggleBt = () => {
    const enabled = !bt.enabled
    setBt({ ...bt, enabled })
    run(() => shell.setBluetoothEnabled(enabled))
  }
  const cycleMode = () => {
    const next = MODES[(MODES.indexOf(mode) + 1) % MODES.length]
    setMode(next)
    run(() => shell.setPowerMode(next))
  }

  const pct = Math.round(vol.level * 100)
  const silent = vol.muted || pct === 0
  const waves = pct === 0 ? 0 : pct < 34 ? 1 : pct < 67 ? 2 : 3
  const ModeIcon = MODE_ICON[mode]

  const wifiLabel = net.kind === 'wifi' && net.ssid ? net.ssid : 'Wi-Fi'
  const wifiSub = !net.wifiEnabled ? 'Desativado' : net.kind === 'wifi' ? (net.internet ? 'Conectado' : 'Sem internet') : 'Desconectado'

  let batText = ''
  if (battery.present) {
    if (battery.charging) batText = 'Carregando'
    else if (battery.pluggedIn) batText = 'Conectado'
    else if (battery.secondsLeft) batText = `${formatDuration(battery.secondsLeft)} restantes`
  }

  return (
    <div className="quick glass panel" ref={panelRef}>
      <div className="quick__content" ref={contentRef}>
        {page === 'main' && (
          <div className="qpage" key="main">
            <div className="qtiles">
              {net.wifiAvailable && (
                <div className="qtile qtile--split" data-on={net.wifiEnabled}>
                  <button
                    type="button"
                    className="qtile__main"
                    role="switch"
                    aria-checked={net.wifiEnabled}
                    aria-label={`Wi-Fi: ${wifiLabel}`}
                    onClick={toggleWifi}
                    data-autofocus
                  >
                    {net.kind === 'ethernet' ? (
                      <EthernetIcon />
                    ) : net.kind === 'wifi' ? (
                      <WifiBarsIcon bars={signalBars(net.signal)} warn={!net.internet} />
                    ) : net.wifiEnabled ? (
                      <WifiBarsIcon bars={0} />
                    ) : (
                      <GlobeOffIcon />
                    )}
                    <span className="qtile__text">
                      <span className="qtile__label">{wifiLabel}</span>
                      <span className="qtile__sub">{wifiSub}</span>
                    </span>
                  </button>
                  <button type="button" className="qtile__chev" aria-label="Redes Wi-Fi" title="Redes Wi-Fi" onClick={() => setPage('wifi')}>
                    <ChevronRightIcon />
                  </button>
                </div>
              )}
              {bt.available && (
                <button
                  type="button"
                  className="qtile"
                  data-on={bt.enabled}
                  role="switch"
                  aria-checked={bt.enabled}
                  onClick={toggleBt}
                >
                  <BluetoothIcon />
                  <span className="qtile__text">
                    <span className="qtile__label">Bluetooth</span>
                    <span className="qtile__sub">{bt.enabled ? 'Ativado' : 'Desativado'}</span>
                  </span>
                </button>
              )}
              <button
                type="button"
                className="qtile"
                data-on={mode !== 'balanced'}
                aria-label={`Modo de energia: ${MODE_LABEL[mode]}. Alternar`}
                onClick={cycleMode}
              >
                <ModeIcon />
                <span className="qtile__text">
                  <span className="qtile__label">{MODE_LABEL[mode]}</span>
                  <span className="qtile__sub">Modo de energia</span>
                </span>
              </button>
            </div>

            {bright !== null && (
              <div className="qslider">
                <span className="qslider__ico" aria-hidden="true">
                  <BrightnessIcon />
                </span>
                <input
                  type="range"
                  className="range"
                  min={0}
                  max={100}
                  value={Math.round(bright * 100)}
                  aria-label="Brilho"
                  style={{ '--pct': `${Math.round(bright * 100)}%` } as React.CSSProperties}
                  onChange={(e) => {
                    const level = Number(e.target.value) / 100
                    setBright(level)
                    sendBright(level)
                  }}
                />
                <output className="qslider__n">{Math.round(bright * 100)}</output>
              </div>
            )}

            <div className="qslider">
              <button
                type="button"
                className="gbtn qslider__btn"
                aria-label={vol.muted ? 'Ativar som' : 'Silenciar'}
                aria-pressed={vol.muted}
                onClick={() => {
                  setVol({ ...vol, muted: !vol.muted })
                  run(() => shell.setMuted(!vol.muted))
                }}
              >
                {vol.muted ? <MuteIcon /> : <SpeakerWavesIcon waves={waves} />}
              </button>
              <input
                type="range"
                className="range"
                min={0}
                max={100}
                value={pct}
                aria-label="Volume"
                style={{ '--pct': `${silent ? 0 : pct}%` } as React.CSSProperties}
                onChange={(e) => {
                  const level = Number(e.target.value) / 100
                  setVol({ ...vol, level })
                  sendVol(level)
                }}
              />
              <output className="qslider__n">{pct}</output>
              <button
                type="button"
                className="gbtn qslider__btn"
                aria-label="Dispositivo de saída de áudio"
                title="Dispositivo de saída de áudio"
                onClick={() => setPage('audio')}
              >
                <ChevronRightIcon />
              </button>
            </div>

            <footer className="qfoot">
              {battery.present ? (
                <div className="qfoot__bat">
                  <BatteryLevelIcon percent={battery.percent} charging={battery.charging} low={battery.percent < 20 && !battery.charging} />
                  <span className="qfoot__pct">{battery.percent}%</span>
                  {batText && <span className="qfoot__sub">{batText}</span>}
                </div>
              ) : (
                <span />
              )}
              <button
                type="button"
                className="gbtn qfoot__gear"
                aria-label="Configurações do Windows"
                title="Configurações do Windows"
                onClick={() => {
                  run(() => shell.launch('ms-settings:'))
                  run(shell.hideQuickSettings)
                }}
              >
                <GearIcon />
              </button>
            </footer>
          </div>
        )}

        {page === 'wifi' && <WifiPage net={net} onNet={setNet} onBack={() => setPage('main')} />}
        {page === 'audio' && <AudioPage devices={devices} onDevices={setDevices} onBack={() => setPage('main')} />}
      </div>
    </div>
  )
}
