import { Children, isValidElement, useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type MouseEvent, type ReactNode, type SyntheticEvent } from "react"
import { cn } from "cn"

import "#web/components/badge-stack.css"

/** How long, in milliseconds, the mouse rests on a stack before it fans out, so sweeping across rows fans out none. */
export const OPEN_DELAY = 150
/** How many layers peek out behind a stack's front badge at most. */
export const MAX_LAYERS = 2
const NAME_SEPARATOR = ", "
/** How far, in pixels, a fanned stack keeps from the edges of what clips it. */
export const EDGE_GAP = 8

/** What a stack of `names` reads to a screen reader, such as `3 refs: main, v2, v2.1`. */
export const stackLabel = (names: readonly string[], noun: string) => `${names.length} ${noun}: ${names.join(NAME_SEPARATOR)}`

type BadgeStackProps = {
  label: string
  /** The badge on top of the pile. */
  front: ReactNode
  /** What peeks out behind `front`, of which the first `MAX_LAYERS` show. */
  back: readonly ReactNode[]
  /** How many badges the pile holds past those it shows, counted as `+N`. */
  more: number
  shape: "pill" | "dot"
  onContextMenu?: (event: MouseEvent) => void
  className?: string
  /** Every badge, drawn only while the stack is fanned out. `close` folds it again. */
  children: (close: () => void) => ReactNode
}

const stop = (event: SyntheticEvent) => event.stopPropagation()

/** The left and right edges, in viewport pixels, past which the window or an ancestor of `element` clips it. */
function clipEdges(element: Element): { left: number; right: number } {
  let left = 0
  let right = document.documentElement.clientWidth
  for (let ancestor = element.parentElement; ancestor; ancestor = ancestor.parentElement) {
    if (getComputedStyle(ancestor).overflowX === "visible") continue
    const rect = ancestor.getBoundingClientRect()
    left = Math.max(left, rect.left)
    right = Math.min(right, rect.right)
  }
  return { left, right }
}

/** Keeps a fan within what clips it: as wide as that leaves room for, and moved left by what still sticks out. */
function fit(fan: HTMLElement) {
  const { left, right } = clipEdges(fan)
  const room = right - left - 2 * EDGE_GAP
  if (room <= 0) return
  fan.style.setProperty("--fan-room", `${room}px`)
  const rect = fan.getBoundingClientRect()
  const shift = Math.max(Math.min(0, right - EDGE_GAP - rect.right), left + EDGE_GAP - rect.left)
  fan.style.setProperty("--fan-shift", `${shift}px`)
}

/** Badges piled behind the first one, which fan out into a raised strip over
 * what follows them while the mouse rests on the pile, or once it is clicked,
 * until Escape, a click elsewhere or focus leaving folds them again. */
export function BadgeStack({ label, front, back, more, shape, onContextMenu, className, children }: BadgeStackProps) {
  const [pinned, setPinned] = useState(false)
  const [hovered, setHovered] = useState(false)
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const stack = useRef<HTMLSpanElement>(null)
  const fan = useRef<HTMLSpanElement>(null)
  const open = pinned || hovered
  const close = () => { clearTimeout(timer.current); setPinned(false); setHovered(false) }
  useEffect(() => () => clearTimeout(timer.current), [])
  useLayoutEffect(() => { if (open) fit(fan.current!) }, [open])
  useEffect(() => {
    if (!open) return
    const outside = (event: PointerEvent) => { if (!stack.current?.contains(event.target as Node)) close() }
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape") close() }
    document.addEventListener("pointerdown", outside)
    document.addEventListener("keydown", escape)
    return () => { document.removeEventListener("pointerdown", outside); document.removeEventListener("keydown", escape) }
  }, [open])
  const layers = back.slice(0, MAX_LAYERS)
  return <span ref={stack} className={cn("badge-stack", className)} data-open={open} data-shape={shape} style={{ "--layers": layers.length } as CSSProperties}
    onClick={stop} onDoubleClick={stop} onAuxClick={stop} onContextMenu={onContextMenu}
    onKeyDown={event => { if (event.key === "Enter" || event.key === " ") event.stopPropagation() }}
    onPointerEnter={event => { if (event.pointerType === "mouse") timer.current = setTimeout(() => setHovered(true), OPEN_DELAY) }}
    onPointerLeave={() => { clearTimeout(timer.current); setHovered(false) }}
    onBlur={event => { if (!event.currentTarget.contains(event.relatedTarget)) setPinned(false) }}>
    <button type="button" className="badge-stack-pile" aria-expanded={open} aria-label={label} onClick={() => { if (pinned) close(); else setPinned(true) }}>
      <span className="badge-stack-card">
        <span className="badge-stack-front">{front}</span>
        {layers.map((layer, index) => <span key={index} className="badge-stack-layer" style={{ "--i": index + 1 } as CSSProperties} aria-hidden inert>{layer}</span>)}
      </span>
      {more > 0 && <span className="badge-stack-more" aria-hidden>+{more}</span>}
    </button>
    {open && <span ref={fan} className="badge-stack-fan" role="group" aria-label={label}>
      {Children.toArray(children(close)).map((child, index) => <span key={isValidElement(child) ? child.key : index} className="badge-stack-item" style={{ "--i": index } as CSSProperties}>{child}</span>)}
    </span>}
  </span>
}
