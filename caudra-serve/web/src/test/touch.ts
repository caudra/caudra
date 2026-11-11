import { act } from "react"

/** How far apart in time a finger's events land, so speeds read as a steady drag rather than a flick. */
const FRAME_MS = 16
let clock = 0

export type At = readonly [number, number]
export type Finger = { target: Element; init?: PointerEventInit }

/** Sends a finger's `type` event at `at` to `target`, a frame after the last one. */
export function touch(type: string, [x, y]: At, { target, init = {} }: Finger) {
  const event = new PointerEvent(type, { bubbles: true, cancelable: true, pointerId: 1, pointerType: "touch", isPrimary: true, clientX: x, clientY: y, ...init })
  Object.defineProperty(event, "timeStamp", { value: clock += FRAME_MS })
  target.dispatchEvent(event)
}

/** A finger put down on the first of `points` and moved through the rest a frame apart. */
export const hold = (points: At[], finger: Finger) => act(async () => {
  touch("pointerdown", points[0]!, finger)
  for (const point of points.slice(1)) touch("pointermove", point, finger)
})

export const lift = (at: At, finger: Finger, type = "pointerup") => act(async () => touch(type, at, finger))

/** The click a finger lifting from `target` sends; `element.click()` sends a key's. */
export const tap = (target: Element) => act(async () => {
  target.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }))
})

/** A finger dragged through `points` and lifted at the last. */
export async function drag(points: At[], finger: Finger) {
  await hold(points, finger)
  await lift(points.at(-1)!, finger)
}

/** Ends `element`'s transform transition. */
export const settled = (element: Element) => act(async () => {
  const event = new Event("transitionend")
  Object.defineProperty(event, "propertyName", { value: "transform" })
  element.dispatchEvent(event)
})
