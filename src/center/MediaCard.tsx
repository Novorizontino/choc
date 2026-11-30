import { useEffect, useState } from 'react'
import { events, shell, type MediaInfo } from '../shell'
import { isTauri, listenSafe, run } from '../util'
import { mockMedia } from '../mock'
import { NextIcon, PauseIcon, PlayIcon, PrevIcon } from '../icons'

type Action = Parameters<typeof shell.mediaControl>[0]

/** Now-playing card (hidden when nothing is playing). */
export function MediaCard() {
  const [m, setM] = useState<MediaInfo | null>(isTauri ? null : mockMedia)

  useEffect(() => {
    if (!isTauri) return
    shell.getMedia().then(setM).catch(console.error)
    return listenSafe(() => events.onMediaChanged(setM))
  }, [])

  if (!m) return null
  const ctl = (a: Action) => () => run(() => shell.mediaControl(a))
  return (
    <section className="media" aria-label="Reprodução de mídia">
      <div className="media__art">{m.thumbnail && <img src={m.thumbnail} alt="" draggable={false} />}</div>
      <div className="media__info">
        <div className="media__title" title={m.title}>
          {m.title}
        </div>
        <div className="media__artist">{m.artist}</div>
        <div className="media__app">{m.app}</div>
      </div>
      <div className="media__ctl">
        <button type="button" className="gbtn" aria-label="Anterior" onClick={ctl('previous')}>
          <PrevIcon />
        </button>
        <button
          type="button"
          className="gbtn media__play"
          aria-label={m.playing ? 'Pausar' : 'Reproduzir'}
          onClick={ctl('playpause')}
        >
          {m.playing ? <PauseIcon /> : <PlayIcon />}
        </button>
        <button type="button" className="gbtn" aria-label="Próxima" onClick={ctl('next')}>
          <NextIcon />
        </button>
      </div>
    </section>
  )
}
