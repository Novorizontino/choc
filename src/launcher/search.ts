import type { PowerAction, Settings } from '../shell'

/** Lowercase without diacritics, so "configuracoes" matches "Configurações". */
export const norm = (s: string) => s.normalize('NFD').replace(/[\u0300-\u036f]/g, '').toLowerCase()

/**
 * Fuzzy score of `name` for query `q` (both already normalised). 0 = no match.
 * Prefix > word start > substring > subsequence; shorter names win ties.
 */
export function score(name: string, q: string): number {
  if (!q) return 1
  if (name.startsWith(q)) return 1000 - name.length
  const words = name.split(/[\s\-_.()]+/)
  let at = 0
  for (const w of words) {
    if (w.startsWith(q)) return 800 - at - name.length
    at += w.length + 1
  }
  const i = name.indexOf(q)
  if (i >= 0) return 600 - i - name.length
  // subsequence: every char of q appears in order; penalise gaps
  let pos = -1
  let gaps = 0
  for (const ch of q) {
    const next = name.indexOf(ch, pos + 1)
    if (next < 0) return 0
    gaps += pos < 0 ? 0 : next - pos - 1
    pos = next
  }
  return Math.max(1, 300 - gaps * 8 - name.length)
}

export function rank<T>(items: T[], q: string, name: (t: T) => string, limit: number): T[] {
  const nq = norm(q)
  return items
    .map((it) => ({ it, s: score(norm(name(it)), nq) }))
    .filter((x) => x.s > 0)
    .sort((a, b) => b.s - a.s)
    .slice(0, limit)
    .map((x) => x.it)
}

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

export function matchActions(q: string): SystemAction[] {
  const nq = norm(q)
  if (nq.length < 2) return []
  return SYSTEM_ACTIONS.map((a) => ({
    a,
    s: Math.max(score(norm(a.label), nq), ...a.keywords.map((k) => score(k, nq))),
  }))
    .filter((x) => x.s >= 600)
    .sort((x, y) => y.s - x.s)
    .map((x) => x.a)
}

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
