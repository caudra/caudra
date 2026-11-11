export const EDGE_PX = 24
const MIN_DISTANCE_PX = 64
/** How far a finger moves before a drag counts as sideways or as a scroll. */
export const SLOP_PX = 10
/** The share of the width past which letting go turns the page. */
const TURN_FRACTION = 0.35
/** The speed, in pixels per millisecond, at which a flick turns the page however short it was. */
const FLICK_SPEED = 0.4
/** The share of the width a page stretches toward when there is nothing to turn to. */
const STRETCH_FRACTION = 0.25

export type Point = { x: number; y: number }
/** Where a released page goes: to the newer commit on its left, the older one on its right, or back. */
export type Settle = "newer" | "older" | "back"

export function isEdgeSwipe(start: Point, end: Point): boolean {
  const distance = end.x - start.x
  return (
    start.x <= EDGE_PX && distance >= MIN_DISTANCE_PX && Math.abs(end.y - start.y) * 2 < distance
  )
}

/** How far a page dragged `offset` pixels moves when nothing waits on that
 * side: less and less the further the finger goes. */
export function rubberBand(offset: number, width: number): number {
  const limit = width * STRETCH_FRACTION
  return Math.sign(offset) * limit * (1 - 1 / (Math.abs(offset) / limit + 1))
}

/** Where a page let go at `offset`, moving at `velocity` pixels per
 * millisecond, goes. A page dragged right shows the newer commit. */
export function settleSwipe({ offset, velocity, width, newer, older }: { offset: number; velocity: number; width: number; newer: boolean; older: boolean }): Settle {
  const target = offset > 0 ? "newer" : "older"
  if (offset === 0 || !(target === "newer" ? newer : older)) return "back"
  const flick = Math.abs(velocity) >= FLICK_SPEED
  if (flick && Math.sign(velocity) !== Math.sign(offset)) return "back"
  return flick || Math.abs(offset) >= width * TURN_FRACTION ? target : "back"
}
