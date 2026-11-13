import { createContext, useContext, useEffect, useRef, useState } from "react"

/** How far outside the visible timeline content starts loading. */
export const NEAR_MARGIN = "600px"
const SCROLLING = new Set(["auto", "scroll"])

/** The element the timeline scrolls in. A margin on the viewport never
 * reaches content that scroller clips, so observers measure against it.
 * Null outside a timeline, where the nearest scroller stands in. */
export const NearRoot = createContext<Element | null>(null)

/** The nearest ancestor of `element` that scrolls it up and down, such as a
 * dialog taller than the screen, or null where only the viewport does. A box
 * that scrolls only sideways, such as a wide table's, holds all its height in
 * view and is passed over. */
function scrollerOf(element: Element): Element | null {
  for (let parent = element.parentElement; parent; parent = parent.parentElement) {
    if (SCROLLING.has(getComputedStyle(parent).overflowY) && parent.scrollHeight > parent.clientHeight) return parent
  }
  return null
}

/** `folded` as the element `ref` holds may show it: a fold that comes while
 * the element is in view waits until it has left the view, so nothing the
 * reader is looking at closes. An element counts as in view until the
 * observer first measures it. A row the list drops and draws again already
 * folded stays folded. */
export function useFoldOutOfSight<T extends Element = HTMLElement>(folded: boolean) {
  const root = useContext(NearRoot)
  const [element, ref] = useState<T | null>(null)
  const inView = useRef(true)
  const [was, setWas] = useState(folded)
  const [held, setHeld] = useState(false)
  if (was !== folded) {
    setWas(folded)
    setHeld(folded && inView.current)
  }
  useEffect(() => {
    if (!element) return
    const observer = new IntersectionObserver(([entry]) => {
      inView.current = entry.isIntersecting
      if (!entry.isIntersecting) setHeld(false)
    }, { root: root ?? scrollerOf(element) })
    observer.observe(element)
    return () => observer.disconnect()
  }, [element, root])
  return { ref, folded: folded && !held }
}

/** Whether the element `ref` holds is within `NEAR_MARGIN` of the part of its scroller in view. */
export function useNear<T extends Element = HTMLDivElement>() {
  const root = useContext(NearRoot)
  const [element, ref] = useState<T | null>(null)
  const [near, setNear] = useState(false)
  useEffect(() => {
    if (!element) return
    const observer = new IntersectionObserver(([entry]) => setNear(entry.isIntersecting), {
      root: root ?? scrollerOf(element),
      rootMargin: NEAR_MARGIN
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [element, root])
  return { ref, near }
}
