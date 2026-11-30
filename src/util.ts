import type { UnlistenFn } from '@tauri-apps/api/event'

/** True when running inside the Tauri webview (false in a plain browser preview). */
export const isTauri = '__TAURI_INTERNALS__' in window

/** Fire-and-forget a backend call; never throws (logs instead). No-op outside Tauri. */
export function run(call: () => Promise<unknown>): void {
  if (!isTauri) {
    console.debug('[choc] backend call skipped (not in Tauri)')
    return
  }
  call().catch((e) => console.error('[choc]', e))
}

/** Subscribes to a backend event; returns a cleanup that is safe to call before the listener resolves. */
export function listenSafe(make: () => Promise<UnlistenFn>): () => void {
  if (!isTauri) return () => {}
  let off: UnlistenFn | null = null
  let cancelled = false
  make()
    .then((u) => {
      if (cancelled) u()
      else off = u
    })
    .catch((e) => console.error('[choc]', e))
  return () => {
    cancelled = true
    off?.()
  }
}
