import { useEffect, useState, type CSSProperties } from 'react'
import { events } from './shell'
import { isTauri, listenSafe } from './util'
import { useSettings } from './settings/useSettings'

/** Max displacement of the refraction filter, in px, at gelRefraction = 1. */
const MAX_SCALE = 60

/** Wallpaper-like SVG for browser previews (no backend to capture the desktop). */
function mockBackdrop(w: number, h: number): string {
  const stripes = Array.from({ length: 28 }, (_, i) => {
    const x = (i / 28) * w
    return `<rect x="${x.toFixed(0)}" y="0" width="${(w / 56).toFixed(0)}" height="${h}" fill="#fff" opacity="${i % 2 ? 0.1 : 0.04}"/>`
  }).join('')
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}">
<defs>
<linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#ff7a59"/><stop offset=".45" stop-color="#8b5cf6"/><stop offset="1" stop-color="#0ea5e9"/></linearGradient>
<radialGradient id="a"><stop offset="0" stop-color="#fde047"/><stop offset="1" stop-color="#fde047" stop-opacity="0"/></radialGradient>
<radialGradient id="b"><stop offset="0" stop-color="#22c55e"/><stop offset="1" stop-color="#22c55e" stop-opacity="0"/></radialGradient>
</defs>
<rect width="${w}" height="${h}" fill="url(#g)"/>
<circle cx="${w * 0.2}" cy="${h * 0.3}" r="${Math.max(h, 120) * 0.9}" fill="url(#a)"/>
<circle cx="${w * 0.72}" cy="${h * 0.7}" r="${Math.max(h, 120) * 1.1}" fill="url(#b)"/>
${stripes}
<path d="M0 ${h * 0.55} Q ${w * 0.25} ${h * 0.1} ${w * 0.5} ${h * 0.55} T ${w} ${h * 0.5}" fill="none" stroke="#fff" stroke-width="${Math.max(3, h * 0.08)}" opacity=".5"/>
<text x="${w * 0.08}" y="${h * 0.78}" font-family="sans-serif" font-size="${Math.max(14, h * 0.4)}" font-weight="700" fill="#0b1020" opacity=".7">Choc Gel</text>
</svg>`
  return `data:image/svg+xml;utf8,${encodeURIComponent(svg)}`
}

/**
 * Gel material: a layer behind every window's content showing a capture of what is behind
 * the window (sent by the backend as `backdrop` events), blurred and refracted with the SVG
 * filter `#choc-gel`. Mounted once per window; renders nothing unless material === 'gel'.
 */
export function GelBackdrop() {
  const s = useSettings()
  const on = s.material === 'gel'
  const [frame, setFrame] = useState<string | null>(null)

  useEffect(() => {
    if (!on) return
    let alive = true
    // Keep showing the previous frame until the next one is decoded: no flicker.
    const show = (url: string) => {
      const im = new Image()
      im.src = url
      im.decode().then(
        () => alive && setFrame(url),
        () => alive && setFrame(url),
      )
    }
    if (!isTauri) {
      const draw = () => show(mockBackdrop(window.innerWidth, window.innerHeight))
      draw()
      window.addEventListener('resize', draw)
      return () => {
        alive = false
        window.removeEventListener('resize', draw)
      }
    }
    const off = listenSafe(() => events.onBackdrop((b) => show(b.image)))
    return () => {
      alive = false
      off()
    }
  }, [on])

  if (!on) return null

  const refraction = Math.min(1, Math.max(0, s.gelRefraction))
  const blur = Math.min(1, Math.max(0, s.gelBlur))
  const scale = refraction * MAX_SCALE
  const a = blur * 3
  const b = blur * 14
  // the layer reaches past the window so blur and displacement never pull in transparent edges
  const pad = Math.ceil(scale / 2 + 2 * (a + b)) + 16
  const style = {
    '--gel-pad': `${pad}px`,
    inset: `${-pad}px`,
    borderWidth: `${pad}px`,
    filter: `blur(${a.toFixed(2)}px) url(#choc-gel) blur(${b.toFixed(2)}px) saturate(1.9)`,
    ...(frame
      ? { borderImage: `url("${frame}") 1 fill / ${pad}px / 0 stretch` }
      : null),
  } as CSSProperties

  return (
    <>
      <svg width="0" height="0" style={{ position: 'absolute' }} aria-hidden="true" focusable="false">
        <filter id="choc-gel" colorInterpolationFilters="sRGB">
          <feTurbulence type="fractalNoise" baseFrequency="0.006 0.009" numOctaves="2" seed="11" result="noise" />
          <feGaussianBlur in="noise" stdDeviation="3" result="soft" />
          <feDisplacementMap in="SourceGraphic" in2="soft" scale={scale} xChannelSelector="R" yChannelSelector="G" />
        </filter>
      </svg>
      <div className="gel-backdrop" style={style} aria-hidden="true" />
    </>
  )
}
