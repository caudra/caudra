const EDGE_PX = 24
const MIN_DISTANCE_PX = 64

export type Point = { x: number; y: number }

export function isEdgeSwipe(start: Point, end: Point): boolean {
  const distance = end.x - start.x
  return (
    start.x <= EDGE_PX && distance >= MIN_DISTANCE_PX && Math.abs(end.y - start.y) * 2 < distance
  )
}
