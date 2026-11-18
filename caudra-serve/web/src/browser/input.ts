import type { ClientMessage } from "@/browser/schema"

type Size = { width: number; height: number }
type Rect = Size & { left: number; top: number }
type Modifiers = Pick<KeyboardEvent, "altKey" | "ctrlKey" | "metaKey" | "shiftKey">
type Key = Pick<KeyboardEvent, "key" | "code" | "keyCode" | "location" | "repeat"> & Modifiers
const MOUSE_BUTTONS = ["left", "middle", "right", "back", "forward"] as const
const HELD_BUTTONS = [
  ["left", 1],
  ["right", 2],
  ["middle", 4],
  ["back", 8],
  ["forward", 16]
] as const
export const CLICK_INTERVAL_MS = 500
export const CLICK_SLOP_PX = 4
const LINE_HEIGHT = 20
const MIN_SIDE = 64
const MAX_SIDE = 4096

export function point(clientX: number, clientY: number, rect: Rect, viewport: Size) {
  return {
    x: Math.max(0, Math.min(viewport.width, ((clientX - rect.left) * viewport.width) / rect.width)),
    y: Math.max(
      0,
      Math.min(viewport.height, ((clientY - rect.top) * viewport.height) / rect.height)
    )
  }
}

export function modifiers(event: Modifiers) {
  return (
    Number(event.altKey) |
    (Number(event.ctrlKey) << 1) |
    (Number(event.metaKey) << 2) |
    (Number(event.shiftKey) << 3)
  )
}

/** The button a press or release changed, or the one a move holds down: Chromium drags, as when
 * selecting text, only on moves that name the held button. */
export function mouseButton(event: Pick<PointerEvent, "button" | "buttons">) {
  if (event.button >= 0) return MOUSE_BUTTONS[event.button] ?? "none"
  return HELD_BUTTONS.find(([, bit]) => event.buttons & bit)?.[0] ?? "none"
}

type ClientPoint = Pick<PointerEvent, "clientX" | "clientY">

function near(from: ClientPoint, to: ClientPoint) {
  return Math.hypot(to.clientX - from.clientX, to.clientY - from.clientY) <= CLICK_SLOP_PX
}

/** Counts clicks the way a browser does, because pointer events leave `detail` at 0: a press of
 * the same button soon after the last and close to it counts one more, a release carries its
 * press's count, and a move none. A release away from its press ends a drag, not a click, so
 * the next press counts from one. */
export function clickCounter() {
  let last: Pick<PointerEvent, "button" | "clientX" | "clientY" | "timeStamp"> | null = null
  let count = 0
  return (event: Pick<PointerEvent, "type" | "button" | "clientX" | "clientY" | "timeStamp">) => {
    if (event.type === "pointermove") return 0
    if (event.type !== "pointerdown") {
      if (last && !near(last, event)) last = null
      return count
    }
    const again =
      last !== null &&
      last.button === event.button &&
      event.timeStamp - last.timeStamp <= CLICK_INTERVAL_MS &&
      near(last, event)
    const { button, clientX, clientY, timeStamp } = event
    count = again ? count + 1 : 1
    last = { button, clientX, clientY, timeStamp }
    return count
  }
}

export function keyMessage(
  event: Key,
  down: boolean,
  text = true
): Extract<ClientMessage, { type: "key" }> {
  const printable = event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey
  return {
    type: "key",
    event: down ? "keyDown" : "keyUp",
    key: event.key,
    code: event.code,
    keyCode: event.keyCode,
    location: event.location,
    repeat: event.repeat,
    modifiers: modifiers(event),
    ...(down && text && (printable || event.key === "Enter")
      ? { text: event.key === "Enter" ? "\r" : event.key }
      : {})
  }
}

export function touchPoints(
  touches: Iterable<Pick<Touch, "clientX" | "clientY" | "identifier">>,
  rect: Rect,
  viewport: Size
) {
  return Array.from(touches, (touch) => ({
    ...point(touch.clientX, touch.clientY, rect, viewport),
    id: touch.identifier
  }))
}

export function wheelDelta(
  event: Pick<WheelEvent, "deltaX" | "deltaY" | "deltaMode">,
  height: number
) {
  const scale = event.deltaMode === 1 ? LINE_HEIGHT : event.deltaMode === 2 ? height : 1
  return { dx: event.deltaX * scale, dy: event.deltaY * scale }
}

export function resizeMessage(size: Size, dpr: number, mobile: boolean): ClientMessage {
  return {
    type: "resize",
    width: Math.min(MAX_SIDE, Math.max(MIN_SIDE, Math.round(size.width))),
    height: Math.min(MAX_SIDE, Math.max(MIN_SIDE, Math.round(size.height))),
    dpr,
    mobile
  }
}
