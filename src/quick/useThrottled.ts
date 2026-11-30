import { useCallback, useEffect, useRef } from 'react'

/** Wraps a sender so it fires at most ~16/s, always delivering the last value. */
export function useThrottled<T>(send: (v: T) => void, wait = 60): (v: T) => void {
  const last = useRef(0)
  const timer = useRef<number | undefined>(undefined)
  const fn = useRef(send)
  useEffect(() => {
    fn.current = send
  })
  useEffect(() => () => window.clearTimeout(timer.current), [])
  return useCallback(
    (v: T) => {
      window.clearTimeout(timer.current)
      const left = wait - (Date.now() - last.current)
      const go = () => {
        last.current = Date.now()
        fn.current(v)
      }
      if (left <= 0) go()
      else timer.current = window.setTimeout(go, left)
    },
    [wait],
  )
}
