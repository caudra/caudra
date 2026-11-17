import { createContext, useContext, useEffect, useState, type FocusEvent, type PointerEvent } from "react"

type HoverCards = {
  card: string | null
  cardFor: (id: string) => (open: boolean) => void
}

/** The hover cards of one list, which shows one at a time. */
export const HoverCardsContext = createContext<HoverCards | null>(null)

/** Whether `target` sits in a hover card, which the page renders outside the list that opened it. */
export function inHoverCard(target: EventTarget | null): boolean {
  return target instanceof Element && target.closest('[data-slot="hover-card-content"]') !== null
}

/** One open hover card among a list's rows. It closes when the list
 * scrolls, when the pointer or focus leaves the list for anything but the
 * card, and when the window loses focus. `list` goes on the list's element,
 * and `cards` in a `HoverCardsContext` around its rows. */
export function useHoverCards() {
  const [card, setCard] = useState<string | null>(null)
  useEffect(() => {
    const close = () => setCard(null)
    window.addEventListener("blur", close)
    return () => window.removeEventListener("blur", close)
  }, [])
  const cardFor = (id: string) => (open: boolean) => setCard((current) => (open ? id : current === id ? null : current))
  const list = {
    onScrollCapture: () => setCard(null),
    onPointerLeave: (event: PointerEvent) => {
      if (!inHoverCard(event.relatedTarget)) setCard(null)
    },
    onBlur: (event: FocusEvent) => {
      if (!event.currentTarget.contains(event.relatedTarget) && !inHoverCard(event.relatedTarget)) setCard(null)
    },
  }
  return { cards: { card, cardFor }, list }
}

/** Whether the hover card of row `id` is open, and the way to open or close
 * it: the list's one card inside a `HoverCardsContext`, else the row's own. */
export function useHoverCard(id: string): [boolean, (open: boolean) => void] {
  const shared = useContext(HoverCardsContext)
  const [own, setOwn] = useState(false)
  return shared ? [shared.card === id, shared.cardFor(id)] : [own, setOwn]
}
