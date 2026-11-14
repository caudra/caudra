import type { IBuffer, IModes } from "@xterm/xterm"

/** How far a finger moves before a touch counts as a drag rather than a tap. */
export const SLOP_PX = 8
export const DEFAULT_FONT_SIZE = 13
export const MIN_FONT_SIZE = 8
export const MAX_FONT_SIZE = 32
/** The slowest lift, in pixels per millisecond, that flings the screen on. */
export const FLING_MIN_PX_PER_MS = 0.3
/** A fling ends once it slows under this. */
const FLING_STOP_PX_PER_MS = 0.02
/** How fast a fling slows: its speed falls to 1/e in this time. */
export const FLING_DECAY_MS = 325
/** The finger's last moves within this time give its speed as it lifts. */
const VELOCITY_WINDOW_MS = 100
export const REDUCED_MOTION = "(prefers-reduced-motion: reduce)"
const WHEEL_REPORTS: ReadonlySet<IModes["mouseTrackingMode"]> = new Set(["vt200", "drag", "any"])
const SCREEN = ".xterm-screen"

export interface Point {
  x: number
  y: number
}

interface Sample {
  y: number
  at: number
}

export type Gesture =
  | { kind: "idle" }
  | { kind: "pending"; start: Point; samples: Sample[] }
  | { kind: "scrolling"; at: Point; carried: number; samples: Sample[] }
  | { kind: "flinging"; at: Point; carried: number; velocity: number; last: number }
  | { kind: "pinching"; distance: number; base: number; size: number }
  /** Fingers stay down after a pinch or a sideways drag, and do nothing until all lift. */
  | { kind: "spent" }

export type TouchInput =
  | { kind: "down"; touches: Point[]; now: number; fontSize: number }
  | { kind: "move"; touches: Point[]; now: number; cellHeight: number }
  | { kind: "up"; touches: Point[]; now: number; fling: boolean }
  | { kind: "frame"; now: number; cellHeight: number }

export interface Effect {
  /** Lines to scroll, toward newer output when positive, at the finger. */
  lines: number
  at: Point | null
  /** A font size to show while the pinch goes on. */
  resize: number | null
  /** The font size a pinch ended on. */
  resized: number | null
  /** The touch is a drag or a pinch, so the browser must not act on it. */
  claimed: boolean
}

export const IDLE: Gesture = { kind: "idle" }
const NOTHING: Effect = { lines: 0, at: null, resize: null, resized: null, claimed: false }

/** Whether a touch drag scrolls the scrollback, rather than turning the wheel for the program on
 * the alternate screen or the one that takes wheel reports. */
export function scrollsBack(buffer: IBuffer["type"], mouse: IModes["mouseTrackingMode"]): boolean {
  return buffer === "normal" && !WHEEL_REPORTS.has(mouse)
}

function fontSizeWithin(size: number): number {
  return Math.min(MAX_FONT_SIZE, Math.max(MIN_FONT_SIZE, Math.round(size)))
}

/** The font size kept as `kept`, or the default for none or one out of range. */
export function keptFontSize(kept: string | null): number {
  const size = Number(kept)
  return kept !== null && Number.isInteger(size) && fontSizeWithin(size) === size ? size : DEFAULT_FONT_SIZE
}

function spread([first, second]: Point[]): number {
  return Math.max(1, Math.hypot(first!.x - second!.x, first!.y - second!.y))
}

function recent(samples: Sample[], now: number): Sample[] {
  return samples.filter((sample) => now - sample.at <= VELOCITY_WINDOW_MS)
}

/** Scrolls `carried` pixels on by `pixels`, in whole lines, keeping the rest for the next move. */
function scrolled(carried: number, pixels: number, cellHeight: number): { lines: number; carried: number } {
  const total = carried + pixels
  if (cellHeight <= 0) return { lines: 0, carried: total }
  const lines = Math.trunc(total / cellHeight)
  return { lines, carried: total - lines * cellHeight }
}

/** The speed the screen scrolls at as the finger lifts, in pixels per millisecond toward newer output. */
function liftSpeed(samples: Sample[], now: number): number {
  const kept = recent(samples, now)
  const first = kept[0]
  const last = kept.at(-1)
  if (first === undefined || last === undefined || last.at === first.at) return 0
  return -(last.y - first.y) / (last.at - first.at)
}

function down(gesture: Gesture, touches: Point[], now: number, fontSize: number): [Gesture, Effect] {
  if (touches.length >= 2) {
    if (gesture.kind === "pinching") return [gesture, NOTHING]
    return [{ kind: "pinching", distance: spread(touches), base: fontSize, size: fontSize }, NOTHING]
  }
  if (gesture.kind === "idle" || gesture.kind === "flinging") {
    const start = touches[0]!
    return [{ kind: "pending", start, samples: [{ y: start.y, at: now }] }, NOTHING]
  }
  return [gesture, NOTHING]
}

function move(gesture: Gesture, touches: Point[], now: number, cellHeight: number): [Gesture, Effect] {
  const at = touches[0]
  if (at === undefined) return [gesture, NOTHING]
  switch (gesture.kind) {
    case "pending": {
      const dx = Math.abs(at.x - gesture.start.x)
      const dy = Math.abs(at.y - gesture.start.y)
      if (Math.max(dx, dy) <= SLOP_PX) return [gesture, NOTHING]
      if (dx > dy) return [{ kind: "spent" }, NOTHING]
      return move({ kind: "scrolling", at: gesture.start, carried: 0, samples: gesture.samples }, touches, now, cellHeight)
    }
    case "scrolling": {
      const { lines, carried } = scrolled(gesture.carried, gesture.at.y - at.y, cellHeight)
      const samples = [...recent(gesture.samples, now), { y: at.y, at: now }]
      return [{ kind: "scrolling", at, carried, samples }, { ...NOTHING, lines, at, claimed: true }]
    }
    case "pinching": {
      if (touches.length < 2) return [gesture, { ...NOTHING, claimed: true }]
      const size = fontSizeWithin((gesture.base * spread(touches)) / gesture.distance)
      const resize = size === gesture.size ? null : size
      return [{ ...gesture, size }, { ...NOTHING, resize, claimed: true }]
    }
    case "spent":
      return [gesture, { ...NOTHING, claimed: true }]
    default:
      return [gesture, NOTHING]
  }
}

function up(gesture: Gesture, touches: Point[], now: number, fling: boolean): [Gesture, Effect] {
  if (gesture.kind === "pinching") {
    const resized = gesture.size === gesture.base ? null : gesture.size
    return [touches.length === 0 ? IDLE : { kind: "spent" }, { ...NOTHING, resized }]
  }
  if (touches.length > 0) return [gesture, NOTHING]
  if (gesture.kind === "scrolling") {
    const velocity = liftSpeed(gesture.samples, now)
    if (fling && Math.abs(velocity) >= FLING_MIN_PX_PER_MS) {
      return [{ kind: "flinging", at: gesture.at, carried: gesture.carried, velocity, last: now }, NOTHING]
    }
  }
  return [IDLE, NOTHING]
}

function frame(gesture: Gesture, now: number, cellHeight: number): [Gesture, Effect] {
  if (gesture.kind !== "flinging") return [gesture, NOTHING]
  const elapsed = Math.max(0, now - gesture.last)
  const velocity = gesture.velocity * Math.exp(-elapsed / FLING_DECAY_MS)
  const { lines, carried } = scrolled(gesture.carried, gesture.velocity * elapsed, cellHeight)
  const next: Gesture = Math.abs(velocity) < FLING_STOP_PX_PER_MS ? IDLE : { ...gesture, carried, velocity, last: now }
  return [next, { ...NOTHING, lines, at: gesture.at }]
}

/** What `event` makes of `gesture`, and what the terminal does for it. */
export function step(gesture: Gesture, event: TouchInput): [Gesture, Effect] {
  switch (event.kind) {
    case "down":
      return down(gesture, event.touches, event.now, event.fontSize)
    case "move":
      return move(gesture, event.touches, event.now, event.cellHeight)
    case "up":
      return up(gesture, event.touches, event.now, event.fling)
    case "frame":
      return frame(gesture, event.now, event.cellHeight)
  }
}

export interface TouchTarget {
  cellHeight(): number
  fontSize(): number
  scroll(lines: number, at: Point): void
  /** Shows `fontSize` on this terminal while a pinch goes on. */
  resize(fontSize: number): void
  /** Keeps the font size a pinch ended on. */
  resized(fontSize: number): void
}

function points(list: TouchList): Point[] {
  return Array.from(list, (touch) => ({ x: touch.clientX, y: touch.clientY }))
}

/** Turns a finger's drag on `element` into scrolling, with a fling as it lifts unless the reader
 * asked for less motion, and a pinch into a font size. */
export function attachTouch(element: HTMLElement, target: TouchTarget): { dispose: () => void } {
  let gesture = IDLE
  let pending = 0
  const apply = (event: TouchInput): boolean => {
    const [next, effect] = step(gesture, event)
    gesture = next
    if (effect.lines !== 0 && effect.at !== null) target.scroll(effect.lines, effect.at)
    if (effect.resize !== null) target.resize(effect.resize)
    if (effect.resized !== null) target.resized(effect.resized)
    if (gesture.kind === "flinging" && pending === 0) pending = requestAnimationFrame(tick)
    return effect.claimed
  }
  const tick = (now: number) => {
    pending = 0
    apply({ kind: "frame", now, cellHeight: target.cellHeight() })
  }
  const started = (event: TouchEvent) =>
    void apply({ kind: "down", touches: points(event.touches), now: performance.now(), fontSize: target.fontSize() })
  const moved = (event: TouchEvent) => {
    if (apply({ kind: "move", touches: points(event.touches), now: performance.now(), cellHeight: target.cellHeight() })) {
      event.preventDefault()
    }
  }
  const ended = (event: TouchEvent) =>
    void apply({ kind: "up", touches: points(event.touches), now: performance.now(), fling: event.type === "touchend" && !matchMedia(REDUCED_MOTION).matches })
  const listening = { passive: false }
  element.addEventListener("touchstart", started, listening)
  element.addEventListener("touchmove", moved, listening)
  element.addEventListener("touchend", ended, listening)
  element.addEventListener("touchcancel", ended, listening)
  return {
    dispose: () => {
      cancelAnimationFrame(pending)
      element.removeEventListener("touchstart", started)
      element.removeEventListener("touchmove", moved)
      element.removeEventListener("touchend", ended)
      element.removeEventListener("touchcancel", ended)
    },
  }
}

/** Turns the wheel `lines` times over the cell at `at`, as a mouse wheel would, so xterm reports
 * it to a program that asked for wheel reports, or sends arrow keys on the alternate screen. */
export function turnWheel(terminal: HTMLElement | undefined, lines: number, at: Point) {
  const screen = terminal?.querySelector(SCREEN)
  if (!screen) return
  for (let turned = 0; turned < Math.abs(lines); turned++) {
    screen.dispatchEvent(
      new WheelEvent("wheel", { deltaMode: WheelEvent.DOM_DELTA_LINE, deltaY: Math.sign(lines), clientX: at.x, clientY: at.y, bubbles: true, cancelable: true })
    )
  }
}
