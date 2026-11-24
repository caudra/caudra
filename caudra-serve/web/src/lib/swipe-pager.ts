import { useEffect, useRef, useState, type PointerEvent } from "react"

import { afterTransform, dragRefused, intentOf, pointOf, sampled, scrollsAlong, SETTLE_EASING, settleDuration, shownOffset, speed, useClickGuard, type Sample } from "#web/lib/drag"
import { EDGE_PX, rubberBand, settleSwipe, type Point, type Settle } from "#web/lib/edge-swipe"

type Gesture = { pointer: number; start: Point; base: number; dragging: boolean; samples: Sample[] }
export type Turn = Exclude<Settle, "back">

/** A page a finger drags sideways, with the previous page waiting on its left
 * and the next one on its right. Let go far enough or fast enough, it slides
 * the rest of the way and `onTurn` names the page it turned to; else it
 * springs back. A side with no page stretches. Only touch drags it, a second
 * finger gives the page back, and moves change the track's transform without
 * rendering. A turned track stays where it slid, so the caller shows the new
 * page with a fresh pager, as a `key` gives it. */
export function useSwipePager({ previous, next, onTurn, enabled = true }: { previous: boolean; next: boolean; onTurn: (to: Turn) => void; enabled?: boolean }) {
  const track = useRef<HTMLDivElement>(null)
  const gesture = useRef<Gesture | null>(null)
  const offset = useRef(0)
  const turning = useRef(false)
  const settling = useRef<AbortController | null>(null)
  const click = useClickGuard()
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
    const target = to === "previous" ? width : to === "next" ? -width : 0
    const done = () => {
      settling.current = null
      turning.current = false
      if (to !== "back") { onTurn(to); return }
      place(0)
      setPeeking(false)
    }
    const distance = Math.abs(target - offset.current)
    if (distance === 0) { done(); return }
    turning.current = to !== "back"
    place(target, settleDuration(distance, velocity))
    settling.current = afterTransform(element, done)
  }

  const letGo = (surface: HTMLElement) => {
    gesture.current = null
    surface.style.userSelect = ""
    if (offset.current !== 0) settle("back", surface.clientWidth, 0)
    else setPeeking(false)
  }

  const release = (event: PointerEvent<HTMLElement>, cancelled: boolean) => {
    const current = gesture.current
    if (current?.pointer !== event.pointerId) return
    if (!current.dragging) { letGo(event.currentTarget); return }
    gesture.current = null
    event.currentTarget.style.userSelect = ""
    click.arm()
    const width = event.currentTarget.clientWidth
    const velocity = cancelled ? 0 : speed(current.samples, { at: event.clientX, time: event.timeStamp })
    settle(cancelled ? "back" : settleSwipe({ offset: offset.current, velocity, width, previous, next }), width, velocity)
  }

  const surface = {
    onPointerDown(event: PointerEvent<HTMLElement>) {
      if (gesture.current && !event.isPrimary) { letGo(event.currentTarget); return }
      click.disarm()
      if (event.pointerType !== "touch" || !event.isPrimary || turning.current || !enabled) return
      if (dragRefused(event.currentTarget) || event.clientX <= EDGE_PX || scrollsAlong(event.target, event.currentTarget, "x")) return
      if (settling.current) {
        settling.current.abort()
        settling.current = null
        place(shownOffset(track.current!, "x"))
      }
      gesture.current = { pointer: event.pointerId, start: pointOf(event), base: offset.current, dragging: false, samples: [] }
    },
    onPointerMove(event: PointerEvent<HTMLElement>) {
      const current = gesture.current
      if (current?.pointer !== event.pointerId) return
      if (!current.dragging) {
        const intent = intentOf(current.start, pointOf(event), "x")
        if (intent === "scroll") letGo(event.currentTarget)
        if (intent !== "drag") return
        current.dragging = true
        current.start = pointOf(event)
        event.currentTarget.setPointerCapture(event.pointerId)
        event.currentTarget.style.userSelect = "none"
        setPeeking(true)
        return
      }
      const raw = current.base + event.clientX - current.start.x
      place(raw === 0 || (raw > 0 ? previous : next) ? raw : rubberBand(raw, event.currentTarget.clientWidth))
      current.samples = sampled(current.samples, { at: event.clientX, time: event.timeStamp })
    },
    onPointerUp: (event: PointerEvent<HTMLElement>) => release(event, false),
    onPointerCancel: (event: PointerEvent<HTMLElement>) => release(event, true),
    onClickCapture: click.onClickCapture,
  }
  return { surface, track, peeking }
}
