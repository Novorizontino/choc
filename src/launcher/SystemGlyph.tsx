import type { ReactNode } from 'react'
import type { SysGlyph } from './systemItems'

const PATHS: Record<SysGlyph, ReactNode> = {
  apps: (<><rect x="3" y="3" width="5.5" height="5.5" rx="1.2" /><rect x="11.5" y="3" width="5.5" height="5.5" rx="1.2" /><rect x="3" y="11.5" width="5.5" height="5.5" rx="1.2" /><path d="M14.2 11.5v5.5M11.5 14.2H17" /></>),
  gear: (<><circle cx="10" cy="10" r="2.6" /><path d="M10 2.8v2M10 15.2v2M2.8 10h2M15.2 10h2M4.9 4.9l1.4 1.4M13.7 13.7l1.4 1.4M4.9 15.1l1.4-1.4M13.7 6.3l1.4-1.4" /></>),
  wifi: (<><path d="M2.8 8a10.5 10.5 0 0 1 14.4 0M5.5 10.9a6.6 6.6 0 0 1 9 0M8.1 13.7a2.9 2.9 0 0 1 3.8 0" /><circle cx="10" cy="16" r=".6" fill="currentColor" /></>),
  bluetooth: <path d="m6 6.5 8 7-4 3.5V3l4 3.5-8 7" />,
  network: (<><circle cx="10" cy="10" r="7" /><path d="M3 10h14M10 3c2.2 2.2 2.2 11.8 0 14M10 3c-2.2 2.2-2.2 11.8 0 14" /></>),
  shield: <path d="M10 2.8 4.5 5v4.6c0 3.4 2.3 5.9 5.5 7.2 3.2-1.300 5.5-3.800 5.500-7.200V5z" />,
  display: (<><rect x="2.5" y="3.5" width="15" height="10" rx="1.8" /><path d="M7 16.5h6M10 13.5v3" /></>),
  sound: (<><path d="M3.5 8v4h3l4 3.200V4.800L6.500 8z" /><path d="M13.500 7.500a3.500 3.500 0 0 1 0 5M15.500 5.500a6.500 6.500 0 0 1 0 9" /></>),
  bell: <path d="M5 14.500V9a5 5 0 0 1 10 0v5.500l1.200 1.200H3.800zM8.500 17.500h3" />,
  battery: (<><rect x="2.500" y="6" width="13" height="8" rx="2" /><path d="M17.500 8.500v3" /><path d="M5.500 9v2M8 9v2" /></>),
  disk: (<><rect x="2.500" y="5" width="15" height="10" rx="2" /><circle cx="13.500" cy="10" r="1" fill="currentColor" /><path d="M5.500 10h4" /></>),
  clipboard: (<><rect x="4.500" y="4" width="11" height="13" rx="1.800" /><path d="M7.500 4V3h5v1M7.500 9h5M7.500 12h3.500" /></>),
  windows: (<><rect x="2.500" y="3.500" width="15" height="13" rx="2" /><path d="M2.500 7.500h15" /></>),
  remote: (<><rect x="2.500" y="3.500" width="15" height="10" rx="1.800" /><path d="M6 16.500h8M8 8.500l2 2 2-2" /></>),
  info: (<><circle cx="10" cy="10" r="7" /><path d="M10 9v4.500" /><circle cx="10" cy="6.500" r=".6" fill="currentColor" /></>),
  brush: <path d="M13.500 3.500 16.500 6.500 9 14l-3 .5.500-3zM6 14.500c-.5 1.800-1.500 2.500-3 2.800 2.200.5 4.500.2 5-2" />,
  user: (<><circle cx="10" cy="7" r="3" /><path d="M4 16.500c.8-3 3-4.500 6-4.500s5.200 1.500 6 4.500" /></>),
  clock: (<><circle cx="10" cy="10" r="7" /><path d="M10 6v4l2.800 1.800" /></>),
  globe: (<><circle cx="10" cy="10" r="7" /><path d="M3 10h14M10 3c2.200 2.200 2.200 11.800 0 14M10 3c-2.200 2.200-2.200 11.800 0 14" /></>),
  keyboard: (<><rect x="2.500" y="5.500" width="15" height="9" rx="1.800" /><path d="M5.500 8.500h1M8.500 8.500h1M11.500 8.500h1M14 8.500h.5M6 11.500h8" /></>),
  game: (<><rect x="2.500" y="6.500" width="15" height="8" rx="4" /><path d="M6.500 10.500h3M8 9v3M13 10h.01M14.500 11.500h.01" /></>),
  access: (<><circle cx="10" cy="4.500" r="1.400" /><path d="M4 7.500c4 1 8 1 12 0M10 8v3.500M7.500 17l2.500-5.500 2.500 5.500" /></>),
  lock: (<><rect x="4.500" y="9" width="11" height="8" rx="2" /><path d="M7 9V6.500a3 3 0 0 1 6 0V9" /></>),
  update: <path d="M16 9a6 6 0 0 0-10.500-3.500L4 7M4 3.500V7h3.500M4 11a6 6 0 0 0 10.500 3.500L16 13M16 16.500V13h-3.500" />,
  recovery: <path d="M4.500 10a5.500 5.500 0 1 0 1.800-4.100M4.500 3.500v3h3M10 7v3.200l2 1.300" />,
  key: (<><circle cx="6.500" cy="12" r="3" /><path d="M8.600 9.900 16 2.500M13.500 5l2 2" /></>),
  terminal: (<><rect x="2.500" y="3.500" width="15" height="13" rx="2" /><path d="m6 8 2.500 2L6 12M10.500 12.500h3.500" /></>),
  tool: <path d="M12.500 3.500a4 4 0 0 0-3.800 5.300L3.500 14a1.800 1.800 0 0 0 2.500 2.500l5.200-5.200a4 4 0 0 0 5.300-3.800l-2.300 2.300-2-.5-.5-2z" />,
  device: (<><rect x="5" y="5" width="10" height="10" rx="1.800" /><path d="M8 2.500V5M12 2.500V5M8 15v2.500M12 15v2.500M2.500 8H5M2.500 12H5M15 8h2.500M15 12h2.500" /></>),
  task: (<><rect x="3.500" y="3.500" width="13" height="13" rx="2" /><path d="m7 10 2.200 2.200L13.500 8" /></>),
  printer: (<><path d="M6 7V3.500h8V7M6 14H3.500V7.500h13V14H14" /><rect x="6" y="11" width="8" height="5.500" rx="1" /></>),
  mouse: (<><rect x="5.500" y="2.500" width="9" height="15" rx="4.500" /><path d="M10 2.500v5" /></>),
  folder: <path d="M2.800 5.500a1.500 1.500 0 0 1 1.500-1.500h3.400l1.800 2h6.200a1.500 1.500 0 0 1 1.500 1.500v6.500a1.500 1.500 0 0 1-1.500 1.500H4.300a1.500 1.500 0 0 1-1.500-1.500z" />,
  power: <path d="M10 2.500v7M5.300 5.500a6.500 6.500 0 1 0 9.400 0" />,
  search: (<><circle cx="8.800" cy="8.800" r="5.200" /><path d="m12.800 12.800 4 4" /></>),
  run: (<><rect x="2.500" y="5" width="15" height="10" rx="2" /><path d="M5.500 8.500h5M5.500 11.500h3" /></>),
  chart: <path d="M3.500 16.500h13M5.500 14V9.500M9 14V5M12.500 14v-6M16 14V7.500" />,
  registry: (<><rect x="3.500" y="3.500" width="13" height="13" rx="2" /><path d="M7 7.500h2M7 10h6M7 12.500h4" /></>),
  font: <path d="M5 16.500 9.200 4h1.600L15 16.500M6.600 12h6.800" />,
  plane: <path d="M17 10.500 11 8V3.800a1 1 0 0 0-2 0V8l-6 2.500v1.500l6-1.200v3.200L7.500 15v1.200l2.500-.6 2.500.6V15L11 13.500v-3.200l6 1.200z" />,
}

export function SystemGlyph({ glyph }: { glyph: SysGlyph }) {
  return (
    <svg
      width="22"
      height="22"
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
      className="sysglyph"
    >
      {PATHS[glyph]}
    </svg>
  )
}
