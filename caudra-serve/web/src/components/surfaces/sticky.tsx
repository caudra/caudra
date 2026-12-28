import { createContext, useContext, useLayoutEffect, useReducer, useRef, useState, type ComponentProps, type CSSProperties, type ReactNode, type RefObject } from "react"
import { cn } from "cn"

const STUCK = "data-stuck"
const SCROLLS = /auto|scroll/
const EDGE = "0px"
const HEADER = "[data-slot=sticky]"
/** Sticks to the top of the nearest scroll area, over what scrolls under it, and draws its hairline only while stuck. */
const STICKY =
  "sticky z-(--sticky-layer) border-b border-transparent bg-[var(--sticky-surface,var(--background))] transition-[border-color] duration-150 data-stuck:border-border motion-reduce:transition-none"
/** The layer of a header that is in no stack. */
const TOP_LAYER = 10
/** On a phone and in a low window, how much of a tucking stack's header scrolls away: its first row and the space below
 * it. The row stays while a control in it has the keyboard focus or an open popup, but not for the page's title, which
 * takes the focus on arrival. */
const TUCKS =
  "contents max-sm:[--sticky-tuck:var(--sticky-tuck-size)] [@media(height<40rem)]:[--sticky-tuck:var(--sticky-tuck-size)] has-[>[data-slot=sticky]>:first-child_:is(:focus-visible:not([tabindex='-1']),[aria-expanded=true])]:[--sticky-tuck:0px]"
const TUCKED = "var(--sticky-tuck, 0px)"

/** How far below its scroll area's top edge a sticky header sticks, past every header stuck above it, as a CSS length. */
const StickyTop = createContext(EDGE)

/** How many stacks a sticky header is in. Each puts it one layer lower, so it passes under the header above it as its
 * parent ends. */
const StickyLevel = createContext(0)

/** Where a sticky header sticks and where it then ends, below the top edge of its scroll area, in pixels. `check` measures
 * it again, for a header that may stick elsewhere now. */
interface Place {
  line: number
  end: number
  check: () => void
}

/** The sticky headers of each scroll area. */
const headerPlaces = new WeakMap<HTMLElement, Map<HTMLElement, Place>>()

function placesIn(area: HTMLElement) {
  const known = headerPlaces.get(area)
  if (known !== undefined) return known
  const places = new Map<HTMLElement, Place>()
  headerPlaces.set(area, places)
  area.addEventListener("focusin", (event) => {
    for (const place of places.values()) place.check()
    pad(area, places, event.target)
  })
  area.addEventListener("focusout", (event) => pad(area, places, event.relatedTarget))
  return places
}

/** Keeps `area`'s scroll padding at the lowest edge of its sticky headers, so a control focused under them scrolls
 * into sight below them. While `focused` is in one of them, the padding ends where that header sticks: at each key the
 * browser brings the cursor below the padding, so typing into a stuck search would scroll the list under it. */
function pad(area: HTMLElement, places: ReadonlyMap<HTMLElement, Place>, focused: EventTarget | null) {
  const header = focused instanceof Element ? focused.closest<HTMLElement>(HEADER) : null
  const own = header === null ? undefined : places.get(header)
  const end = own === undefined ? Math.max(...[...places.values()].map((place) => place.end)) : Math.max(0, own.line)
  area.style.scrollPaddingTop = places.size === 0 ? "" : `${end}px`
}

/** Where a header with `top` above it sticks. A scroll area with top padding sets `--sticky-inset` to minus that
 * padding, so its headers stick at its very edge. */
const stuckAt = (top: string) => `calc(${top} + var(--sticky-inset, 0px))`

export const useStickyTop = () => useContext(StickyTop)

/** Starts a new stack of sticky headers, for a scroll area of its own such as a dialog's body. */
export function StickyScope({ children }: { children: ReactNode }) {
  return (
    <StickyTop.Provider value={EDGE}>
      <StickyLevel.Provider value={0}>{children}</StickyLevel.Provider>
    </StickyTop.Provider>
  )
}

function scrollArea(element: HTMLElement): HTMLElement | null {
  for (let parent = element.parentElement; parent; parent = parent.parentElement) {
    if (SCROLLS.test(getComputedStyle(parent).overflowY)) return parent
  }
  return null
}

/** The area `header` sticks in, null for the page, and the line its `top` sets below that area's content box. */
function placeOf(header: HTMLElement) {
  const root = scrollArea(header)
  const line = (parseFloat(getComputedStyle(header).top) || 0) + (root === null ? 0 : parseFloat(getComputedStyle(root).paddingTop) || 0)
  return { root, line }
}

const sticks = (header: HTMLElement) => getComputedStyle(header).position === "sticky"

/** Marks `element` with `data-stuck` while it is stuck: past its line. An observer whose edge sits a pixel below that
 * line tells it, so nothing runs as the area scrolls. The area keeps the header's height below that line as scroll
 * padding. A change of `placement` sets both up again, as does a header found to stick elsewhere once the window is
 * resized, the focus moves, or the header comes loose. Null takes both away. */
function useStuck(element: RefObject<HTMLElement | null>, placement: string | null) {
  const [moves, moved] = useReducer((count: number) => count + 1, 0)
  useLayoutEffect(() => {
    const header = element.current
    if (header === null) return
    if (placement === null) {
      header.removeAttribute(STUCK)
      return
    }
    const { root, line } = placeOf(header)
    const area = root ?? document.documentElement
    const places = placesIn(area)
    const check = () => {
      const now = placeOf(header)
      if (now.root !== root || now.line !== line || sticks(header) !== places.has(header)) moved()
    }
    addEventListener("resize", check)
    const keep = () => {
      if (sticks(header)) places.set(header, { line, end: line + header.offsetHeight, check })
      else places.delete(header)
      pad(area, places, document.activeElement)
    }
    keep()
    const resizes = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(keep)
    resizes?.observe(header)
    const observer = typeof IntersectionObserver === "undefined" ? null : new IntersectionObserver(
      (entries) => {
        const entry = entries.at(-1)
        if (entry === undefined) return
        const past = entry.isIntersecting && entry.intersectionRatio < 1 && entry.boundingClientRect.top < (entry.rootBounds?.top ?? 0)
        check()
        header.toggleAttribute(STUCK, past && sticks(header))
      },
      { root, rootMargin: `${-(line + 1)}px 0px 0px 0px`, threshold: [0, 1] },
    )
    observer?.observe(header)
    return () => {
      removeEventListener("resize", check)
      observer?.disconnect()
      resizes?.disconnect()
      places.delete(header)
      pad(area, places, document.activeElement)
    }
  }, [element, placement, moves])
}

interface StickyProps extends ComponentProps<"div"> {
  /** Lets the header scroll away. In a long list, only the open rows need theirs in sight. */
  off?: boolean
}

/** A header that sticks under the headers of the stack it is in. */
export function Sticky({ off = false, className, style, ...props }: StickyProps) {
  const top = useStickyTop()
  const level = useContext(StickyLevel)
  const header = useRef<HTMLDivElement>(null)
  useStuck(header, off ? null : top)
  return <div ref={header} data-slot="sticky" className={cn(STICKY, off && "static", className)} style={{ top: stuckAt(top), "--sticky-layer": TOP_LAYER - level, ...style } as CSSProperties} {...props} />
}

interface StickyStackProps extends Omit<ComponentProps<"div">, "children"> {
  header: ReactNode
  children: ReactNode
  /** On a phone and in a low window, let the header's first row scroll away and stick only the rest, so the stack stays
   * short. The row comes back when the keyboard reaches it. */
  tuck?: boolean
}

/** `header` stuck at the top of its scroll area, under the headers stuck above it, over `children`, whose own sticky
 * headers stick under it. The header and `children` share a parent, which the header sticks within. */
export function StickyStack({ header, children, tuck = false, className, ...props }: StickyStackProps) {
  const top = useStickyTop()
  const level = useContext(StickyLevel)
  const element = useRef<HTMLDivElement>(null)
  const [height, setHeight] = useState(0)
  const [tucked, setTucked] = useState(0)
  const shownTop = tuck ? `calc(${top} - ${TUCKED})` : top
  useStuck(element, `${shownTop} ${tucked}`)
  useLayoutEffect(() => {
    const shown = element.current
    if (shown === null) return
    const measure = () => {
      setHeight(shown.offsetHeight)
      const first = shown.firstElementChild
      const style = getComputedStyle(shown)
      if (tuck && first instanceof HTMLElement) setTucked(first.offsetHeight + (parseFloat(style.rowGap) || 0) + (parseFloat(style.paddingTop) || 0))
    }
    measure()
    if (typeof ResizeObserver === "undefined") return
    const observer = new ResizeObserver(measure)
    observer.observe(shown)
    return () => observer.disconnect()
  }, [tuck])
  const below = `calc(${shownTop} + ${height}px)`
  const stack = (
    <>
      <div ref={element} data-slot="sticky" className={cn(STICKY, className)} style={{ top: stuckAt(shownTop), "--sticky-layer": TOP_LAYER - level } as CSSProperties} {...props}>
        {header}
      </div>
      <StickyTop.Provider value={below}>
        <StickyLevel.Provider value={level + 1}>{children}</StickyLevel.Provider>
      </StickyTop.Provider>
    </>
  )
  if (!tuck) return stack
  return <div className={TUCKS} style={{ "--sticky-tuck-size": `${tucked}px` } as CSSProperties}>{stack}</div>
}
