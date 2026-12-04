import { createContext, useContext, useLayoutEffect, useRef, useState, type ComponentProps, type ReactNode, type RefObject } from "react"
import { cn } from "cn"

const STUCK = "data-stuck"
const SCROLLS = /auto|scroll/
/** Sticks to the top of the nearest scroll area, over what scrolls under it, and draws its hairline only while stuck. */
const STICKY =
  "sticky z-10 border-b border-transparent bg-[var(--sticky-surface,var(--background))] transition-[border-color] duration-150 data-stuck:border-border motion-reduce:transition-none"

/** How far below its scroll area's top edge a sticky header sticks: past every header stuck above it. */
const StickyTop = createContext(0)

export const useStickyTop = () => useContext(StickyTop)

/** Starts a new stack of sticky headers, for a scroll area of its own such as a dialog's body. */
export function StickyScope({ children }: { children: ReactNode }) {
  return <StickyTop.Provider value={0}>{children}</StickyTop.Provider>
}

function scrollArea(element: HTMLElement): HTMLElement | null {
  for (let parent = element.parentElement; parent; parent = parent.parentElement) {
    if (SCROLLS.test(getComputedStyle(parent).overflowY)) return parent
  }
  return null
}

/** Marks `element` with `data-stuck` while it is stuck `top` below its scroll area's edge. An observer tells it, so
 * nothing runs as the area scrolls. */
function useStuck(element: RefObject<HTMLElement | null>, top: number) {
  useLayoutEffect(() => {
    const header = element.current
    if (header === null || typeof IntersectionObserver === "undefined") return
    const observer = new IntersectionObserver(
      ([entry]) => {
        if (entry === undefined) return
        const line = (entry.rootBounds?.top ?? 0) + top
        header.toggleAttribute(STUCK, entry.intersectionRatio < 1 && entry.boundingClientRect.top <= line + 1)
      },
      { root: scrollArea(header), rootMargin: `${-(top + 1)}px 0px 0px 0px`, threshold: 1 },
    )
    observer.observe(header)
    return () => observer.disconnect()
  }, [element, top])
}

/** A header that sticks under the headers of the stack it is in. */
export function Sticky({ className, style, ...props }: ComponentProps<"div">) {
  const top = useStickyTop()
  const header = useRef<HTMLDivElement>(null)
  useStuck(header, top)
  return <div ref={header} data-slot="sticky" className={cn(STICKY, className)} style={{ top, ...style }} {...props} />
}

/** `header` stuck at the top of its scroll area, under the headers stuck above it, over `children`, whose own sticky
 * headers stick under it. The header and `children` share a parent, which the header sticks within. */
export function StickyStack({ header, className, children, ...props }: Omit<ComponentProps<"div">, "children"> & { header: ReactNode; children: ReactNode }) {
  const top = useStickyTop()
  const element = useRef<HTMLDivElement>(null)
  const [height, setHeight] = useState(0)
  useStuck(element, top)
  useLayoutEffect(() => {
    const shown = element.current
    if (shown === null) return
    setHeight(shown.offsetHeight)
    if (typeof ResizeObserver === "undefined") return
    const observer = new ResizeObserver(() => setHeight(shown.offsetHeight))
    observer.observe(shown)
    return () => observer.disconnect()
  }, [])
  return (
    <>
      <div ref={element} data-slot="sticky" className={cn(STICKY, className)} style={{ top }} {...props}>
        {header}
      </div>
      <StickyTop.Provider value={top + height}>{children}</StickyTop.Provider>
    </>
  )
}
