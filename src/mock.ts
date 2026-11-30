// Mock data used only when the UI runs outside Tauri (plain `npm run dev` in a browser).
import type {
  AppWindow,
  AudioDevice,
  BatteryStatus,
  BluetoothStatus,
  CastDevice,
  ClipboardHistory,
  DisplayMode,
  FileItem,
  LaunchItem,
  MediaInfo,
  NetworkStatus,
  Notification,
  PinnedApp,
  PowerMode,
  TrayIcon,
  VolumeInfo,
  WifiNetwork,
} from './shell'

const COLORS = ['#e5484d', '#3b82f6', '#22c55e', '#f59e0b', '#a855f7', '#14b8a6', '#ec4899']

/** Placeholder icon: a rounded colored square with a letter, as an SVG data URL. */
export function mockIcon(key: string): string {
  let h = 0
  for (const c of key) h = (h * 31 + c.charCodeAt(0)) >>> 0
  const color = COLORS[h % COLORS.length]
  const letter = (key.replace(/^.*[\\/]/, '')[0] ?? '?').toUpperCase()
  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48"><rect width="48" height="48" rx="11" fill="${color}"/>` +
    `<text x="24" y="32" font-size="24" font-family="sans-serif" font-weight="700" text-anchor="middle" fill="white">${letter}</text></svg>`
  return `data:image/svg+xml;utf8,${encodeURIComponent(svg)}`
}

export const mockPinned: PinnedApp[] = [
  { id: 'p1', name: 'Explorer', target: 'explorer.exe', appId: 'c:\\windows\\explorer.exe', iconKey: 'explorer', exe: '' },
  { id: 'p2', name: 'Edge', target: 'msedge.exe', appId: 'edge', iconKey: 'edge', exe: '' },
  { id: 'p3', name: 'Terminal', target: 'wt.exe', appId: 'terminal', iconKey: 'terminal', exe: '' },
  { id: 'p4', name: 'Code', target: 'code.exe', appId: 'code', iconKey: 'code', exe: '' },
  { id: 'p5', name: 'Spotify', target: 'spotify.exe', appId: 'spotify', iconKey: 'spotify', exe: '' },
]

const win = (hwnd: number, title: string, appId: string, appName: string, over: Partial<AppWindow> = {}): AppWindow => ({
  hwnd,
  title,
  exe: `c:\\apps\\${appId}.exe`,
  appId,
  appName,
  iconKey: appId,
  isActive: false,
  isMinimized: false,
  ...over,
})

export const mockWindows: AppWindow[] = [
  win(1, 'Documentos', 'c:\\windows\\explorer.exe', 'Explorer'),
  win(2, 'Choc - Visual Studio Code', 'code', 'Code', { isActive: true }),
  win(3, 'shell.ts - Visual Studio Code', 'code', 'Code'),
  win(4, 'Terminal', 'terminal', 'Terminal', { isMinimized: true }),
  win(5, 'Calculadora', 'calc', 'Calculadora'),
  win(6, 'Bloco de Notas', 'notepad', 'Bloco de Notas'),
]

export const mockTray: TrayIcon[] = ['Volume', 'Rede', 'Bateria', 'Dropbox', 'Discord', 'Antivírus', 'Bluetooth'].map(
  (t) => ({ id: t, tooltip: t, icon: mockIcon(t) }),
)

const APP_NAMES = [
  'Calculadora', 'Calendário', 'Câmera', 'Chrome', 'Configurações', 'Discord', 'Edge', 'Email', 'Excel', 'Explorador de Arquivos',
  'Fotos', 'Git Bash', 'Gravador de Voz', 'Groove Música', 'Jogos', 'Loja Microsoft', 'Mapas', 'Notepad++', 'Bloco de Notas',
  'OneDrive', 'OneNote', 'Outlook', 'Paint', 'PowerShell', 'PowerPoint', 'Prompt de Comando', 'Relógio', 'Spotify', 'Steam',
  'Teams', 'Terminal', 'Visual Studio Code', 'VLC', 'WhatsApp', 'Word', 'Xbox', 'Zoom', '7-Zip', 'Ferramenta de Captura', 'Obsidian',
]

export const mockApps: LaunchItem[] = APP_NAMES.map((name) => ({
  id: name,
  name,
  target: `shell:AppsFolder/${name}`,
  iconKey: name.toLowerCase(),
}))

export const mockFiles: FileItem[] = [
  { name: 'Relatório 2026.docx', path: 'C:/Users/voce/Documents/Trabalho/Relatório 2026.docx', isDir: false, iconKey: 'doc' },
  { name: 'Relatórios', path: 'C:/Users/voce/Documents/Relatórios', isDir: true, iconKey: 'dir' },
  { name: 'relatorio-vendas.xlsx', path: 'D:/Financeiro/Vendas/relatorio-vendas.xlsx', isDir: false, iconKey: 'xls' },
  { name: 'Foto relatório.png', path: 'C:/Users/voce/Pictures/Foto relatório.png', isDir: false, iconKey: 'png' },
]

const ago = (min: number) => new Date(Date.now() - min * 60_000).toISOString()

export const mockNotifications: Notification[] = [
  { id: 1, appName: 'WhatsApp', appIcon: mockIcon('WhatsApp'), title: 'Marina', body: 'Vamos almoçar às 12h30? Reservei a mesa perto da janela, aquela do outro dia, se você quiser.', time: ago(1) },
  { id: 2, appName: 'WhatsApp', appIcon: mockIcon('WhatsApp'), title: 'Grupo da família', body: 'Foto nova do fim de semana', time: ago(5) },
  { id: 3, appName: 'Outlook', appIcon: mockIcon('Outlook'), title: 'Reunião de planejamento', body: 'Começa em 15 minutos na sala 3.', time: ago(32) },
  { id: 4, appName: 'Outlook', appIcon: mockIcon('Outlook'), title: 'Fatura disponível', body: 'Sua fatura de novembro já está disponível para pagamento.', time: ago(60 * 20) },
]

export const mockMedia: MediaInfo = {
  title: 'Aquarela do Brasil',
  artist: 'Gilberto Gil',
  app: 'Spotify',
  playing: true,
  thumbnail: mockIcon('Spotify'),
}

export const mockVolume: VolumeInfo = { level: 0.6, muted: false }

export const mockNetwork: NetworkStatus = {
  kind: 'wifi',
  ssid: 'Casa 5G',
  signal: 72,
  wifiAvailable: true,
  wifiEnabled: true,
  internet: true,
}

export const mockWifi: WifiNetwork[] = [
  { ssid: 'Casa 5G', signal: 72, secured: true, connected: true, known: true },
  { ssid: 'Casa 2.4G', signal: 55, secured: true, connected: false, known: true },
  { ssid: 'Vizinho_Net', signal: 38, secured: true, connected: false, known: false },
  { ssid: 'Cafe Livre', signal: 30, secured: false, connected: false, known: false },
  { ssid: 'Escritorio', signal: 18, secured: true, connected: false, known: true },
  { ssid: 'TP-Link_A1B2', signal: 8, secured: true, connected: false, known: false },
]

export const mockBattery: BatteryStatus = {
  present: true,
  percent: 64,
  charging: false,
  pluggedIn: false,
  secondsLeft: 2 * 3600 + 15 * 60,
  saver: false,
}

export const mockAudioDevices: AudioDevice[] = [
  { id: 'spk', name: 'Alto-falantes (Realtek Audio)', isDefault: true },
  { id: 'hp', name: 'Fones de ouvido (WH-1000XM4)', isDefault: false },
]

export const mockBluetooth: BluetoothStatus = { available: true, enabled: true }
export const mockBrightness = 0.7
export const mockPowerMode: PowerMode = 'balanced'

export const mockDisplayMode: DisplayMode = 'extend'
export const mockDisplayCount = 2

export const mockCastDevices: CastDevice[] = [
  { id: 'tv', name: 'TV da Sala (Miracast)', kind: 'display', connected: false, canConnect: true },
  { id: 'proj', name: 'Projetor Sala 3', kind: 'display', connected: false, canConnect: false },
  { id: 'bt', name: 'Caixa JBL Flip 6', kind: 'audio', connected: true, canConnect: true },
]

const mockShot = (() => {
  const svg =
    '<svg xmlns="http://www.w3.org/2000/svg" width="320" height="180"><defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#f97316"/><stop offset="1" stop-color="#6366f1"/></linearGradient></defs><rect width="320" height="180" fill="url(#g)"/><circle cx="90" cy="70" r="28" fill="#fde047"/><path d="M0 180 90 110l70 50 70-60 90 80z" fill="#0f172a" opacity=".6"/></svg>'
  return `data:image/svg+xml;utf8,${encodeURIComponent(svg)}`
})()

export const mockClipboard: ClipboardHistory = {
  enabled: true,
  items: [
    { id: 'c1', kind: 'text', text: 'npm run build 2>&1 | tail -n 20', image: null, time: ago(1) },
    { id: 'c2', kind: 'image', text: null, image: mockShot, time: ago(4) },
    { id: 'c3', kind: 'text', text: 'Olá, Marina! Reservei a mesa perto da janela para as 12h30. Se preferir outro horário, me avise até as 11h para eu ajustar com o restaurante. Abraços', image: null, time: ago(12) },
    { id: 'c4', kind: 'text', text: 'https://github.com/tauri-apps/tauri', image: null, time: ago(45) },
    { id: 'c5', kind: 'text', text: 'R$ 1.249,90', image: null, time: ago(130) },
    { id: 'c6', kind: 'other', text: null, image: null, time: ago(60 * 26) },
  ],
}
