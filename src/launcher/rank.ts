/**
 * Launcher ranking: one scored list across apps, system settings, actions and files.
 *
 *   score = matchQuality(0..1000) * sourceWeight + usageBoost
 *
 * matchQuality (accent- and case-insensitive; query and names are normalised):
 *   exact name 1000 | name prefix 900 | word-start prefix or initials 800 ("gd" -> Gerenciador
 *   de Dispositivos, "vsc" -> Visual Studio Code) | keyword exact 700 | substring 600 minus the
 *   position (earlier is better, down to 540) | keyword prefix 550 | fuzzy subsequence 100..400
 *   by gap density.
 * sourceWeight: app 1.0, system setting 0.9, action 0.9, file 0.6 (+0.1 when modified in the last
 *   7 days, if the item carries `modified`).
 * usageBoost (frecency, localStorage `choc.launcher.frecency.v1`), only for items that match:
 *   sum over launches of 40 * 0.5^(age_days / 7), capped at 400, plus 250 when the item was chosen
 *   before for this exact query or for a (non-empty) prefix of it.
 * Ties: shorter name, then alphabetical.
 */

export type Source = 'app' | 'system' | 'action' | 'file'

export interface Candidate {
  /** Stable id used for the usage history. */
  id: string
  name: string
  source: Source
  /** Synonyms (matched without accents). */
  keywords?: string[]
  /** ms since epoch; files only. */
  modified?: number
  /** Drop the candidate when its match quality is below this (noisy sources). */
  minMatch?: number
  /** Minimum quality for candidates the backend already matched (files match on the path too). */
  floor?: number
}

export interface Scored<T extends Candidate> {
  item: T
  score: number
  match: number
}

export const norm = (s: string) => s.normalize('NFD').replace(/[̀-ͯ]/g, '').toLowerCase()

const WEIGHT: Record<Source, number> = { app: 1, system: 0.9, action: 0.9, file: 0.6 }
const DAY = 86_400_000
const SPLIT = /[\s\-_.()[\]/\\]+/

const wordsOf = (name: string) => name.split(SPLIT).filter(Boolean)

/** Do the space-separated query tokens each prefix a later word of the name, in order? */
function wordStart(words: string[], tokens: string[]): boolean {
  let from = 0
  for (const t of tokens) {
    let i = from
    while (i < words.length && !words[i].startsWith(t)) i++
    if (i >= words.length) return false
    from = i + 1
  }
  return true
}

/** Fuzzy subsequence quality 100..400, or 0 when `q` is not a subsequence of `name`. */
function fuzzy(name: string, q: string): number {
  if (q.length < 2) return 0
  let pos = -1
  let first = -1
  for (const ch of q) {
    pos = name.indexOf(ch, pos + 1)
    if (pos < 0) return 0
    if (first < 0) first = pos
  }
  const density = q.length / (pos - first + 1) // 1 = contiguous
  return Math.round(100 + 300 * density * (first === 0 ? 1 : 0.85))
}

/** Quality of `q` against one string (both normalised), 0 = no match. Names only; see below. */
function nameQuality(name: string, q: string): number {
  if (name === q) return 1000
  if (name.startsWith(q)) return 900
  const words = wordsOf(name)
  const tokens = q.split(/\s+/).filter(Boolean)
  if (wordStart(words, tokens)) return 800
  if (!q.includes(' ') && q.length >= 2 && words.map((w) => w[0]).join('').startsWith(q)) return 800
  const at = name.indexOf(q)
  if (at >= 0) return 600 - Math.min(at, 60)
  return fuzzy(name, q)
}

/** Best quality over the name and the keywords. Inputs already normalised. */
export function matchQuality(name: string, q: string, keywords: string[] = []): number {
  if (!q) return 0
  let best = nameQuality(name, q)
  for (const k of keywords) {
    if (k === q) best = Math.max(best, 700)
    else if (k.startsWith(q) || wordsOf(k).some((w) => w.startsWith(q))) best = Math.max(best, 550)
  }
  return best
}

// ---------- usage history (frecency + query -> choice) ----------

const KEY = 'choc.launcher.frecency.v1'
const MAX_ENTRIES = 500
const MAX_LAUNCHES = 20
const MAX_AGE_DAYS = 90

/** id -> launches as [timestamp, normalised query] pairs, oldest first. */
export type History = Record<string, [number, string][]>

export function loadHistory(): History {
  try {
    const raw = localStorage.getItem(KEY)
    const parsed = raw ? (JSON.parse(raw) as { v?: number; items?: History }) : null
    return parsed?.v === 1 && parsed.items ? parsed.items : {}
  } catch {
    return {}
  }
}

function saveHistory(h: History) {
  try {
    localStorage.setItem(KEY, JSON.stringify({ v: 1, items: h }))
  } catch {
    /* storage full or unavailable: ranking just forgets */
  }
}

/** Drops launches older than MAX_AGE_DAYS and keeps the MAX_ENTRIES most recently used ids. */
export function prune(h: History, now = Date.now()): History {
  const out: History = {}
  for (const [id, ls] of Object.entries(h)) {
    const kept = ls.filter(([t]) => now - t < MAX_AGE_DAYS * DAY).slice(-MAX_LAUNCHES)
    if (kept.length) out[id] = kept
  }
  const ids = Object.keys(out)
  if (ids.length <= MAX_ENTRIES) return out
  ids.sort((a, b) => out[b][out[b].length - 1][0] - out[a][out[a].length - 1][0])
  return Object.fromEntries(ids.slice(0, MAX_ENTRIES).map((id) => [id, out[id]]))
}

/** Records that `id` was launched after typing `query` (empty for the browse view). */
export function recordLaunch(id: string, query: string, now = Date.now()): void {
  const h = loadHistory()
  ;(h[id] ??= []).push([now, norm(query.trim())])
  saveHistory(prune(h, now))
}

export function usageBoost(launches: [number, string][] | undefined, q: string, now = Date.now()): number {
  if (!launches?.length) return 0
  let sum = 0
  let learned = false
  for (const [t, lq] of launches) {
    sum += 40 * Math.pow(0.5, Math.max(0, now - t) / DAY / 7)
    if (q && lq && q.startsWith(lq)) learned = true
  }
  return Math.min(400, sum) + (learned ? 250 : 0)
}

// ---------- ranking ----------

function sourceWeight(c: Candidate, now: number): number {
  const w = WEIGHT[c.source]
  return c.source === 'file' && c.modified && now - c.modified < 7 * DAY ? w + 0.1 : w
}

/** Matching candidates, best first. `query` is raw; `limit` applies to the whole list. */
export function rankAll<T extends Candidate>(
  cands: T[],
  query: string,
  history: History = loadHistory(),
  now = Date.now(),
  limit = Infinity,
): Scored<T>[] {
  const q = norm(query.trim())
  if (!q) return []
  const out: Scored<T>[] = []
  for (const item of cands) {
    let match = matchQuality(norm(item.name), q, item.keywords?.map(norm))
    if (match < (item.minMatch ?? 1)) continue
    match = Math.max(match, item.floor ?? 0)
    const score = match * sourceWeight(item, now) + usageBoost(history[item.id], q, now)
    out.push({ item, score, match })
  }
  out.sort(
    (a, b) =>
      b.score - a.score || a.item.name.length - b.item.name.length || a.item.name.localeCompare(b.item.name, 'pt-BR'),
  )
  return out.length > limit ? out.slice(0, limit) : out
}

/** Empty query: ids with usage, most used first. */
export function mostUsed(ids: string[], history: History = loadHistory(), now = Date.now(), limit = 6): string[] {
  return ids
    .map((id) => ({ id, b: usageBoost(history[id], '', now) }))
    .filter((x) => x.b > 0)
    .sort((a, b) => b.b - a.b)
    .slice(0, limit)
    .map((x) => x.id)
}

// ---------- self-checks (dev only; no test runner in this project) ----------

export function rankSelfCheck(): string[] {
  const fails: string[] = []
  const eq = (label: string, got: unknown, want: unknown) => {
    if (got !== want) fails.push(`${label}: got ${String(got)}, want ${String(want)}`)
  }
  const now = Date.UTC(2026, 10, 30)
  const app = (id: string, name: string, keywords?: string[]): Candidate => ({ id, name, source: 'app', keywords })
  const sys = (id: string, name: string, keywords?: string[]): Candidate => ({ id, name, source: 'system', keywords })
  const top = (cands: Candidate[], q: string, h: History = {}) => rankAll(cands, q, h, now)[0]?.item.id

  const cands = [
    app('code', 'Visual Studio Code'),
    app('vs', 'Visual Studio'),
    app('chrome', 'Google Chrome'),
    app('calc', 'Calculadora'),
    sys('devmgr', 'Gerenciador de Dispositivos', ['device manager']),
    sys('bt', 'Bluetooth e dispositivos'),
    { id: 'f1', name: 'chrome-notes.txt', source: 'file' } as Candidate,
  ]
  eq('exact beats prefix', top(cands, 'visual studio'), 'vs')
  eq('initials vsc', top(cands, 'vsc'), 'code')
  eq('initials gd', top(cands, 'gd'), 'devmgr')
  eq('accent-insensitive', top(cands, 'calculadora'), 'calc')
  eq('accent in query', top(cands, 'Gerênciador'), 'devmgr')
  eq('keyword exact', top(cands, 'device manager'), 'devmgr')
  eq('app beats file on prefix', top(cands, 'chrome'), 'chrome')
  eq('fuzzy matches', top(cands, 'gglchr'), 'chrome')
  eq('no match', top(cands, 'zzzz'), undefined)
  eq('word prefix', top(cands, 'disp'), 'bt') // "dispositivos" starts a word in both; shorter name wins
  // usage: a heavily used item climbs above an equal match
  const h: History = { vs: Array.from({ length: 5 }, () => [now - DAY, 'vis'] as [number, string]) }
  eq('frecency boosts', top(cands, 'visual', h), 'vs')
  eq('query learning', top([app('a', 'Notepad'), app('b', 'Notes')], 'not', { b: [[now, 'no']] }), 'b')
  eq('prune keeps limit', Object.keys(prune(Object.fromEntries(Array.from({ length: 600 }, (_, i) => [`i${i}`, [[now - i, '']]])), now)).length, 500)
  eq('old decays', Math.round(usageBoost([[now - 7 * DAY, '']], '', now)), 20)
  return fails
}
