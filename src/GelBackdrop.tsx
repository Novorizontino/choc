import { useEffect, useRef, useState } from 'react'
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

/** Decodes a frame off the main thread (SVG, used by the browser preview, needs an <img>). */
function decode(url: string): Promise<ImageBitmap> {
  if (url.startsWith('data:image/svg')) {
    const im = new Image()
    im.src = url
    return im.decode().then(() => createImageBitmap(im))
  }
  return fetch(url)
    .then((r) => r.blob())
    .then((b) => createImageBitmap(b))
}

/**
 * Gel material: a layer behind every window's content showing a capture of what is behind
 * the window (sent by the backend as `backdrop` events), blurred and refracted with the SVG
 * filter `#choc-gel`. Mounted once per window; renders nothing unless material === 'gel'.
 */
export function GelBackdrop() {
  const s = useSettings()
  const on = s.material === 'gel'
  // One decoded frame at a time: the previous ImageBitmap is closed as soon as the next one
  // replaces it, so decoded frames never pile up waiting for GC.
  const [frame, setFrame] = useState<ImageBitmap | null>(null)
  const [size, setSize] = useState({ w: window.innerWidth, h: window.innerHeight })
  const canvasRef = useRef<HTMLCanvasElement>(null)

  useEffect(() => {
    if (!on) return
    const onResize = () => setSize({ w: window.innerWidth, h: window.innerHeight })
    window.addEventListener('resize', onResize)
    return () => window.removeEventListener('resize', onResize)
  }, [on])

  useEffect(() => {
    if (!on) return
    let alive = true
    let current: ImageBitmap | null = null
    let seq = 0
    // Keep showing the previous frame until the next one is decoded: no flicker. Frames that
    // arrive while one is decoding supersede it (only the newest is shown).
    const show = (url: string) => {
      const n = ++seq
      decode(url)
        .then(
          (bm) => {
            if (!alive || n !== seq) {
              bm.close()
              return
            }
            const old = current
            current = bm
            setFrame(bm)
            // The canvas already holds the old pixels; free them after React swapped frames.
            if (old) requestAnimationFrame(() => old.close())
          },
          () => {},
        )
    }
    const release = () => {
      alive = false
      current?.close()
      current = null
    }
    if (!isTauri) {
      const draw = () => show(mockBackdrop(window.innerWidth, window.innerHeight))
      draw()
      window.addEventListener('resize', draw)
      return () => {
        release()
        window.removeEventListener('resize', draw)
      }
    }
    const off = listenSafe(() => events.onBackdrop((b) => show(b.image)))
    return () => {
      release()
      off()
    }
  }, [on])

  const refraction = Math.min(1, Math.max(0, s.gelRefraction))
  const blur = Math.min(1, Math.max(0, s.gelBlur))
  const scale = refraction * MAX_SCALE
  const a = blur * 3
  const b = blur * 14
  // The layer reaches past the window by more than displacement/2 + 3 sigma of both blurs,
  // so nothing visible ever samples outside it.
  const pad = Math.ceil(scale / 2 + 3 * (a + b)) + 16

  // Paint the capture centred in a bigger canvas, and extrude its outermost pixel row/column
  // into the padding (edge-clamp). The capture stays aligned with what is behind the window.
  useEffect(() => {
    const cv = canvasRef.current
    if (!on || !cv || !frame) return
    const { w, h } = size
    // Backing store at the capture's own resolution (it is downscaled and blurred anyway):
    // a fraction of the pixels of a devicePixelRatio-sized canvas.
    const dpr = Math.min(2, Math.max(0.25, frame.width / Math.max(1, w)))
    cv.width = Math.max(1, Math.round((w + 2 * pad) * dpr))
    cv.height = Math.max(1, Math.round((h + 2 * pad) * dpr))
    const g = cv.getContext('2d', { alpha: false })
    if (!g) return
    g.imageSmoothingQuality = 'high'
    const iw = frame.width
    const ih = frame.height
    const P = pad * dpr
    const W = w * dpr
    const H = h * dpr
    if (iw === 0) return // closed
    g.drawImage(frame, 0, 0, iw, ih, P, P, W, H)
    g.drawImage(frame, 0, 0, iw, 1, P, 0, W, P) // top
    g.drawImage(frame, 0, ih - 1, iw, 1, P, P + H, W, P) // bottom
    g.drawImage(frame, 0, 0, 1, ih, 0, P, P, H) // left
    g.drawImage(frame, iw - 1, 0, 1, ih, P + W, P, P, H) // right
    g.drawImage(frame, 0, 0, 1, 1, 0, 0, P, P)
    g.drawImage(frame, iw - 1, 0, 1, 1, P + W, 0, P, P)
    g.drawImage(frame, 0, ih - 1, 1, 1, 0, P + H, P, P)
    g.drawImage(frame, iw - 1, ih - 1, 1, 1, P + W, P + H, P, P)
  }, [on, frame, size, pad])

  if (!on) return null

  return (
    <>
      <svg width="0" height="0" style={{ position: 'absolute' }} aria-hidden="true" focusable="false">
        {/* mini bar preview (backdrop-filter) */}
        <filter id="choc-gel" colorInterpolationFilters="sRGB">
          <feTurbulence type="fractalNoise" baseFrequency="0.006 0.009" numOctaves="2" seed="11" result="noise" />
          <feGaussianBlur in="noise" stdDeviation="3" result="soft" />
          <feDisplacementMap in="SourceGraphic" in2="soft" scale={scale} xChannelSelector="R" yChannelSelector="G" />
        </filter>
        {/* the backdrop layer: the region is exactly the layer (0..100% of its box) and every blur
            duplicates the edge pixels instead of fading to transparent */}
        <filter id="choc-gel-layer" x="0" y="0" width="1" height="1" colorInterpolationFilters="sRGB">
          <feGaussianBlur in="SourceGraphic" stdDeviation={a} edgeMode="duplicate" result="pre" />
          <feTurbulence type="fractalNoise" baseFrequency="0.006 0.009" numOctaves="2" seed="11" result="noise" />
          <feGaussianBlur in="noise" stdDeviation="3" edgeMode="duplicate" result="soft" />
          <feDisplacementMap in="pre" in2="soft" scale={scale} xChannelSelector="R" yChannelSelector="G" result="bent" />
          <feGaussianBlur in="bent" stdDeviation={b} edgeMode="duplicate" result="post" />
          <feColorMatrix in="post" type="saturate" values="1.9" />
        </filter>
      </svg>
      <canvas
        ref={canvasRef}
        className="gel-backdrop"
        style={{ inset: `${-pad}px`, width: `calc(100% + ${2 * pad}px)`, height: `calc(100% + ${2 * pad}px)` }}
        aria-hidden="true"
      />
    </>
  )
}
