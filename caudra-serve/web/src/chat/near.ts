import { createContext, useContext, useEffect, useRef, useState } from "react"

import { scrollerOf } from "#web/lib/scroller"

/** How far outside the visible timeline content starts loading. */
export const NEAR_MARGIN = "600px"

/** The element the timeline scrolls in. A margin on the viewport never
 * reaches content that scroller clips, so observers measure against it.
 * Null outside a timeline, where the nearest scroller stands in. */
export const NearRoot = createContext<Element | null>(null)
export const RecentVisuals = createContext<{ keys: string[]; retain: (key: string) => void } | null>(null)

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

/** Whether to go on showing what showed while `holding`: from when it held
 * until the element `ref` holds has left the view after it stopped, so what
 * the reader is looking at changes only out of sight, or at once where nothing
 * holds the ref. A component drawn first without `holding` never holds, and
 * `release` lets go at once of what no longer holds. */
export function useHeldInSight<T extends Element = HTMLElement>(holding: boolean) {
  const root = useContext(NearRoot)
  const [element, ref] = useState<T | null>(null)
  const [held, setHeld] = useState(holding)
  if (holding && !held) setHeld(true)
  const lingering = held && !holding
  useEffect(() => {
    if (!lingering) return
    if (!element) return setHeld(false)
    const observer = new IntersectionObserver(([entry]) => {
      if (!entry.isIntersecting) setHeld(false)
    }, { root: root ?? scrollerOf(element) })
    observer.observe(element)
    return () => observer.disconnect()
  }, [element, root, lingering])
  return { ref, held: holding || held, release: () => setHeld(false) }
}

/** Whether the element `ref` holds is within `margin` of the part of its scroller in view. */
export function useNear<T extends Element = HTMLDivElement>(margin = NEAR_MARGIN) {
  const [element, ref] = useState<T | null>(null)
  return { ref, element, near: useNearOf(element, margin) }
}

/** Whether `element` is within `margin` of the part of its scroller in view. */
export function useNearOf(element: Element | null, margin = NEAR_MARGIN): boolean {
  const root = useContext(NearRoot)
  const [near, setNear] = useState(false)
  useEffect(() => {
    if (!element) return
    const observer = new IntersectionObserver(([entry]) => setNear(entry.isIntersecting), {
      root: root ?? scrollerOf(element),
      rootMargin: margin
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [element, root, margin])
  return near
}
