import { useRef, type KeyboardEvent as ReactKeyboardEvent } from "react"

const passedOn = new WeakSet<Event>()

/** Marks an Escape that a tooltip took after it closed. Radix gives Escape
 * to the newest layer only, and a closed tooltip stays a layer while it
 * fades out. A dialog its trigger opens becomes the newest layer only when
 * React next updates the layer stack, so until then the tooltip takes the
 * Escape meant for the dialog. */
export function passOnEscape(event: Event) {
  passedOn.add(event)
}

/** Whether `onEscapeKeyDown` keeps the dialog open on `event`, asked on a
 * copy because a tooltip may already have prevented the event itself. */
function keeps(onEscapeKeyDown: ((event: KeyboardEvent) => void) | undefined, event: KeyboardEvent): boolean {
  if (!onEscapeKeyDown) return false
  const probe = new KeyboardEvent(event.type, event)
  Object.defineProperty(probe, "target", { value: event.target })
  onEscapeKeyDown(probe)
  return probe.defaultPrevented
}

/** Closes a dialog on an Escape its own layer never saw: one pressed before
 * Radix makes it the newest layer, or one a closed tooltip took. `close`
 * goes on a hidden close control, and the handlers on the dialog's content. */
export function useEscapeFallback(onEscapeKeyDown?: (event: KeyboardEvent) => void) {
  const close = useRef<HTMLButtonElement>(null)
  const seen = useRef<Event | null>(null)
  return {
    close,
    onEscapeKeyDown: (event: KeyboardEvent) => {
      seen.current = event
      onEscapeKeyDown?.(event)
    },
    onKeyDown: (event: ReactKeyboardEvent) => {
      const native = event.nativeEvent
      if (event.key !== "Escape" || seen.current === native) return
      if (native.defaultPrevented && !passedOn.has(native)) return
      if (!keeps(onEscapeKeyDown, native)) close.current?.click()
    },
  }
}
