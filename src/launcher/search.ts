import type { PowerAction, Settings } from '../shell'

export { norm } from './rank'

export type ActionId = PowerAction | 'settings' | 'winsettings'
export interface SystemAction {
  id: ActionId
  label: string
  keywords: string[]
}

export const POWER_ACTIONS: SystemAction[] = [
  { id: 'shutdown', label: 'Desligar', keywords: ['desligar', 'shutdown', 'power off', 'encerrar'] },
  { id: 'restart', label: 'Reiniciar', keywords: ['reiniciar', 'restart', 'reboot'] },
  { id: 'sleep', label: 'Suspender', keywords: ['suspender', 'dormir', 'sleep', 'hibernar'] },
  { id: 'lock', label: 'Bloquear', keywords: ['bloquear', 'lock', 'trancar'] },
  { id: 'signout', label: 'Sair da conta', keywords: ['sair da conta', 'sair', 'logoff', 'sign out', 'encerrar sessao'] },
]

export const SYSTEM_ACTIONS: SystemAction[] = [
  ...POWER_ACTIONS,
  { id: 'settings', label: 'Configurações do Choc', keywords: ['configuracoes do choc', 'choc', 'preferencias', 'ajustes'] },
  { id: 'winsettings', label: 'Configurações do Windows', keywords: ['configuracoes do windows', 'configuracoes', 'windows', 'settings', 'painel de controle'] },
]

const ENGINES: Record<Settings['webSearch'], string> = {
  google: 'https://www.google.com/search?q=',
  bing: 'https://www.bing.com/search?q=',
  duckduckgo: 'https://duckduckgo.com/?q=',
}
export const webUrl = (engine: Settings['webSearch'], q: string) => ENGINES[engine] + encodeURIComponent(q)

/** Shortens a path to "C:\...\parent\file" style for display. */
export function shortPath(p: string, max = 52): string {
  if (p.length <= max) return p
  const parts = p.split(/[\\/]/)
  if (parts.length <= 3) return '…' + p.slice(-(max - 1))
  const tail = parts.slice(-2).join('\\')
  return `${parts[0]}\\…\\${tail}`.slice(0, max + 8)
}
