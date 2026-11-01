import { createContext, useContext, useEffect, useState } from "react"

/** How far outside the visible timeline content starts loading. */
export const NEAR_MARGIN = "600px"

/** The element the timeline scrolls in. A margin on the viewport never
 * reaches content that scroller clips, so observers measure against it.
 * Null outside a timeline, where the viewport stands in. */
export const NearRoot = createContext<Element | null>(null)

/** Whether the element `ref` holds is within `NEAR_MARGIN` of the visible timeline. */
export function useNear<T extends Element = HTMLDivElement>() {
  const root = useContext(NearRoot)
  const [element, ref] = useState<T | null>(null)
  const [near, setNear] = useState(false)
  useEffect(() => {
    if (!element) return
    const observer = new IntersectionObserver(([entry]) => setNear(entry.isIntersecting), {
      root,
      rootMargin: NEAR_MARGIN
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [element, root])
  return { ref, near }
}
