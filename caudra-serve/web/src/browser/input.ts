import type { ClientMessage } from "./schema"

type Size = { width: number; height: number }
type Rect = Size & { left: number; top: number }
type Modifiers = Pick<KeyboardEvent, "altKey" | "ctrlKey" | "metaKey" | "shiftKey">
type Key = Pick<KeyboardEvent, "key" | "code" | "keyCode" | "location" | "repeat"> & Modifiers
const MOUSE_BUTTONS = ["left", "middle", "right", "back", "forward"] as const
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

export function mouseButton(button: number) {
  return MOUSE_BUTTONS[button] ?? "none"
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
