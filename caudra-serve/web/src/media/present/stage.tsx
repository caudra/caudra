import { useEffect, useRef, useState, type CSSProperties, type PointerEvent as ReactPointerEvent, type ReactNode } from "react"

import { motionMs, reducedMotion, type Motion } from "./transition"

/** A drag at least this long, in CSS pixels, swipes: sideways a step, up or down a slide. */
const SWIPE = 50
/** A tap within this share of the width from either edge steps back or on. */
const EDGE = 0.25
/** A pointer held this long without moving far points the laser instead of tapping or swiping. */
const LASER_HOLD_MS = 250
/** How long each point of the laser's trail lasts. */
const TRAIL_MS = 700
const LASER_WIDTH = 6
/** The radius of the laser's dot, which shows in place of its trail when effects are reduced. */
const LASER_DOT = 8
const LASER_COLOR = "rgb(239 68 68)"
/** How long the pointer rests over the slide before it hides. */
const CURSOR_IDLE_MS = 2_000

/** The slide area: swipes and edge taps move by a step or a slide, a held pointer draws the laser,
 * a fading trail or, with effects reduced, a dot, and the pointer hides while it rests. `motion`
 * names the move the slide's pictures animate. */
export function Stage({ step, slide, motion, children }: { step: (by: number) => void; slide: (by: number) => void; motion: Motion; children: ReactNode }) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const press = useRef<{ x: number; y: number; laser: boolean; timer: ReturnType<typeof setTimeout> } | null>(null)
  const trail = useRef<{ x: number; y: number; at: number }[]>([])
  const frame = useRef(0)
  const [idle, setIdle] = useState(false)
  const idleTimer = useRef<ReturnType<typeof setTimeout>>(undefined)

  const rest = () => {
    clearTimeout(idleTimer.current)
    setIdle(false)
    idleTimer.current = setTimeout(() => setIdle(true), CURSOR_IDLE_MS)
  }
  useEffect(() => {
    rest()
    return () => clearTimeout(idleTimer.current)
  }, [])

  const draw = () => {
    const surface = canvas.current
    const context = surface?.getContext("2d")
    if (!surface || !context) return
    const now = performance.now()
    context.clearRect(0, 0, surface.width, surface.height)
    context.globalAlpha = 1
    if (reducedMotion()) {
      const last = trail.current.at(-1)
      frame.current = 0
      if (!last) return
      context.fillStyle = LASER_COLOR
      context.beginPath()
      context.arc(last.x * devicePixelRatio, last.y * devicePixelRatio, LASER_DOT * devicePixelRatio, 0, 2 * Math.PI)
      context.fill()
      return
    }
    trail.current = trail.current.filter((point) => now - point.at < TRAIL_MS)
    context.lineCap = "round"
    context.lineWidth = LASER_WIDTH * devicePixelRatio
    context.strokeStyle = LASER_COLOR
    for (let index = 1; index < trail.current.length; index++) {
      const [from, to] = [trail.current[index - 1]!, trail.current[index]!]
      context.globalAlpha = 1 - (now - to.at) / TRAIL_MS
      context.beginPath()
      context.moveTo(from.x * devicePixelRatio, from.y * devicePixelRatio)
      context.lineTo(to.x * devicePixelRatio, to.y * devicePixelRatio)
      context.stroke()
    }
    frame.current = trail.current.length > 0 ? requestAnimationFrame(draw) : 0
  }
  const point = (event: ReactPointerEvent) => {
    const bounds = event.currentTarget.getBoundingClientRect()
    const spot = { x: event.clientX - bounds.left, y: event.clientY - bounds.top, at: performance.now() }
    if (reducedMotion()) trail.current = [spot]
    else trail.current.push(spot)
    if (frame.current === 0) frame.current = requestAnimationFrame(draw)
  }
  /** Takes the laser's dot away once the pointer lets go: a trail fades on its own. */
  const stopPointing = () => {
    if (!reducedMotion()) return
    trail.current = []
    draw()
  }
  useEffect(() => () => cancelAnimationFrame(frame.current), [])
  useEffect(() => {
    const surface = canvas.current!
    const fit = () => {
      surface.width = surface.clientWidth * devicePixelRatio
      surface.height = surface.clientHeight * devicePixelRatio
    }
    fit()
    const observer = new ResizeObserver(fit)
    observer.observe(surface)
    return () => observer.disconnect()
  }, [])

  return (
    <div
      className={`relative flex min-h-0 flex-1 touch-none items-center justify-center overflow-hidden ${idle ? "cursor-none" : ""}`}
      style={{ "--present-ms": `${motionMs(motion)}ms` } as CSSProperties}
      data-testid="slide-stage"
      data-transition={motion}
      onPointerDown={(event) => {
        event.currentTarget.setPointerCapture(event.pointerId)
        const timer = setTimeout(() => {
          if (press.current) press.current.laser = true
        }, LASER_HOLD_MS)
        press.current = { x: event.clientX, y: event.clientY, laser: false, timer }
      }}
      onPointerMove={(event) => {
        rest()
        const held = press.current
        if (!held) return
        if (!held.laser && Math.hypot(event.clientX - held.x, event.clientY - held.y) > SWIPE / 2) clearTimeout(held.timer)
        if (held.laser) point(event)
      }}
      onPointerUp={(event) => {
        const held = press.current
        press.current = null
        if (!held) return
        clearTimeout(held.timer)
        if (held.laser) return stopPointing()
        const [across, down] = [event.clientX - held.x, event.clientY - held.y]
        if (Math.max(Math.abs(across), Math.abs(down)) >= SWIPE) return Math.abs(across) >= Math.abs(down) ? step(across < 0 ? 1 : -1) : slide(down < 0 ? 1 : -1)
        const bounds = event.currentTarget.getBoundingClientRect()
        const share = (event.clientX - bounds.left) / bounds.width
        if (share < EDGE) step(-1)
        else if (share > 1 - EDGE) step(1)
      }}
      onPointerCancel={() => {
        if (press.current) clearTimeout(press.current.timer)
        if (press.current?.laser) stopPointing()
        press.current = null
      }}
    >
      {children}
      <canvas ref={canvas} className="pointer-events-none absolute inset-0 size-full" aria-hidden data-testid="laser" />
    </div>
  )
}
