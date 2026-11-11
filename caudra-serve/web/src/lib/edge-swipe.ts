const EDGE_PX = 24
const MIN_DISTANCE_PX = 64

export type Point = { x: number; y: number }
export type SwipeDirection = "left" | "right"

export function isEdgeSwipe(start: Point, end: Point): boolean {
  const distance = end.x - start.x
  return (
    start.x <= EDGE_PX && distance >= MIN_DISTANCE_PX && Math.abs(end.y - start.y) * 2 < distance
  )
}

/** The way a mostly horizontal swipe went, or null. A rightward swipe from
 * the screen's left edge is the edge swipe back, so it is none. */
export function horizontalSwipe(start: Point, end: Point): SwipeDirection | null {
  const distance = Math.abs(end.x - start.x)
  if (distance < MIN_DISTANCE_PX || Math.abs(end.y - start.y) * 2 >= distance) return null
  if (end.x < start.x) return "left"
  return isEdgeSwipe(start, end) ? null : "right"
}
