import { useEffect, useRef, useState, type MouseEvent, type PointerEvent } from "react"

import { EDGE_PX, rubberBand, settleSwipe, SLOP_PX, type Point, type Settle } from "@/lib/edge-swipe"

const OPEN_DIALOG = '[role="dialog"], [role="alertdialog"]'
const SIDEWAYS_OVERFLOW = new Set(["auto", "scroll"])
const SETTLE_EASING = "cubic-bezier(0.32, 0.72, 0, 1)"
const MIN_SETTLE_MS = 180
const MAX_SETTLE_MS = 300
/** How far back a release looks to measure how fast the finger moved. */
const VELOCITY_WINDOW_MS = 100
const MATRIX = "matrix("
const MATRIX_TRANSLATE_X = 4

type Sample = { x: number; time: number }
type Gesture = { pointer: number; start: Point; base: number; dragging: boolean; samples: Sample[] }
export type Turn = Exclude<Settle, "back">

/** Whether `target` sits in something under `root` that scrolls sideways, where a drag scrolls instead. */
function scrollsSideways(target: EventTarget, root: Element): boolean {
  for (let element = target instanceof Element ? target : null; element && element !== root; element = element.parentElement) {
    if (element.scrollWidth > element.clientWidth && SIDEWAYS_OVERFLOW.has(getComputedStyle(element).overflowX)) return true
  }
  return false
}

/** Where `element` shows now, partway through a transition of its transform. */
function shownOffset(element: HTMLElement): number {
  const { transform } = getComputedStyle(element)
  return transform.startsWith(MATRIX) ? Number(transform.slice(MATRIX.length, -1).split(",")[MATRIX_TRANSLATE_X]) : 0
}

/** How long a page takes to travel `distance` pixels after a finger let it go at `velocity`. */
function settleDuration(distance: number, velocity: number): number {
  return Math.min(MAX_SETTLE_MS, Math.max(MIN_SETTLE_MS, distance / Math.abs(velocity)))
}

/** Pixels per millisecond the finger moved over the last few moves before `end`. */
function speed(samples: Sample[], end: Sample): number {
  const first = samples.find(sample => end.time - sample.time <= VELOCITY_WINDOW_MS)
  return first && end.time > first.time ? (end.x - first.x) / (end.time - first.time) : 0
}

/** A page a finger drags sideways, with the newer commit waiting on its left
 * and the older one on its right. Let go far enough or fast enough, it slides
 * the rest of the way and `onTurn` names the commit it turned to; else it
 * springs back. A side with no commit stretches. Only touch drags it, and
 * moves change the track's transform without rendering. */
export function useSwipePager({ newer, older, onTurn }: { newer: boolean; older: boolean; onTurn: (to: Turn) => void }) {
  const track = useRef<HTMLDivElement>(null)
  const gesture = useRef<Gesture | null>(null)
  const offset = useRef(0)
  const turning = useRef(false)
  const settling = useRef<AbortController | null>(null)
  const dragged = useRef(false)
  const [peeking, setPeeking] = useState(false)
  useEffect(() => () => settling.current?.abort(), [])

  const place = (to: number, duration = 0) => {
    const element = track.current!
    element.style.transition = duration ? `transform ${duration}ms ${SETTLE_EASING}` : ""
    element.style.transform = to ? `translateX(${to}px)` : ""
    offset.current = to
  }

  const settle = (to: Settle, width: number, velocity: number) => {
    const element = track.current!
    const target = to === "newer" ? width : to === "older" ? -width : 0
    const done = () => {
      settling.current = null
      turning.current = false
      if (to !== "back") { onTurn(to); return }
      place(0)
      setPeeking(false)
    }
    const distance = Math.abs(target - offset.current)
    if (distance === 0) { done(); return }
    const controller = new AbortController()
    settling.current = controller
    turning.current = to !== "back"
    const finish = (event: Event) => {
      if (event.target !== element || (event as TransitionEvent).propertyName !== "transform") return
      controller.abort()
      done()
    }
    element.addEventListener("transitionend", finish, { signal: controller.signal })
    element.addEventListener("transitioncancel", finish, { signal: controller.signal })
    place(target, settleDuration(distance, velocity))
  }

  const release = (event: PointerEvent<HTMLElement>, cancelled: boolean) => {
    const current = gesture.current
    if (current?.pointer !== event.pointerId) return
    gesture.current = null
    event.currentTarget.style.userSelect = ""
    const width = event.currentTarget.clientWidth
    if (!current.dragging) {
      if (offset.current !== 0) settle("back", width, 0)
      return
    }
    dragged.current = true
    const velocity = cancelled ? 0 : speed(current.samples, { x: event.clientX, time: event.timeStamp })
    settle(cancelled ? "back" : settleSwipe({ offset: offset.current, velocity, width, newer, older }), width, velocity)
  }

  const surface = {
    onPointerDown(event: PointerEvent<HTMLElement>) {
      if (event.pointerType !== "touch" || !event.isPrimary || turning.current) return
      dragged.current = false
      if (document.querySelector(OPEN_DIALOG) || getSelection()?.isCollapsed === false || event.clientX <= EDGE_PX || scrollsSideways(event.target, event.currentTarget)) return
      if (settling.current) {
        settling.current.abort()
        settling.current = null
        place(shownOffset(track.current!))
      }
      gesture.current = { pointer: event.pointerId, start: { x: event.clientX, y: event.clientY }, base: offset.current, dragging: false, samples: [] }
    },
    onPointerMove(event: PointerEvent<HTMLElement>) {
      const current = gesture.current
      if (current?.pointer !== event.pointerId) return
      const across = event.clientX - current.start.x
      if (!current.dragging) {
        const down = event.clientY - current.start.y
        if (Math.max(Math.abs(across), Math.abs(down)) < SLOP_PX) return
        if (Math.abs(down) >= Math.abs(across)) {
          gesture.current = null
          if (offset.current !== 0) settle("back", event.currentTarget.clientWidth, 0)
          return
        }
        current.dragging = true
        current.start = { x: event.clientX, y: event.clientY }
        event.currentTarget.setPointerCapture(event.pointerId)
        event.currentTarget.style.userSelect = "none"
        setPeeking(true)
        return
      }
      const raw = current.base + across
      place(raw === 0 || (raw > 0 ? newer : older) ? raw : rubberBand(raw, event.currentTarget.clientWidth))
      const now = { x: event.clientX, time: event.timeStamp }
      current.samples = [...current.samples.filter(sample => now.time - sample.time <= VELOCITY_WINDOW_MS), now]
    },
    onPointerUp: (event: PointerEvent<HTMLElement>) => release(event, false),
    onPointerCancel: (event: PointerEvent<HTMLElement>) => release(event, true),
    onClickCapture(event: MouseEvent) {
      if (!dragged.current) return
      dragged.current = false
      event.preventDefault()
      event.stopPropagation()
    },
  }
  return { surface, track, peeking }
}
