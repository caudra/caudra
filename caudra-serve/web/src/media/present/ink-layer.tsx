import { memo, useLayoutEffect, useReducer, useRef, useState, type PointerEvent, type RefObject, type SVGProps } from "react"

import { randomId } from "@/lib/random-id"
import { eraserSteps, INK_OPACITY, INK_WIDTH, inkColor, strokePath, takesPoint, touches, type InkColor, type InkTool, type Stroke } from "./ink"
import { SHOWN_PICTURE } from "./laser"
import { slidePoint } from "./sync"

/** The `buttons` bit a stylus held with its eraser end down sets. */
const STYLUS_ERASER = 32
/** What makes the picture under the layer move or resize, after which the layer measures it again. */
const PICTURE_EVENTS = ["load", "animationend", "transitionend"] as const

type Theme = "light" | "dark"
type Area = Pick<DOMRect, "left" | "top" | "width" | "height">
type Drag = { pointer: number; stroke: Stroke } | { pointer: number; erasing: Set<string>; at: [number, number] | null }

/** How a layer draws: in ink mode, `active`, a drag draws with `tool` in `color` or, `erasing`, takes
 * whole strokes away; with `stylus` a stylus draws while ink mode is off. Each stroke drawn goes to
 * `add`, each drag's erased strokes to `erase`, and the stroke as it grows to `live`, null when it
 * goes without being added. */
export interface InkPen {
  active: boolean
  tool: InkTool
  erasing: boolean
  color: InkColor
  stylus: boolean
  add: (stroke: Stroke) => void
  erase: (ids: ReadonlySet<string>) => void
  live: (stroke: Stroke | null) => void
}

/** `strokes`, and a `live` stroke someone else draws, over the picture of the slide shown in the
 * positioned element around the layer, on a slide `aspect` times as wide as tall. With `pen` the layer
 * draws, as `InkPen` says, and passes any other pointer on to the element around it. Once a stylus
 * has drawn, a touch never draws, as it is the hand that holds the stylus. */
export function InkLayer({ strokes, live = null, aspect, theme, pen }: { strokes: readonly Stroke[]; live?: Stroke | null; aspect: number; theme: Theme; pen?: InkPen }) {
  const layer = useRef<HTMLDivElement>(null)
  const surface = useRef<SVGSVGElement>(null)
  const drag = useRef<Drag | null>(null)
  const stylusSeen = useRef(false)
  const [, redraw] = useReducer((count: number) => count + 1, 0)
  const area = usePictureArea(layer)

  const follow = (held: Drag, event: PointerEvent) => {
    const bounds = surface.current!.getBoundingClientRect()
    const moves = event.nativeEvent.getCoalescedEvents?.() ?? []
    for (const { clientX, clientY } of moves.length > 0 ? moves : [event]) {
      const [x, y] = [share((clientX - bounds.left) / bounds.width), share((clientY - bounds.top) / bounds.height)]
      if ("stroke" in held) {
        if (takesPoint(held.stroke.points, x, y, aspect)) held.stroke.points.push(x, y)
      } else {
        for (const [ex, ey] of eraserSteps(held.at, x, y, aspect)) for (const stroke of strokes) if (!held.erasing.has(stroke.id) && touches(stroke, ex, ey, aspect)) held.erasing.add(stroke.id)
        held.at = [x, y]
      }
    }
    if ("stroke" in held) pen?.live(held.stroke)
    redraw()
  }
  const dragOf = (event: PointerEvent) => (drag.current?.pointer === event.pointerId ? drag.current : null)
  const release = (event: PointerEvent, kept: boolean) => {
    const done = dragOf(event)
    if (!done || !pen) return
    drag.current = null
    if ("stroke" in done) {
      if (kept) pen.add(done.stroke)
      else pen.live(null)
    } else if (kept && done.erasing.size > 0) pen.erase(done.erasing)
    redraw()
  }

  const drawn = drag.current && "stroke" in drag.current ? drag.current.stroke : live
  const erasing = drag.current && "erasing" in drag.current ? drag.current.erasing : null
  return (
    <div
      ref={layer}
      className={`absolute inset-0 z-10 ${pen ? "" : "pointer-events-none"} ${pen?.active ? "cursor-crosshair" : ""}`}
      data-testid="ink-layer"
      data-drawing={pen?.active ? (pen.erasing ? "eraser" : pen.tool) : undefined}
      onPointerDown={(event) => {
        if (!pen || drag.current) return
        const stylus = event.pointerType === "pen"
        if (stylus) stylusSeen.current = true
        else if (event.pointerType === "touch" && stylusSeen.current) {
          if (pen.active) event.stopPropagation()
          return
        }
        if (!pen.active && !(stylus && pen.stylus)) return
        if (event.pointerType === "mouse" && event.button !== 0) return
        const bounds = surface.current?.getBoundingClientRect()
        const start = bounds ? slidePoint(bounds, event.clientX, event.clientY) : null
        if (start === null && !pen.active) return
        event.stopPropagation()
        if (start === null) return
        event.currentTarget.setPointerCapture(event.pointerId)
        const erases = (pen.active && pen.erasing) || (stylus && (event.buttons & STYLUS_ERASER) !== 0)
        drag.current = erases ? { pointer: event.pointerId, erasing: new Set(), at: null } : { pointer: event.pointerId, stroke: { id: randomId(), tool: pen.tool, color: pen.color, points: [] } }
        follow(drag.current, event)
      }}
      onPointerMove={(event) => {
        const dragging = dragOf(event)
        if (dragging) follow(dragging, event)
      }}
      onPointerUp={(event) => release(event, true)}
      onPointerCancel={(event) => release(event, false)}
    >
      <svg
        ref={surface}
        className="pointer-events-none absolute overflow-visible"
        style={area ? { left: area.left, top: area.top, width: area.width, height: area.height } : { display: "none" }}
        viewBox={`0 0 1 ${1 / aspect}`}
        aria-hidden
      >
        {strokes.map((stroke) => (erasing?.has(stroke.id) ? null : <InkPath key={stroke.id} stroke={stroke} aspect={aspect} theme={theme} />))}
        {drawn && !strokes.some(({ id }) => id === drawn.id) && <path {...pathOf(drawn, aspect, theme)} data-testid="ink-live" />}
      </svg>
    </div>
  )
}

/** A stroke on the page, which never changes, so it draws again only when the slide's shape or the
 * theme does. */
const InkPath = memo(function InkPath({ stroke, aspect, theme }: { stroke: Stroke; aspect: number; theme: Theme }) {
  return <path {...pathOf(stroke, aspect, theme)} data-testid="ink-stroke" />
})

function pathOf(stroke: Stroke, aspect: number, theme: Theme): SVGProps<SVGPathElement> {
  return {
    d: strokePath(stroke.points, aspect),
    fill: "none",
    stroke: inkColor(stroke.color, theme),
    strokeOpacity: INK_OPACITY[stroke.tool],
    strokeWidth: INK_WIDTH[stroke.tool],
    strokeLinecap: "round",
    strokeLinejoin: "round",
  }
}

/** Where the picture of the slide shown lies in `layer`, which covers the element that holds the
 * picture, or null while it shows none. */
function usePictureArea(layer: RefObject<HTMLDivElement | null>): Area | null {
  const [area, setArea] = useState<Area | null>(null)
  useLayoutEffect(() => {
    const shown = layer.current
    const holder = shown?.parentElement
    if (!shown || !holder) return
    const measure = () => {
      const picture = holder.querySelector(SHOWN_PICTURE)?.getBoundingClientRect()
      const outer = shown.getBoundingClientRect()
      const next = picture && picture.width > 0 && picture.height > 0 ? { left: picture.left - outer.left, top: picture.top - outer.top, width: picture.width, height: picture.height } : null
      setArea((last) => (last && next && last.left === next.left && last.top === next.top && last.width === next.width && last.height === next.height ? last : next))
    }
    measure()
    const resized = new ResizeObserver(measure)
    resized.observe(shown)
    const swapped = new MutationObserver((changes) => {
      if (changes.some(({ target }) => !shown.contains(target))) measure()
    })
    swapped.observe(holder, { childList: true, subtree: true })
    for (const type of PICTURE_EVENTS) holder.addEventListener(type, measure, true)
    return () => {
      resized.disconnect()
      swapped.disconnect()
      for (const type of PICTURE_EVENTS) holder.removeEventListener(type, measure, true)
    }
  }, [])
  return area
}

function share(value: number): number {
  return Math.max(0, Math.min(1, value))
}
