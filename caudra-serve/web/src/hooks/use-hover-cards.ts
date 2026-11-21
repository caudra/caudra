import { createContext, useContext, useEffect, useState, useSyncExternalStore, type FocusEvent, type PointerEvent } from "react"

/** The one open hover card of a list, which a row reads without the rest of the list drawing again. */
export type HoverCards = {
  card: () => string | null
  subscribe: (listener: () => void) => () => void
  cardFor: (id: string) => (open: boolean) => void
  close: () => void
}

/** The hover cards of one list, which shows one at a time. */
export const HoverCardsContext = createContext<HoverCards | null>(null)

const NO_CARDS = () => () => undefined

/** Whether `target` sits in a hover card, which the page renders outside the list that opened it. */
export function inHoverCard(target: EventTarget | null): boolean {
  return target instanceof Element && target.closest('[data-slot="hover-card-content"]') !== null
}

function hoverCards(): HoverCards {
  let card: string | null = null
  const listeners = new Set<() => void>()
  const show = (next: string | null) => {
    if (next === card) return
    card = next
    for (const listener of listeners) listener()
  }
  return {
    card: () => card,
    subscribe: (listener) => {
      listeners.add(listener)
      return () => void listeners.delete(listener)
    },
    cardFor: (id) => (open) => show(open ? id : card === id ? null : card),
    close: () => show(null),
  }
}

/** One open hover card among a list's rows. It closes when the list
 * scrolls, when the pointer or focus leaves the list for anything but the
 * card, and when the window loses focus. `list` goes on the list's element,
 * and `cards` in a `HoverCardsContext` around its rows. */
export function useHoverCards() {
  const [cards] = useState(hoverCards)
  useEffect(() => {
    window.addEventListener("blur", cards.close)
    return () => window.removeEventListener("blur", cards.close)
  }, [cards])
  const list = {
    onScrollCapture: cards.close,
    onPointerLeave: (event: PointerEvent) => {
      if (!inHoverCard(event.relatedTarget)) cards.close()
    },
    onBlur: (event: FocusEvent) => {
      if (!event.currentTarget.contains(event.relatedTarget) && !inHoverCard(event.relatedTarget)) cards.close()
    },
  }
  return { cards, list }
}

/** The row whose card `cards` shows. */
export function useShownCard(cards: HoverCards): string | null {
  return useSyncExternalStore(cards.subscribe, cards.card, cards.card)
}

/** Whether the hover card of row `id` is open, and the way to open or close
 * it: the list's one card inside a `HoverCardsContext`, else the row's own. */
export function useHoverCard(id: string): [boolean, (open: boolean) => void] {
  const shared = useContext(HoverCardsContext)
  const [own, setOwn] = useState(false)
  const isOpen = () => shared?.card() === id
  const open = useSyncExternalStore(shared?.subscribe ?? NO_CARDS, isOpen, isOpen)
  return shared ? [open, shared.cardFor(id)] : [own, setOwn]
}
