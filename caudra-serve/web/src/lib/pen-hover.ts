/** The pointer events that only hover, with no default action. */
const HOVER_EVENTS = ["pointerover", "pointerenter", "pointermove", "pointerout", "pointerleave"] as const
const PEN = "pen"
const MOUSE = "mouse"

function asMouse(event: PointerEvent): PointerEvent {
  return new PointerEvent(event.type, {
    bubbles: event.bubbles, cancelable: event.cancelable, composed: event.composed, view: event.view, detail: event.detail,
    screenX: event.screenX, screenY: event.screenY, clientX: event.clientX, clientY: event.clientY, movementX: event.movementX, movementY: event.movementY,
    button: event.button, buttons: event.buttons, relatedTarget: event.relatedTarget,
    ctrlKey: event.ctrlKey, shiftKey: event.shiftKey, altKey: event.altKey, metaKey: event.metaKey,
    pointerId: event.pointerId, width: event.width, height: event.height, pressure: event.pressure, tangentialPressure: event.tangentialPressure,
    tiltX: event.tiltX, tiltY: event.tiltY, twist: event.twist, isPrimary: event.isPrimary, pointerType: MOUSE,
  })
}

/** Sends a pen's hover events on as a mouse's. Some browsers, Brave on
 * Linux among them, report a mouse as a pen, and Radix menus and our own
 * hover states react only to a mouse. A pen hovers as a mouse does, so
 * treating it as one is right for a real pen too. */
export function treatPenHoverAsMouse(target: Window): () => void {
  const resend = (event: PointerEvent) => {
    if (event.pointerType !== PEN) return
    const [origin] = event.composedPath()
    if (!origin) return
    event.stopImmediatePropagation()
    origin.dispatchEvent(asMouse(event))
  }
  for (const type of HOVER_EVENTS) target.addEventListener(type, resend, { capture: true })
  return () => { for (const type of HOVER_EVENTS) target.removeEventListener(type, resend, { capture: true }) }
}
