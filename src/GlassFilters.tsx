// SVG filter used by `.glass--gel` (Chromium). Turbulence-based displacement
// gives small glass elements a soft, gel-like wobble. Scale is kept low because
// the elements it applies to are only ~34px tall.
export function GlassFilters() {
  return (
    <svg width="0" height="0" style={{ position: 'absolute' }} aria-hidden="true" focusable="false">
      <filter id="lg-gel" x="0%" y="0%" width="100%" height="100%" colorInterpolationFilters="sRGB">
        <feTurbulence type="fractalNoise" baseFrequency="0.02 0.03" numOctaves="2" seed="11" result="noise" />
        <feGaussianBlur in="noise" stdDeviation="1.5" result="soft" />
        <feDisplacementMap in="SourceGraphic" in2="soft" scale="8" xChannelSelector="R" yChannelSelector="G" />
      </filter>
    </svg>
  )
}
