import { useEffect, useRef, type PointerEvent } from "react"

import { afterTransform, dragRefused, intentOf, pointOf, sampled, scrollsAlong, SETTLE_EASING, settleDuration, shownOffset, speed, TRANSLATE, useClickGuard, type Axis, type Sample } from "@/lib/drag"
import { finishes, rubberBand, type Point } from "@/lib/edge-swipe"

const NO_TRANSITION = "none"

type Gesture = { pointer: number; start: Point; base: number; dragging: boolean; samples: Sample[] }

/** Lets a finger drag `target` along `axis` toward `direction`, where it
 * goes away. Let go far enough or fast enough, it slides out and
 * `onDismiss` runs; else it springs back. The other way, it stretches. Only
 * a touch on `surface` drags it, and moves change its transform without
 * rendering. A dismissed target turns its closing animation off, since it
 * has already left. */
export function useDragToDismiss<Target extends HTMLElement>({ axis, direction, onDismiss }: { axis: Axis; direction: 1 | -1; onDismiss: () => void }) {
  const target = useRef<Target>(null)
  const gesture = useRef<Gesture | null>(null)
  const offset = useRef(0)
  const leaving = useRef(false)
  const settling = useRef<AbortController | null>(null)
  const click = useClickGuard()
  useEffect(() => () => settling.current?.abort(), [])

  const sizeOf = (element: HTMLElement) => axis === "x" ? element.clientWidth : element.clientHeight
  const place = (to: number, transition: string) => {
    const element = target.current!
    element.style.transition = transition
    element.style.transform = to ? `${TRANSLATE[axis]}(${to}px)` : ""
    offset.current = to
  }

  const settle = (dismiss: boolean, velocity: number) => {
    const element = target.current!
    const goal = dismiss ? direction * sizeOf(element) : 0
    const done = () => {
      settling.current = null
      if (dismiss) {
        element.style.animation = "none"
        onDismiss()
        return
      }
      place(0, "")
    }
    const distance = Math.abs(goal - offset.current)
    if (distance === 0) { done(); return }
    settling.current = afterTransform(element, done)
    leaving.current = dismiss
    place(goal, `transform ${settleDuration(distance, velocity)}ms ${SETTLE_EASING}`)
  }

  const letGo = () => {
    gesture.current = null
    if (offset.current !== 0) settle(false, 0)
  }

  const release = (event: PointerEvent<HTMLElement>, cancelled: boolean) => {
    const current = gesture.current
    if (current?.pointer !== event.pointerId) return
    if (!current.dragging) { letGo(); return }
    gesture.current = null
    event.currentTarget.style.userSelect = ""
    click.arm()
    const velocity = cancelled ? 0 : speed(current.samples, { at: pointOf(event)[axis], time: event.timeStamp })
    settle(!cancelled && finishes({ offset: offset.current, velocity, size: sizeOf(target.current!), direction }), velocity)
  }

  const surface = {
    onPointerDown(event: PointerEvent<HTMLElement>) {
      if (event.pointerType !== "touch" || !event.isPrimary || leaving.current) return
      click.disarm()
      if (dragRefused(event.currentTarget) || scrollsAlong(event.target, event.currentTarget, axis)) return
      if (settling.current) {
        settling.current.abort()
        settling.current = null
        place(shownOffset(target.current!, axis), NO_TRANSITION)
      }
      gesture.current = { pointer: event.pointerId, start: pointOf(event), base: offset.current, dragging: false, samples: [] }
    },
    onPointerMove(event: PointerEvent<HTMLElement>) {
      const current = gesture.current
      if (current?.pointer !== event.pointerId) return
      if (!current.dragging) {
        const intent = intentOf(current.start, pointOf(event), axis)
        if (intent === "scroll") letGo()
        if (intent !== "drag") return
        current.dragging = true
        current.start = pointOf(event)
        event.currentTarget.setPointerCapture(event.pointerId)
        event.currentTarget.style.userSelect = "none"
        return
      }
      const at = pointOf(event)[axis]
      const raw = current.base + at - current.start[axis]
      place(Math.sign(raw) === direction ? raw : rubberBand(raw, sizeOf(target.current!)), NO_TRANSITION)
      current.samples = sampled(current.samples, { at, time: event.timeStamp })
    },
    onPointerUp: (event: PointerEvent<HTMLElement>) => release(event, false),
    onPointerCancel: (event: PointerEvent<HTMLElement>) => release(event, true),
    onClickCapture: click.onClickCapture,
  }
  return { surface, target }
}
