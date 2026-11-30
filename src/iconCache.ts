import { useEffect, useState } from 'react'
import { shell } from './shell'
import { isTauri } from './util'
import { mockIcon } from './mock'

// Module-level cache: resolved data URLs, plus in-flight promises so the same
// iconKey is never requested twice at once.
const resolved = new Map<string, string>()
const inflight = new Map<string, Promise<string | null>>()
/** Most icons kept per window; the oldest entry goes first (Map keeps insertion order). */
const MAX_ICONS = 300

export function loadIcon(key: string): Promise<string | null> {
  const hit = resolved.get(key)
  if (hit) return Promise.resolve(hit)
  const pending = inflight.get(key)
  if (pending) return pending
  const p = (isTauri ? shell.getIcon(key) : Promise.resolve(mockIcon(key)))
    .catch(() => null)
    .then((url) => {
      // Failures are not cached: a null from the backend may be transient.
      if (url) {
        resolved.set(key, url)
        if (resolved.size > MAX_ICONS) resolved.delete(resolved.keys().next().value!)
      }
      inflight.delete(key)
      return url
    })
  inflight.set(key, p)
  return p
}

/** Returns the icon data URL, or null while loading / if none exists. */
export function useIcon(key: string): string | null {
  const [state, setState] = useState<{ key: string; url: string | null }>(() => ({
    key,
    url: resolved.get(key) ?? null,
  }))
  useEffect(() => {
    let alive = true
    loadIcon(key).then((u) => alive && setState({ key, url: u }))
    return () => {
      alive = false
    }
  }, [key])
  return state.key === key ? state.url : (resolved.get(key) ?? null)
}
