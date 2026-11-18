import { useRef, useState } from "react"
import { point } from "./input"
import type { ShotArea } from "@/browser/schema"

/** The smallest side of an area, in viewport CSS pixels: `MIN_SHOT_SIDE` in `caudra-browser/src/screenshot.rs`. */
export const MIN_AREA_SIDE = 4

type Region = Extract<ShotArea, { kind: "region" }>
type Size = { width: number; height: number }
/** Area mode as a view sees it: a drag over the page picks a region of its viewport. */
export type AreaControl = {
  select: (area: Region) => void
  cancel: () => void
}
/** The element that shows the page, and the viewport it shows, in CSS pixels. */
export type PageBox = () => { rect: DOMRect; viewport: Size } | null
type Drag = { id: number; from: [number, number]; to: [number, number] }

/** The viewport region between two client points, or null when it is too small to capture. */
export function regionBetween(
  from: [number, number],
  to: [number, number],
  rect: DOMRect,
  viewport: Size
): Region | null {
  const start = point(from[0], from[1], rect, viewport)
  const end = point(to[0], to[1], rect, viewport)
  const width = Math.abs(end.x - start.x)
  const height = Math.abs(end.y - start.y)
  if (width < MIN_AREA_SIDE || height < MIN_AREA_SIDE) return null
  return { kind: "region", x: Math.min(start.x, end.x), y: Math.min(start.y, end.y), width, height }
}

/** Covers the page while the user drags out an area, so no pointer input reaches it. */
export function AreaSelect({ control, page }: { control: AreaControl; page: PageBox }) {
  const layer = useRef<HTMLDivElement>(null)
  const [drag, setDrag] = useState<Drag | null>(null)
  const at = (event: React.PointerEvent): [number, number] => [event.clientX, event.clientY]
  const finish = (event: React.PointerEvent) => {
    if (!drag || drag.id !== event.pointerId) return
    setDrag(null)
    const shown = page()
    const region = shown && regionBetween(drag.from, at(event), shown.rect, shown.viewport)
    if (region) control.select(region)
    else control.cancel()
  }
  const box = (() => {
    const origin = layer.current?.getBoundingClientRect()
    if (!drag || !origin) return null
    const [left, right] = [drag.from[0], drag.to[0]].sort((a, b) => a - b)
    const [top, bottom] = [drag.from[1], drag.to[1]].sort((a, b) => a - b)
    return { left: left - origin.left, top: top - origin.top, width: right - left, height: bottom - top }
  })()
  return (
    <div
      ref={layer}
      className="browser-area-select"
      data-testid="browser-area-select"
      onPointerDown={(event) => {
        if (drag || event.button !== 0) return
        event.preventDefault()
        event.currentTarget.setPointerCapture(event.pointerId)
        setDrag({ id: event.pointerId, from: at(event), to: at(event) })
      }}
      onPointerMove={(event) => {
        if (drag?.id === event.pointerId) setDrag({ ...drag, to: at(event) })
      }}
      onPointerUp={finish}
      onPointerCancel={() => {
        setDrag(null)
        control.cancel()
      }}
      onContextMenu={(event) => event.preventDefault()}
    >
      {box && <div className="browser-area-box" style={box} />}
    </div>
  )
}
