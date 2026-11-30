import type { ReactNode, SVGProps } from 'react'

// Inline stroke icons, 1.6px stroke on a 20px grid.
function Svg({ children, ...p }: SVGProps<SVGSVGElement> & { children: ReactNode }) {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
      {...p}
    >
      {children}
    </svg>
  )
}

type P = SVGProps<SVGSVGElement>

/** Generic 4-tile "Choc" start mark. */
export const StartIcon = (p: P) => (
  <Svg {...p}>
    <rect x="3" y="3" width="6" height="6" rx="1.6" />
    <rect x="11" y="3" width="6" height="6" rx="1.6" />
    <rect x="3" y="11" width="6" height="6" rx="1.6" />
    <rect x="11" y="11" width="6" height="6" rx="1.6" />
  </Svg>
)
export const SearchIcon = (p: P) => (
  <Svg {...p}>
    <circle cx="8.8" cy="8.8" r="5.2" />
    <path d="m12.8 12.8 4 4" />
  </Svg>
)
export const TaskViewIcon = (p: P) => (
  <Svg {...p}>
    <rect x="2.5" y="4.5" width="10" height="8" rx="1.8" />
    <path d="M6 15.5h9a2 2 0 0 0 2-2v-6" />
  </Svg>
)
export const ChevronUpIcon = (p: P) => (
  <Svg {...p}>
    <path d="m5 12.5 5-5 5 5" />
  </Svg>
)
export const WifiIcon = (p: P) => (
  <Svg {...p}>
    <path d="M2.8 8a10.5 10.5 0 0 1 14.4 0" />
    <path d="M5.5 10.9a6.6 6.6 0 0 1 9 0" />
    <path d="M8.1 13.7a2.9 2.9 0 0 1 3.8 0" />
    <circle cx="10" cy="16" r=".6" fill="currentColor" />
  </Svg>
)
export const SpeakerIcon = (p: P) => (
  <Svg {...p}>
    <path d="M3.5 8v4h3l4 3.2V4.8L6.5 8z" />
    <path d="M13.6 7.4a3.8 3.8 0 0 1 0 5.2" />
  </Svg>
)
export const BatteryIcon = (p: P) => (
  <Svg {...p}>
    <rect x="2.5" y="6" width="13" height="8" rx="2" />
    <path d="M17.5 8.5v3" />
    <path d="M5 8.8v2.4M7.6 8.8v2.4" />
  </Svg>
)
/** Windows taskbar toggle: a screen with a bottom bar; struck through when the bar is hidden. */
export const TaskbarIcon = ({ hidden, ...p }: P & { hidden: boolean }) => (
  <Svg {...p}>
    <rect x="2.5" y="3.5" width="15" height="13" rx="2" />
    <path d="M2.5 12.5h15" />
    {hidden && <path d="M4.5 17 15.5 3" />}
  </Svg>
)
export const CloseIcon = (p: P) => (
  <Svg {...p}>
    <path d="m5.5 5.5 9 9M14.5 5.5l-9 9" />
  </Svg>
)
export const PinIcon = (p: P) => (
  <Svg {...p}>
    <path d="m12 3.5 4.5 4.5-2 .8-2.6 2.6.3 3.1-1.1 1.1-3-3-4 4m1.6-8.6.8-2L10.9 4" />
  </Svg>
)
export const PlusIcon = (p: P) => (
  <Svg {...p}>
    <path d="M10 4.5v11M4.5 10h11" />
  </Svg>
)
export const GearIcon = (p: P) => (
  <Svg {...p}>
    <path d="M15.34 8.69 L17.32 8.89 L17.32 11.11 L15.34 11.31 L14.70 12.85 L15.96 14.39 L14.39 15.96 L12.85 14.70 L11.31 15.34 L11.11 17.32 L8.89 17.32 L8.69 15.34 L7.15 14.70 L5.61 15.96 L4.04 14.39 L5.30 12.85 L4.66 11.31 L2.68 11.11 L2.68 8.89 L4.66 8.69 L5.30 7.15 L4.04 5.61 L5.61 4.04 L7.15 5.30 L8.69 4.66 L8.89 2.68 L11.11 2.68 L11.31 4.66 L12.85 5.30 L14.39 4.04 L15.96 5.61 L14.70 7.15Z" />
    <circle cx="10" cy="10" r="2.3" />
  </Svg>
)
export const PowerIcon = (p: P) => (
  <Svg {...p}>
    <path d="M10 3v6.5" />
    <path d="M5.6 5.8a6 6 0 1 0 8.8 0" />
  </Svg>
)
export const FolderIcon = (p: P) => (
  <Svg {...p}>
    <path d="M2.8 5.5a1.5 1.5 0 0 1 1.5-1.5h3l1.6 1.8h5.8a1.5 1.5 0 0 1 1.5 1.5v6.2a1.5 1.5 0 0 1-1.5 1.5H4.3a1.5 1.5 0 0 1-1.5-1.5z" />
  </Svg>
)
export const FileIcon = (p: P) => (
  <Svg {...p}>
    <path d="M5 2.8h6l4 4v9.4a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V3.8a1 1 0 0 1 1-1z" />
    <path d="M11 2.8v4h4" />
  </Svg>
)
export const GlobeIcon = (p: P) => (
  <Svg {...p}>
    <circle cx="10" cy="10" r="7" />
    <path d="M3 10h14M10 3c2.4 2.2 2.4 11.8 0 14M10 3c-2.4 2.2-2.4 11.8 0 14" />
  </Svg>
)
export const MinusIcon = (p: P) => (
  <Svg {...p}>
    <path d="M4.5 10h11" />
  </Svg>
)
export const PrevIcon = (p: P) => (
  <Svg {...p}>
    <path d="M5 4.5v11M15 5v10l-7-5z" fill="currentColor" />
  </Svg>
)
export const NextIcon = (p: P) => (
  <Svg {...p}>
    <path d="M15 4.5v11M5 5v10l7-5z" fill="currentColor" />
  </Svg>
)
export const PlayIcon = (p: P) => (
  <Svg {...p}>
    <path d="M6.5 4.5v11l9-5.5z" fill="currentColor" />
  </Svg>
)
export const PauseIcon = (p: P) => (
  <Svg {...p}>
    <path d="M6.5 4.5v11M13.5 4.5v11" strokeWidth="2.6" />
  </Svg>
)
export const MuteIcon = (p: P) => (
  <Svg {...p}>
    <path d="M3.5 8v4h3l4 3.2V4.8L6.5 8z" />
    <path d="m13.5 7.5 4 5M17.5 7.5l-4 5" />
  </Svg>
)
export const ChevronLeftIcon = (p: P) => (
  <Svg {...p}>
    <path d="m12.5 5-5 5 5 5" />
  </Svg>
)
export const ChevronRightIcon = (p: P) => (
  <Svg {...p}>
    <path d="m7.5 5 5 5-5 5" />
  </Svg>
)
export const BellIcon = (p: P) => (
  <Svg {...p}>
    <path d="M5 14.5V9a5 5 0 0 1 10 0v5.5l1.2 1.2H3.8zM8.5 17.2h3" />
  </Svg>
)

// ---------- Live status icons ----------

const ARCS = [
  'M8.1 13.6a2.9 2.9 0 0 1 3.8 0',
  'M5.5 10.8a6.6 6.6 0 0 1 9 0',
  'M2.8 8a10.5 10.5 0 0 1 14.4 0',
]
const dim = { opacity: 0.28 }

/** Wi-Fi with 0..4 lit bars (dot + three arcs); `warn` adds a small "!" badge (no internet). */
export const WifiBarsIcon = ({ bars, warn, ...p }: P & { bars: number; warn?: boolean }) => (
  <Svg {...p}>
    {ARCS.map((d, i) => (
      <path key={i} d={d} style={bars > i + 1 ? undefined : dim} />
    ))}
    <circle cx="10" cy="16" r="1" fill="currentColor" stroke="none" style={bars > 0 ? undefined : dim} />
    {warn && (
      <>
        <circle cx="15.6" cy="14.6" r="3.6" fill="var(--warn)" stroke="none" />
        <path d="M15.6 12.8v2M15.6 16.4v.1" stroke="oklch(0.2 0 0)" strokeWidth="1.5" />
      </>
    )}
  </Svg>
)
export const EthernetIcon = (p: P) => (
  <Svg {...p}>
    <rect x="3" y="4" width="14" height="8" rx="1.8" />
    <path d="M6.5 12v2.5h7V12M7 7v2M10 7v2M13 7v2M10 14.5V17" />
  </Svg>
)
export const GlobeOffIcon = (p: P) => (
  <Svg {...p}>
    <circle cx="10" cy="10" r="7" />
    <path d="M3 10h14M10 3c2.4 2.2 2.4 11.8 0 14M10 3c-2.4 2.2-2.4 11.8 0 14" style={dim} />
    <path d="M3.5 16.5 16.5 3.5" />
  </Svg>
)
/** Speaker with 0..3 waves; muted = crossed. */
export const SpeakerWavesIcon = ({ waves, muted, ...p }: P & { waves: number; muted?: boolean }) => (
  <Svg {...p}>
    <path d="M3 8v4h3l4 3.2V4.8L6 8z" />
    {muted ? (
      <path d="m13 7.8 4 4.4M17 7.8l-4 4.4" />
    ) : (
      <>
        {waves >= 1 && <path d="M12.8 8a3 3 0 0 1 0 4" />}
        {waves >= 2 && <path d="M14.8 6.2a5.6 5.6 0 0 1 0 7.6" />}
        {waves >= 3 && <path d="M16.8 4.6a8.2 8.2 0 0 1 0 10.8" />}
      </>
    )}
  </Svg>
)
/** Horizontal battery filled to `percent`, with a bolt when charging. */
export const BatteryLevelIcon = ({
  percent,
  charging,
  low,
  ...p
}: P & { percent: number; charging?: boolean; low?: boolean }) => {
  const w = Math.max(0, Math.min(100, percent)) * 0.095
  return (
    <Svg {...p} style={low ? { color: 'var(--warn)' } : undefined}>
      <rect x="1.8" y="5.5" width="14" height="9" rx="2.2" />
      <path d="M18.2 8.4v3.2" />
      {w > 0 && <rect x="3.6" y="7.3" width={Math.max(1.2, w)} height="5.4" rx="1" fill="currentColor" stroke="none" />}
      {charging && (
        <path
          d="M9.6 4.2 6.6 10.4h2.6l-.8 5.4 3.4-6.4H9.2z"
          fill="oklch(0.99 0 0)"
          stroke="oklch(0.2 0 0 / 0.7)"
          strokeWidth=".8"
        />
      )}
    </Svg>
  )
}
export const LockIcon = (p: P) => (
  <Svg {...p}>
    <rect x="4.5" y="9" width="11" height="8" rx="2" />
    <path d="M7 9V6.5a3 3 0 0 1 6 0V9" />
  </Svg>
)
export const BluetoothIcon = (p: P) => (
  <Svg {...p}>
    <path d="m5.5 6.5 9 7-4.5 3.5V3l4.5 3.5-9 7" />
  </Svg>
)
export const BrightnessIcon = (p: P) => (
  <Svg {...p}>
    <circle cx="10" cy="10" r="3.2" />
    <path d="M10 2.5v2M10 15.5v2M2.5 10h2M15.5 10h2M4.7 4.7l1.4 1.4M13.9 13.9l1.4 1.4M15.3 4.7l-1.4 1.4M6.1 13.9l-1.4 1.4" />
  </Svg>
)
export const LeafIcon = (p: P) => (
  <Svg {...p}>
    <path d="M4 16c0-7 4-11.5 12-12 .3 8-4.5 12.5-11 12M4 16c2-3.5 4.5-5.5 7-7" />
  </Svg>
)
export const RocketIcon = (p: P) => (
  <Svg {...p}>
    <path d="M10 2.8c3 1.8 4.2 5 3.6 8.4H6.4C5.8 7.8 7 4.6 10 2.8zM6.4 11.2 4.5 14l2.6-.6M13.6 11.2l1.9 2.8-2.6-.6M8.5 15.5h3l-1.5 2.2z" />
    <circle cx="10" cy="8" r="1.1" />
  </Svg>
)
export const BalanceIcon = (p: P) => (
  <Svg {...p}>
    <path d="M10 3.5v13M5.5 16.5h9M4 6.5h12M4 6.5 2.5 11a2 2 0 0 0 3 0zM16 6.5 14.5 11a2 2 0 0 0 3 0z" />
  </Svg>
)
export const RefreshIcon = (p: P) => (
  <Svg {...p}>
    <path d="M16 10a6 6 0 1 1-1.8-4.3M16 3.8v3h-3" />
  </Svg>
)
export const EyeIcon = ({ off, ...p }: P & { off?: boolean }) => (
  <Svg {...p}>
    <path d="M2.2 10C4 6.5 6.8 5 10 5s6 1.5 7.8 5c-1.8 3.5-4.6 5-7.8 5s-6-1.5-7.8-5z" />
    <circle cx="10" cy="10" r="2.2" />
    {off && <path d="m3.5 16.5 13-13" />}
  </Svg>
)

export const TrashIcon = (p: P) => (
  <Svg {...p}>
    <path d="M4 5.5h12M8 5.5V4a1 1 0 0 1 1-1h2a1 1 0 0 1 1 1v1.5M5.5 5.5l.7 10a1.2 1.2 0 0 0 1.2 1.1h5.2a1.2 1.2 0 0 0 1.2-1.1l.7-10M8.3 9v4.5M11.7 9v4.5" />
  </Svg>
)
export const CheckIcon = (p: P) => (
  <Svg {...p}>
    <path d="m4.5 10.5 3.6 3.6 7.4-8" />
  </Svg>
)
/** A bar docked to one edge of a screen, for the position picker. */
export const EdgeIcon = ({ edge, ...p }: P & { edge: 'top' | 'bottom' | 'left' | 'right' }) => (
  <Svg {...p}>
    <rect x="2.5" y="3.5" width="15" height="13" rx="2" />
    {edge === 'top' && <path d="M2.5 7.5h15" strokeWidth="2.6" />}
    {edge === 'bottom' && <path d="M2.5 12.5h15" strokeWidth="2.6" />}
    {edge === 'left' && <path d="M7 3.5v13" strokeWidth="2.6" />}
    {edge === 'right' && <path d="M13 3.5v13" strokeWidth="2.6" />}
  </Svg>
)
