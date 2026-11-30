// Text-contrast heuristic. The real backdrop (desktop behind a translucent window) is unknown
// to the webview, so we estimate the lightness (OKLab L) of the surface the text sits on:
//
//   tintL = lerp(baseL, accentL, accentTint)            glass colour (oklch mixes L linearly)
//   effL  = a * tintL + (1 - a) * BACKDROP_L            a = tint opacity of the surface
//
// baseL is 0.2 (dark theme) or 0.98 (light); a is tintOpacity for the bar and
// min(1, tintOpacity + 0.2) for panels; BACKDROP_L = 0.35 assumes a dark/unknown desktop.
// Text is near-white when effL < 0.6, else near-black.

const BACKDROP_L = 0.35
const THRESHOLD = 0.6

const lerp = (a: number, b: number, t: number) => a + (b - a) * t
const clamp01 = (n: number) => Math.min(1, Math.max(0, n))
export const smoothstep = (e0: number, e1: number, x: number) => {
  const t = clamp01((x - e0) / (e1 - e0))
  return t * t * (3 - 2 * t)
}

/** OKLab lightness (0..1) of a `#rgb` / `#rrggbb` colour. Unparseable input gives 0.5. */
export function oklabL(hex: string): number {
  let h = hex.trim().replace('#', '')
  if (h.length === 3) h = [...h].map((c) => c + c).join('')
  if (!/^[0-9a-f]{6}$/i.test(h)) return 0.5
  const lin = (i: number) => {
    const c = parseInt(h.slice(i, i + 2), 16) / 255
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4
  }
  const [r, g, b] = [lin(0), lin(2), lin(4)]
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b)
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b)
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b)
  return 0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s
}

export const INK_LIGHT = 'oklch(0.99 0 0)'
export const INK_DARK = 'oklch(0.18 0.02 260)'

export interface Ink {
  text: string
  /** Secondary text: the text colour, getting fully opaque as the surface gets solid. */
  muted: string
  line: string
  fieldBg: string
  /** text-shadow value ("none" when it should not be drawn) */
  textShadow: string
  /** colour of the icon drop-shadow (transparent when off) */
  iconShadow: string
}

/**
 * Colours for one surface.
 * @param alpha     opacity of the tint layer over the backdrop (0..1)
 * @param tintL     lightness of the tint colour
 * @param flatShadow keep the readability shadow at any opacity (material none / gel)
 */
export function surfaceInk(alpha: number, tintL: number, flatShadow: boolean): Ink {
  const a = clamp01(alpha)
  const effL = a * tintL + (1 - a) * BACKDROP_L
  const light = effL < THRESHOLD
  const text = light ? INK_LIGHT : INK_DARK
  // 72% at <=40% opacity, fully opaque from 70%
  const mutedPct = Math.round(lerp(72, 100, smoothstep(0.4, 0.7, a)))
  // a shadow on a solid colour looks muddy: fade it out between 40% and 60% opacity
  const k = flatShadow ? 1 : 1 - smoothstep(0.4, 0.6, a)
  const sh = (light ? 0.55 : 0.5) * k
  const shadowColor = `${light ? 'oklch(0 0 0' : 'oklch(1 0 0'} / ${sh.toFixed(3)})`
  return {
    text,
    muted: `color-mix(in oklch, ${text} ${mutedPct}%, transparent)`,
    line: `color-mix(in oklch, ${text} 14%, transparent)`,
    fieldBg: light ? 'oklch(1 0 0 / 0.07)' : 'oklch(0 0 0 / 0.06)',
    textShadow: sh < 0.01 ? 'none' : `0 1px 2px ${shadowColor}`,
    iconShadow: sh < 0.01 ? 'transparent' : shadowColor,
  }
}

/** Text colour that sits on top of the accent (toggles, active pills). */
export const onAccent = (accentL: number) => (accentL > 0.68 ? INK_DARK : INK_LIGHT)

export { lerp }
