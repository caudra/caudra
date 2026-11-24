import { useRef, type MouseEvent, type PointerEvent } from "react"

import { SLOP_PX, type Point } from "#web/lib/edge-swipe"

export const SETTLE_EASING = "cubic-bezier(0.32, 0.72, 0, 1)"
const OPEN_DIALOG = '[role="dialog"], [role="alertdialog"]'
const SCROLLING_OVERFLOW = new Set(["auto", "scroll"])
const MIN_SETTLE_MS = 180
const MAX_SETTLE_MS = 300
/** How far back a release looks to measure how fast the finger moved. */
const VELOCITY_WINDOW_MS = 100
const MATRIX = "matrix("
const MATRIX_TRANSLATE = { x: 4, y: 5 } as const
export const TRANSLATE = { x: "translateX", y: "translateY" } as const

export type Axis = "x" | "y"
export type Sample = { at: number; time: number }
/** What a finger that has moved does: nothing yet, drag along the axis, or scroll the other way. */
type Intent = "undecided" | "drag" | "scroll"

export const pointOf = (event: PointerEvent): Point => ({ x: event.clientX, y: event.clientY })

/** Whether a finger put down on `surface` must leave it alone: a dialog the
 * surface is not in is open, or text is selected. */
export function dragRefused(surface: Element): boolean {
  return getSelection()?.isCollapsed === false || [...document.querySelectorAll(OPEN_DIALOG)].some(dialog => !dialog.contains(surface))
}

/** Whether `target` sits in something under `root` that scrolls along `axis`, where a drag scrolls instead. */
export function scrollsAlong(target: EventTarget, root: Element, axis: Axis): boolean {
  for (let element = target instanceof Element ? target : null; element && element !== root; element = element.parentElement) {
    const scrolls = axis === "x" ? element.scrollWidth > element.clientWidth : element.scrollHeight > element.clientHeight
    if (scrolls && SCROLLING_OVERFLOW.has(getComputedStyle(element)[axis === "x" ? "overflowX" : "overflowY"])) return true
  }
  return false
}

export function intentOf(start: Point, now: Point, axis: Axis): Intent {
  const along = Math.abs(now[axis] - start[axis])
  const across = Math.abs(axis === "x" ? now.y - start.y : now.x - start.x)
  if (Math.max(along, across) < SLOP_PX) return "undecided"
  return along > across ? "drag" : "scroll"
}

/** Where `element` shows along `axis` now, partway through a transition of its transform. */
export function shownOffset(element: HTMLElement, axis: Axis): number {
  const { transform } = getComputedStyle(element)
  return transform.startsWith(MATRIX) ? Number(transform.slice(MATRIX.length, -1).split(",")[MATRIX_TRANSLATE[axis]]) : 0
}

/** How long something takes to travel `distance` pixels after a finger let it go at `velocity`. */
export function settleDuration(distance: number, velocity: number): number {
  return Math.min(MAX_SETTLE_MS, Math.max(MIN_SETTLE_MS, distance / Math.abs(velocity)))
}

/** `samples` with `now` added and the ones too old to measure speed by dropped. */
export function sampled(samples: Sample[], now: Sample): Sample[] {
  return [...samples.filter(sample => now.time - sample.time <= VELOCITY_WINDOW_MS), now]
}

/** Pixels per millisecond the finger moved over the last few moves before `end`. */
export function speed(samples: Sample[], end: Sample): number {
  const first = samples.find(sample => end.time - sample.time <= VELOCITY_WINDOW_MS)
  return first && end.time > first.time ? (end.at - first.at) / (end.time - first.time) : 0
}

/** Whether a change to `element`'s transform runs a transition, which reduced effects and reduced
 * motion take away. A style that names no transition at all, as a test DOM's, counts as one. */
function transitionsTransform(element: HTMLElement): boolean {
  const { transitionProperty, transitionDuration, transitionDelay } = getComputedStyle(element)
  if (!transitionProperty) return true
  const index = transitionProperty.split(",").findLastIndex(name => ["transform", "all"].includes(name.trim()))
  const at = (list: string) => { const values = list.split(","); return parseFloat(values[index % values.length]) }
  return index >= 0 && (at(transitionDuration) > 0 || at(transitionDelay) > 0)
}

/** Runs `done` once `element`'s transform transition ends or is cancelled, or in a microtask when
 * the transform just set runs none. */
export function afterTransform(element: HTMLElement, done: () => void): AbortController {
  const controller = new AbortController()
  const finish = () => {
    if (controller.signal.aborted) return
    controller.abort()
    done()
  }
  if (!transitionsTransform(element)) {
    queueMicrotask(finish)
    return controller
  }
  const ended = (event: Event) => { if (event.target === element && (event as TransitionEvent).propertyName === "transform") finish() }
  element.addEventListener("transitionend", ended, { signal: controller.signal })
  element.addEventListener("transitioncancel", ended, { signal: controller.signal })
  return controller
}

/** Whether a click comes from a key or assistive technology, which no finger lifting sends. */
export const pressedWithoutPointer = (event: { detail: number }) => event.detail === 0

/** Swallows the click a gesture ends with, so it does not also press what the
 * finger lifted from. The next pointer put down, or a click from a key, forgets it. */
export function useClickGuard() {
  const armed = useRef(false)
  return {
    arm: () => { armed.current = true },
    disarm: () => { armed.current = false },
    onClickCapture(event: MouseEvent) {
      if (!armed.current) return
      armed.current = false
      if (pressedWithoutPointer(event)) return
      event.preventDefault()
      event.stopPropagation()
    },
  }
}
