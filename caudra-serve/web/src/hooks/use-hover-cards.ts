import {
  createContext,
  useContext,
  useEffect,
  useEffectEvent,
  useId,
  useRef,
  useState,
  useSyncExternalStore,
  type FocusEvent,
  type PointerEvent,
  type RefObject,
} from "react"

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

/** Keeps an open hover card only while something holds it: the pointer on
 * `trigger` or on the card, or the keyboard focus on `trigger`. A pointer
 * that moves anywhere else closes it, unless a button is held down, as while
 * selecting the card's text. A focus the pointer gave, or the window gave
 * back, opens no card, and nothing reopens it after `dismiss` until the
 * pointer comes back. `hold` goes on the card's trigger and `openChange` on
 * the card. */
export function useHeldCard(trigger: RefObject<HTMLElement | null>, open: boolean, setOpen: (open: boolean) => void) {
  const dismissed = useRef(false)
  const returning = useRef(false)
  const closed = useEffectEvent(() => setOpen(false))
  useEffect(() => {
    if (!open) return
    const moved = (event: globalThis.PointerEvent) => {
      if (event.buttons !== 0 || event.pointerType === "touch" || inHoverCard(event.target)) return
      if (event.target instanceof Node && trigger.current?.contains(event.target)) return
      closed()
    }
    document.addEventListener("pointermove", moved, true)
    return () => document.removeEventListener("pointermove", moved, true)
  }, [open, trigger])
  const undismiss = () => {
    dismissed.current = false
  }
  return {
    hold: {
      onPointerEnter: undismiss,
      onPointerLeave: undismiss,
      onFocus: (event: FocusEvent<HTMLElement>) => {
        if (returning.current || !event.currentTarget.matches(":focus-visible")) event.preventDefault()
        returning.current = false
      },
      onBlur: (event: FocusEvent<HTMLElement>) => {
        returning.current = document.activeElement === event.currentTarget || !document.hasFocus()
        if (!inHoverCard(event.relatedTarget)) setOpen(false)
      },
    },
    openChange: (next: boolean) => setOpen(next && !dismissed.current),
    dismiss: () => {
      dismissed.current = true
      setOpen(false)
    },
  }
}

/** Whether the calling row's hover card is open, and the way to open or close
 * it: the list's one card inside a `HoverCardsContext`, else the row's own. A
 * session can have a second, hidden row there, which never opens with it. */
export function useHoverCard(): [boolean, (open: boolean) => void] {
  const row = useId()
  const shared = useContext(HoverCardsContext)
  const [own, setOwn] = useState(false)
  const isOpen = () => shared?.card() === row
  const open = useSyncExternalStore(shared?.subscribe ?? NO_CARDS, isOpen, isOpen)
  return shared ? [open, shared.cardFor(row)] : [own, setOwn]
}
