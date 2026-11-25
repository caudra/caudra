import type { IBuffer, IModes } from "@xterm/xterm"
import { fontSizeWithin } from "@/terminal/font-size"

/** How far a finger moves before a touch counts as a drag rather than a tap. */
export const SLOP_PX = 8
/** The slowest lift, in pixels per millisecond, that flings the screen on. */
export const FLING_MIN_PX_PER_MS = 0.3
/** A fling ends once it slows under this. */
const FLING_STOP_PX_PER_MS = 0.02
/** How fast a fling slows: its speed falls to 1/e in this time. */
export const FLING_DECAY_MS = 325
/** The finger's last moves within this time give its speed as it lifts. */
const VELOCITY_WINDOW_MS = 100
/** How long a finger rests within the slop before it selects the word under it. */
export const LONG_PRESS_MS = 450
export const REDUCED_MOTION = "(prefers-reduced-motion: reduce)"
const WHEEL_REPORTS: ReadonlySet<IModes["mouseTrackingMode"]> = new Set(["vt200", "drag", "any"])
export const SCREEN = ".xterm-screen"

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
  | { kind: "pending"; start: Point; since: number; samples: Sample[] }
  | { kind: "scrolling"; at: Point; carried: number; samples: Sample[] }
  | { kind: "flinging"; at: Point; carried: number; velocity: number; last: number }
  /** A drag wider than tall, where the target scrolls sideways, turns the wheel sideways. */
  | { kind: "sideways"; at: Point; carried: number }
  | { kind: "pinching"; distance: number; base: number; size: number }
  /** A long press selected a word, and the finger's drag extends the selection. */
  | { kind: "selecting" }
  /** A long press pressed the program's mouse button, the finger's drag moves it, and its lift lets it go at `at`,
   * where the finger last was. */
  | { kind: "pressing"; at: Point }
  /** Fingers stay down after a pinch or a sideways drag the target does not scroll, and do
   * nothing until all lift. */
  | { kind: "spent" }

export type TouchInput =
  | { kind: "down"; touches: Point[]; now: number; fontSize: number }
  /** `sideways` where the target scrolls sideways. */
  | { kind: "move"; touches: Point[]; now: number; cellHeight: number; sideways: boolean }
  | { kind: "up"; touches: Point[]; now: number; fling: boolean }
  | { kind: "frame"; now: number; cellHeight: number }
  /** `LONG_PRESS_MS` passed since the last finger went down, where long presses select. With `presses`, the program
   * takes the mouse, and the long press presses its button instead. */
  | { kind: "hold"; now: number; presses: boolean }

export type ButtonAction = "press" | "drag" | "release"

export interface Effect {
  /** Lines to scroll, toward newer output when positive, at the finger. */
  lines: number
  /** Steps to turn the wheel sideways, toward the right when positive, at the finger. */
  columns: number
  at: Point | null
  /** A font size to show while the pinch goes on. */
  resize: number | null
  /** The font size a pinch ended on. */
  resized: number | null
  /** The touch is a drag, a pinch or a selection, so the browser must not act on it. */
  claimed: boolean
  /** Selects the word at this point. */
  select: Point | null
  /** Extends the selection to the cell at this point. */
  extend: Point | null
  /** Presses, drags or lets go the program's mouse button at this point. */
  button: { action: ButtonAction; at: Point } | null
  /** A finger tapped and lifted. */
  tapped: boolean
}

export const IDLE: Gesture = { kind: "idle" }
const NOTHING: Effect = { lines: 0, columns: 0, at: null, resize: null, resized: null, claimed: false, select: null, extend: null, button: null, tapped: false }

/** Whether a touch drag scrolls the scrollback, rather than turning the wheel for the program on
 * the alternate screen or the one that takes wheel reports. */
export function scrollsBack(buffer: IBuffer["type"], mouse: IModes["mouseTrackingMode"]): boolean {
  return buffer === "normal" && !reportsWheel(mouse)
}

/** Whether the program asked xterm to report the wheel. */
export function reportsWheel(mouse: IModes["mouseTrackingMode"]): boolean {
  return WHEEL_REPORTS.has(mouse)
}

function spread([first, second]: Point[]): number {
  return Math.max(1, Math.hypot(first!.x - second!.x, first!.y - second!.y))
}

function recent(samples: Sample[], now: number): Sample[] {
  return samples.filter((sample) => now - sample.at <= VELOCITY_WINDOW_MS)
}

/** Scrolls `carried` pixels on by `pixels`, in whole steps of a line's height, keeping the rest for the next move. */
function scrolled(carried: number, pixels: number, cellHeight: number): { steps: number; carried: number } {
  const total = carried + pixels
  if (cellHeight <= 0) return { steps: 0, carried: total }
  const steps = Math.trunc(total / cellHeight)
  return { steps, carried: total - steps * cellHeight }
}

/** The speed the screen scrolls at as the finger lifts, in pixels per millisecond toward newer output. */
function liftSpeed(samples: Sample[], now: number): number {
  const kept = recent(samples, now)
  const first = kept[0]
  const last = kept.at(-1)
  if (first === undefined || last === undefined || last.at === first.at) return 0
  return -(last.y - first.y) / (last.at - first.at)
}

function released(at: Point): Effect {
  return { ...NOTHING, button: { action: "release", at } }
}

function down(gesture: Gesture, touches: Point[], now: number, fontSize: number): [Gesture, Effect] {
  if (touches.length >= 2) {
    if (gesture.kind === "pinching") return [gesture, NOTHING]
    return [{ kind: "pinching", distance: spread(touches), base: fontSize, size: fontSize }, gesture.kind === "pressing" ? released(gesture.at) : NOTHING]
  }
  if (gesture.kind === "idle" || gesture.kind === "flinging") {
    const start = touches[0]!
    return [{ kind: "pending", start, since: now, samples: [{ y: start.y, at: now }] }, NOTHING]
  }
  return [gesture, NOTHING]
}

function move(gesture: Gesture, touches: Point[], now: number, cellHeight: number, sideways: boolean): [Gesture, Effect] {
  const at = touches[0]
  if (at === undefined) return [gesture, NOTHING]
  switch (gesture.kind) {
    case "pending": {
      const dx = Math.abs(at.x - gesture.start.x)
      const dy = Math.abs(at.y - gesture.start.y)
      if (Math.max(dx, dy) <= SLOP_PX) return [gesture, NOTHING]
      if (dx > dy) {
        if (!sideways) return [{ kind: "spent" }, NOTHING]
        return move({ kind: "sideways", at: gesture.start, carried: 0 }, touches, now, cellHeight, sideways)
      }
      return move({ kind: "scrolling", at: gesture.start, carried: 0, samples: gesture.samples }, touches, now, cellHeight, sideways)
    }
    case "sideways": {
      const { steps: columns, carried } = scrolled(gesture.carried, gesture.at.x - at.x, cellHeight)
      return [{ kind: "sideways", at, carried }, { ...NOTHING, columns, at, claimed: true }]
    }
    case "scrolling": {
      const { steps: lines, carried } = scrolled(gesture.carried, gesture.at.y - at.y, cellHeight)
      const samples = [...recent(gesture.samples, now), { y: at.y, at: now }]
      return [{ kind: "scrolling", at, carried, samples }, { ...NOTHING, lines, at, claimed: true }]
    }
    case "pinching": {
      if (touches.length < 2) return [gesture, { ...NOTHING, claimed: true }]
      const size = fontSizeWithin((gesture.base * spread(touches)) / gesture.distance)
      const resize = size === gesture.size ? null : size
      return [{ ...gesture, size }, { ...NOTHING, resize, claimed: true }]
    }
    case "selecting":
      return [gesture, { ...NOTHING, extend: at, claimed: true }]
    case "pressing":
      return [{ kind: "pressing", at }, { ...NOTHING, button: { action: "drag", at }, claimed: true }]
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
  if (gesture.kind === "pending") return [IDLE, { ...NOTHING, tapped: true }]
  if (gesture.kind === "selecting") return [IDLE, { ...NOTHING, claimed: true }]
  if (gesture.kind === "pressing") return [IDLE, { ...released(gesture.at), claimed: true }]
  if (gesture.kind === "scrolling") {
    const velocity = liftSpeed(gesture.samples, now)
    if (fling && Math.abs(velocity) >= FLING_MIN_PX_PER_MS) {
      return [{ kind: "flinging", at: gesture.at, carried: gesture.carried, velocity, last: now }, NOTHING]
    }
  }
  return [IDLE, NOTHING]
}

function hold(gesture: Gesture, now: number, presses: boolean): [Gesture, Effect] {
  if (gesture.kind !== "pending" || now - gesture.since < LONG_PRESS_MS) return [gesture, NOTHING]
  const at = gesture.start
  if (presses) return [{ kind: "pressing", at }, { ...NOTHING, button: { action: "press", at } }]
  return [{ kind: "selecting" }, { ...NOTHING, select: at }]
}

function frame(gesture: Gesture, now: number, cellHeight: number): [Gesture, Effect] {
  if (gesture.kind !== "flinging") return [gesture, NOTHING]
  const elapsed = Math.max(0, now - gesture.last)
  const velocity = gesture.velocity * Math.exp(-elapsed / FLING_DECAY_MS)
  const { steps: lines, carried } = scrolled(gesture.carried, gesture.velocity * elapsed, cellHeight)
  const next: Gesture = Math.abs(velocity) < FLING_STOP_PX_PER_MS ? IDLE : { ...gesture, carried, velocity, last: now }
  return [next, { ...NOTHING, lines, at: gesture.at }]
}

/** What `event` makes of `gesture`, and what the terminal does for it. */
export function step(gesture: Gesture, event: TouchInput): [Gesture, Effect] {
  switch (event.kind) {
    case "down":
      return down(gesture, event.touches, event.now, event.fontSize)
    case "move":
      return move(gesture, event.touches, event.now, event.cellHeight, event.sideways)
    case "up":
      return up(gesture, event.touches, event.now, event.fling)
    case "frame":
      return frame(gesture, event.now, event.cellHeight)
    case "hold":
      return hold(gesture, event.now, event.presses)
  }
}

export interface TouchTarget {
  cellHeight(): number
  fontSize(): number
  scroll(lines: number, at: Point): void
  /** Where given, a sideways drag turns the wheel `columns` steps, toward the right when positive,
   * as a touchpad's sideways scroll does. */
  scrollSideways?(columns: number, at: Point): void
  /** Shows `fontSize` on this terminal while a pinch goes on. */
  resize(fontSize: number): void
  /** Keeps the font size a pinch ended on. */
  resized(fontSize: number): void
  /** Where given, a long press selects text, unless `button` hands it to the program. */
  selection?: TouchSelection
  /** Where given, a long press in a program that takes the mouse presses its button, the drag moves it held, and the
   * lift lets it go, so the program selects. */
  button?: TouchButton
}

export interface TouchButton {
  /** Whether the program takes the mouse now. */
  taken(): boolean
  /** Tells the program of the button's `action` at the cell under `at`. */
  report(action: ButtonAction, at: Point): void
}

export interface TouchSelection {
  /** Selects the word at `at`. */
  start(at: Point): void
  /** Extends the selection to the cell at `at`. */
  extend(at: Point): void
  clear(): void
}

function points(list: TouchList): Point[] {
  return Array.from(list, (touch) => ({ x: touch.clientX, y: touch.clientY }))
}

/** Turns a finger's drag on `element` into scrolling, with a fling as it lifts unless the reader
 * asked for less motion, a pinch into a font size, for a target that scrolls sideways, a sideways
 * drag into sideways wheel steps, for a target that selects, a long press into a selection
 * and a tap into none, and, for a target with a button, a long press and its drag into the program's. */
export function attachTouch(element: HTMLElement, target: TouchTarget): { dispose: () => void } {
  let gesture = IDLE
  let pending = 0
  let holding = 0
  const { selection, button } = target
  const holds = selection !== undefined || button !== undefined
  const apply = (event: TouchInput): boolean => {
    const [next, effect] = step(gesture, event)
    gesture = next
    if (effect.lines !== 0 && effect.at !== null) target.scroll(effect.lines, effect.at)
    if (effect.columns !== 0 && effect.at !== null) target.scrollSideways?.(effect.columns, effect.at)
    if (effect.resize !== null) target.resize(effect.resize)
    if (effect.resized !== null) target.resized(effect.resized)
    if (effect.select !== null) selection?.start(effect.select)
    if (effect.extend !== null) selection?.extend(effect.extend)
    if (effect.button !== null) button?.report(effect.button.action, effect.button.at)
    if (effect.tapped) selection?.clear()
    if (gesture.kind === "flinging" && pending === 0) pending = requestAnimationFrame(tick)
    if (gesture.kind !== "pending") window.clearTimeout(holding)
    return effect.claimed
  }
  const tick = (now: number) => {
    pending = 0
    apply({ kind: "frame", now, cellHeight: target.cellHeight() })
  }
  const started = (event: TouchEvent) => {
    apply({ kind: "down", touches: points(event.touches), now: performance.now(), fontSize: target.fontSize() })
    if (holds && gesture.kind === "pending") {
      window.clearTimeout(holding)
      holding = window.setTimeout(() => apply({ kind: "hold", now: performance.now(), presses: button?.taken() ?? false }), LONG_PRESS_MS)
    }
  }
  const moved = (event: TouchEvent) => {
    if (apply({ kind: "move", touches: points(event.touches), now: performance.now(), cellHeight: target.cellHeight(), sideways: target.scrollSideways !== undefined })) {
      event.preventDefault()
    }
  }
  // A claimed lift ends a selection or a press, which must click nothing.
  const ended = (event: TouchEvent) => {
    const claimed = apply({ kind: "up", touches: points(event.touches), now: performance.now(), fling: event.type === "touchend" && !matchMedia(REDUCED_MOTION).matches })
    if (claimed && event.cancelable) event.preventDefault()
  }
  // The browser's own long press would focus xterm's field under the finger and offer its menu.
  const menu = (event: Event) => {
    event.preventDefault()
    event.stopPropagation()
  }
  // Before its menu, Chromium's long press takes the focus from xterm's field, and the on-screen keyboard goes with
  // it. The field takes it back unseen, so xterm tells no program that asked of the focus leaving and coming back.
  let restoring = false
  const unseen = (event: FocusEvent) => {
    if (restoring) event.stopImmediatePropagation()
  }
  const keepFocus = (event: FocusEvent) => {
    const field = event.target
    const resting = gesture.kind === "pending" || gesture.kind === "selecting" || gesture.kind === "pressing"
    if (!resting || event.relatedTarget !== null || !document.hasFocus() || !(field instanceof HTMLElement)) return
    event.stopImmediatePropagation()
    restoring = true
    field.focus({ preventScroll: true })
    restoring = false
  }
  const listening = { passive: false }
  element.addEventListener("touchstart", started, listening)
  element.addEventListener("touchmove", moved, listening)
  element.addEventListener("touchend", ended, listening)
  element.addEventListener("touchcancel", ended, listening)
  if (holds) {
    element.addEventListener("contextmenu", menu, true)
    element.addEventListener("blur", keepFocus, true)
    element.addEventListener("focus", unseen, true)
  }
  return {
    dispose: () => {
      cancelAnimationFrame(pending)
      window.clearTimeout(holding)
      element.removeEventListener("touchstart", started)
      element.removeEventListener("touchmove", moved)
      element.removeEventListener("touchend", ended)
      element.removeEventListener("touchcancel", ended)
      element.removeEventListener("contextmenu", menu, true)
      element.removeEventListener("blur", keepFocus, true)
      element.removeEventListener("focus", unseen, true)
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
