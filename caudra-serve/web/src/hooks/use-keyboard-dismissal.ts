import { useEffect } from "react"

import { SLOP_PX } from "#web/lib/edge-swipe"
import { LONG_PRESS_MS } from "#web/lib/long-press"
import { hideKeyboard, INTERACTIVE, isTextField, KEEPS_KEYBOARD, KEYBOARD_SURFACES } from "#web/lib/soft-keyboard"

type Touch = { x: number; y: number; time: number; target: EventTarget | null; moved: boolean }

/** Whether `target` lies outside what the focused field belongs to, while a field has the keyboard. */
function awayFromField(target: EventTarget | null): boolean {
  const active = document.activeElement
  if (!isTextField(active)) return false
  const surface = active.closest(KEYBOARD_SURFACES) ?? active
  return !(target instanceof Node && surface.contains(target))
}

/** Puts the on-screen keyboard away as a native app does: a finger that drags, or taps
 * beside the controls, away from the focused field. A control marked `KEEPS_KEYBOARD`
 * takes a press without taking the focus. */
export function useKeyboardDismissal() {
  useEffect(() => {
    let touch: Touch | null = null
    const start = (event: TouchEvent) => {
      const finger = event.touches[0]
      touch =
        event.touches.length === 1 && finger && awayFromField(event.target)
          ? { x: finger.clientX, y: finger.clientY, time: event.timeStamp, target: event.target, moved: false }
          : null
    }
    const move = (event: TouchEvent) => {
      const finger = event.touches[0]
      if (!touch || touch.moved) return
      if (event.touches.length !== 1 || !finger) {
        touch = null
        return
      }
      if (Math.hypot(finger.clientX - touch.x, finger.clientY - touch.y) < SLOP_PX) return
      touch.moved = true
      hideKeyboard()
    }
    const end = (event: TouchEvent) => {
      const tap = touch
      touch = null
      if (!tap || tap.moved || event.timeStamp - tap.time >= LONG_PRESS_MS) return
      if (!(tap.target instanceof Element && tap.target.closest(INTERACTIVE))) hideKeyboard()
    }
    const cancel = () => {
      touch = null
    }
    const keep = (event: PointerEvent) => {
      if (event.target instanceof Element && event.target.closest(`[${KEEPS_KEYBOARD}]`) && isTextField(document.activeElement))
        event.preventDefault()
    }
    const passive = { capture: true, passive: true }
    document.addEventListener("touchstart", start, passive)
    document.addEventListener("touchmove", move, passive)
    document.addEventListener("touchend", end, passive)
    document.addEventListener("touchcancel", cancel, passive)
    document.addEventListener("pointerdown", keep, true)
    return () => {
      document.removeEventListener("touchstart", start, passive)
      document.removeEventListener("touchmove", move, passive)
      document.removeEventListener("touchend", end, passive)
      document.removeEventListener("touchcancel", cancel, passive)
      document.removeEventListener("pointerdown", keep, true)
    }
  }, [])
}
