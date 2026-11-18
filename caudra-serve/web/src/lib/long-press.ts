import { useEffect, useRef, type PointerEvent } from "react"

import { intentOf, pointOf, pressedWithoutPointer } from "#web/lib/drag"
import type { Point } from "#web/lib/edge-swipe"

/** How long a finger rests before a press opens a menu, as long as Radix's context menus wait. */
export const LONG_PRESS_MS = 700
/** Keeps a held finger from selecting text or opening the browser's own menu, so the press opens the row's. */
export const HOLD_FOR_MENU = "pointer-coarse:select-none pointer-coarse:[-webkit-touch-callout:none]"
/** Where a held finger places the caret rather than opens a menu. */
const EDITABLE = "input, textarea, [contenteditable]"

/** Swallows the click a held finger lifts with, wherever it lands: the press
 * may have swapped the row for another element. Some browsers send no click
 * after a long press, so the next pointer put down, or a click from a key,
 * lets go of it. */
function swallowNextClick() {
  const swallow = (event: MouseEvent) => {
    release()
    if (pressedWithoutPointer(event)) return
    event.preventDefault()
    event.stopPropagation()
  }
  const release = () => {
    window.removeEventListener("click", swallow, true)
    window.removeEventListener("pointerdown", release, true)
  }
  window.addEventListener("click", swallow, true)
  window.addEventListener("pointerdown", release, true)
}

/** Runs `onPress` with the element a finger rests on, where a touch screen
 * has no right click, and swallows the click it lifts with. Moving the
 * finger, a second finger, lifting it first, or holding it in a text field,
 * is no press. */
export function useLongPress(onPress: (target: Element) => void) {
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const start = useRef<Point | null>(null)
  const latest = useRef(onPress)
  latest.current = onPress
  const cancel = () => {
    clearTimeout(timer.current)
    start.current = null
  }
  useEffect(() => cancel, [])
  return {
    onPointerDown(event: PointerEvent) {
      cancel()
      if (event.pointerType !== "touch" || !event.isPrimary || !(event.target instanceof Element) || event.target.closest(EDITABLE)) return
      const target = event.target
      start.current = pointOf(event)
      timer.current = setTimeout(() => {
        start.current = null
        swallowNextClick()
        latest.current(target)
      }, LONG_PRESS_MS)
    },
    onPointerMove(event: PointerEvent) {
      if (start.current && intentOf(start.current, pointOf(event), "x") !== "undecided") cancel()
    },
    onPointerUp: cancel,
    onPointerCancel: cancel,
  }
}
