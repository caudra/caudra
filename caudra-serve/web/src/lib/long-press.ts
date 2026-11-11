import { useEffect, useRef, type PointerEvent } from "react"

import { intentOf, pointOf, useClickGuard } from "@/lib/drag"
import type { Point } from "@/lib/edge-swipe"

/** How long a finger rests before a press opens a menu, as long as Radix's context menus wait. */
export const LONG_PRESS_MS = 700

/** Runs `onPress` when a finger rests on the element, where a touch screen
 * has no right click, and swallows the click it lifts with. Moving the
 * finger, a second finger, or lifting it first, is no press. */
export function useLongPress(onPress: () => void) {
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const start = useRef<Point | null>(null)
  const latest = useRef(onPress)
  latest.current = onPress
  const click = useClickGuard()
  const cancel = () => {
    clearTimeout(timer.current)
    start.current = null
  }
  useEffect(() => cancel, [])
  return {
    onPointerDown(event: PointerEvent) {
      cancel()
      click.disarm()
      if (event.pointerType !== "touch" || !event.isPrimary) return
      start.current = pointOf(event)
      timer.current = setTimeout(() => {
        start.current = null
        click.arm()
        latest.current()
      }, LONG_PRESS_MS)
    },
    onPointerMove(event: PointerEvent) {
      if (start.current && intentOf(start.current, pointOf(event), "x") !== "undecided") cancel()
    },
    onPointerUp: cancel,
    onPointerCancel: cancel,
    onClickCapture: click.onClickCapture,
  }
}
