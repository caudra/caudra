import { useEffect, useState } from "react"

const NEAR_MARGIN = "600px"
const watching = new Map<Element, (near: boolean) => void>()
let observer: IntersectionObserver | undefined

/** Offscreen blocks pause tokenization without discarding their grammar state. */
export function useHighlightNear() {
  const [element, ref] = useState<HTMLDivElement | null>(null)
  const [near, setNear] = useState(false)
  useEffect(() => {
    if (!element) return
    observer ??= new IntersectionObserver((entries) => {
      for (const entry of entries) {
        watching.get(entry.target)?.(entry.isIntersecting)
      }
    }, { rootMargin: NEAR_MARGIN })
    watching.set(element, setNear)
    observer.observe(element)
    return () => {
      watching.delete(element)
      observer!.unobserve(element)
      if (watching.size === 0) {
        observer!.disconnect()
        observer = undefined
      }
    }
  }, [element])
  return { ref, near }
}
