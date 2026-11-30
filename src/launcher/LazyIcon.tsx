import { useEffect, useRef, useState, type ReactNode } from 'react'
import { useIcon } from '../iconCache'

function Img({ iconKey }: { iconKey: string }) {
  const url = useIcon(iconKey)
  return url ? <img src={url} alt="" draggable={false} /> : <span className="app__ph" />
}

/** Fetches the icon only once the placeholder scrolls into view (there can be 300+ apps). */
export function LazyIcon({ iconKey, fallback }: { iconKey: string; fallback?: ReactNode }) {
  const ref = useRef<HTMLSpanElement>(null)
  const [seen, setSeen] = useState(false)
  useEffect(() => {
    const el = ref.current
    if (!el || seen) return
    const io = new IntersectionObserver(
      (es) => {
        if (es.some((e) => e.isIntersecting)) {
          setSeen(true)
          io.disconnect()
        }
      },
      { rootMargin: '120px' },
    )
    io.observe(el)
    return () => io.disconnect()
  }, [seen])
  return (
    <span className="licon" ref={ref}>
      {seen ? <Img iconKey={iconKey} /> : (fallback ?? <span className="app__ph" />)}
    </span>
  )
}
