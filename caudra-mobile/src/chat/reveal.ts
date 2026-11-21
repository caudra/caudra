/** How wide the button a swipe reveals is, and so how far the row slides to show it. */
export const REVEAL_PX = 88
/** How far a finger moves sideways before the row, not the list, takes it. */
export const SWIPE_SLOP = 12

/** Where a row sits while a finger has moved it `dx` from where it rested, open or shut: never past its button, never right of its place. */
export function revealOffset(dx: number, open: boolean): number {
  return Math.min(0, Math.max(-REVEAL_PX, (open ? -REVEAL_PX : 0) + dx))
}

/** Whether a row a finger let go of `dx` from where it rested stays open on its button: once more than half of it shows. */
export function revealedAfter(dx: number, open: boolean): boolean {
  return revealOffset(dx, open) < -REVEAL_PX / 2
}
