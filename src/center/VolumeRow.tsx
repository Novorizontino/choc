import { useEffect, useRef, useState } from 'react'
import { events, shell, type VolumeInfo } from '../shell'
import { isTauri, listenSafe, run } from '../util'
import { mockVolume } from '../mock'
import { MuteIcon, SpeakerIcon } from '../icons'

/** Speaker toggle (mute) + 0-100 slider; setVolume is throttled to ~16/s. */
export function VolumeRow() {
  const [v, setV] = useState<VolumeInfo>(mockVolume)
  const last = useRef(0)
  const trailing = useRef<number | undefined>(undefined)

  useEffect(() => {
    if (!isTauri) return
    shell.getVolume().then(setV).catch(console.error)
    return listenSafe(() => events.onVolumeChanged(setV))
  }, [])

  const send = (level: number) => {
    window.clearTimeout(trailing.current)
    const wait = 60 - (Date.now() - last.current)
    const go = () => {
      last.current = Date.now()
      run(() => shell.setVolume(level))
    }
    if (wait <= 0) go()
    else trailing.current = window.setTimeout(go, wait)
  }

  const pct = Math.round(v.level * 100)
  const silent = v.muted || pct === 0
  return (
    <div className="vol">
      <button
        type="button"
        className="gbtn"
        aria-label={v.muted ? 'Ativar som' : 'Silenciar'}
        aria-pressed={v.muted}
        onClick={() => {
          setV({ ...v, muted: !v.muted })
          run(() => shell.setMuted(!v.muted))
        }}
      >
        {silent ? <MuteIcon /> : <SpeakerIcon />}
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
          setV({ ...v, level })
          send(level)
        }}
      />
      <output className="vol__n">{pct}</output>
    </div>
  )
}
