import { useEffect, useLayoutEffect, useReducer, useRef } from "react"

import type { SlidePoint } from "./sync"

/** The picture of the slide shown, which the laser points on. */
export const SHOWN_PICTURE = '[data-testid="slide-picture"]'

/** The presenter's laser as a dot at `cursor` on the slide's picture, laid out over the closest
 * positioned element around it that holds the picture, again whenever that element resizes. */
export function LaserDot({ cursor }: { cursor: SlidePoint | null }) {
  const dot = useRef<HTMLDivElement>(null)
  const [, relayout] = useReducer((count: number) => count + 1, 0)
  useLayoutEffect(() => {
    const shown = dot.current
    const area = shown?.offsetParent
    const picture = area?.querySelector(SHOWN_PICTURE)
    if (!shown || !area || !picture || !cursor) return
    const [outer, inner] = [area.getBoundingClientRect(), picture.getBoundingClientRect()]
    shown.style.left = `${inner.left - outer.left + cursor.x * inner.width}px`
    shown.style.top = `${inner.top - outer.top + cursor.y * inner.height}px`
  })
  const pointing = cursor !== null
  useEffect(() => {
    const area = dot.current?.offsetParent
    if (!area) return
    const resized = new ResizeObserver(relayout)
    resized.observe(area)
    return () => resized.disconnect()
  }, [pointing])
  return cursor && <div ref={dot} className="pointer-events-none absolute z-10 size-4 -translate-x-1/2 -translate-y-1/2 rounded-full bg-red-500 shadow-[0_0_12px_4px_rgb(239_68_68/0.6)]" data-testid="laser-dot" />
}
