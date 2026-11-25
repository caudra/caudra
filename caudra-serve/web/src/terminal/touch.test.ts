import { expect, test } from "bun:test"

import {
  FLING_DECAY_MS,
  FLING_MIN_PX_PER_MS,
  IDLE,
  LONG_PRESS_MS,
  scrollsBack,
  SLOP_PX,
  step,
  type Effect,
  type Gesture,
  type Point,
  type TouchInput,
} from "#web/terminal/touch"
import { DEFAULT_FONT_SIZE, keptFontSize, MAX_FONT_SIZE, MIN_FONT_SIZE } from "@/terminal/font-size"

const CELL = 20
const FRAME_MS = 16
const START: Point = { x: 100, y: 300 }
const FONT = 13
/** A finger held still long enough that its lift reads as a stop. */
const RESTED_MS = 500

const at = (dy: number, dx = 0): Point => ({ x: START.x + dx, y: START.y + dy })
const down = (touches: Point[], now = 0): TouchInput => ({ kind: "down", touches, now, fontSize: FONT })
const move = (touches: Point[], now = 0, sideways = false): TouchInput => ({ kind: "move", touches, now, cellHeight: CELL, sideways })
const swipe = (touches: Point[], now = 0) => move(touches, now, true)
const up = (touches: Point[], now: number, fling = true): TouchInput => ({ kind: "up", touches, now, fling })
const frame = (now: number): TouchInput => ({ kind: "frame", now, cellHeight: CELL })

/** Runs `inputs` from idle, and gives the last gesture and every effect. */
function run(...inputs: TouchInput[]): { gesture: Gesture; effects: Effect[] } {
  let gesture = IDLE
  const effects = inputs.map((input) => {
    const [next, effect] = step(gesture, input)
    gesture = next
    return effect
  })
  return { gesture, effects }
}

const lines = (effects: Effect[]) => effects.reduce((sum, effect) => sum + effect.lines, 0)

test("a finger that stays within the slop is a tap, which the browser keeps", () => {
  const { gesture, effects } = run(down([START]), move([at(SLOP_PX)]), up([], RESTED_MS))

  expect(gesture).toEqual(IDLE)
  expect(effects.some((effect) => effect.claimed || effect.lines !== 0)).toBe(false)
})

test.each([
  ["down shows older lines", 3 * CELL + 5, -3],
  ["up shows newer lines", -(3 * CELL + 5), 3],
])("a finger dragged %s, line for line", (_, dy, expected) => {
  const { effects } = run(down([START]), move([at(dy / 2)], 10), move([at(dy)], 20))

  expect(lines(effects)).toBe(expected)
  expect(effects.at(-1)!.claimed).toBe(true)
})

test("what falls short of a line carries over to the next move", () => {
  const steps = Array.from({ length: 4 }, (_, index) => move([at(-(SLOP_PX + 1) - index * (CELL / 2))], index))

  const { effects } = run(down([START]), ...steps)

  expect(lines(effects)).toBe(Math.trunc((SLOP_PX + 1 + 3 * (CELL / 2)) / CELL))
})

const columns = (effects: Effect[]) => effects.reduce((sum, effect) => sum + effect.columns, 0)

test("a sideways drag scrolls nothing until every finger lifts, where the target does not scroll sideways", () => {
  const { gesture, effects } = run(down([START]), move([at(2, 4 * SLOP_PX)]), move([at(5 * CELL, 4 * SLOP_PX)]))

  expect(gesture.kind).toBe("spent")
  expect(lines(effects)).toBe(0)
  expect(columns(effects)).toBe(0)
})

test.each([
  ["left turns the wheel right", -(3 * CELL + 5), 3],
  ["right turns the wheel left", 3 * CELL + 5, -3],
])("a finger dragged sideways %s, a line's height a step", (_, dx, expected) => {
  const { gesture, effects } = run(down([START]), swipe([at(1, dx / 2)], 10), swipe([at(2, dx)], 20))

  expect(gesture.kind).toBe("sideways")
  expect(columns(effects)).toBe(expected)
  expect(lines(effects)).toBe(0)
  expect(effects.at(-1)).toMatchObject({ at: at(2, dx), claimed: true })
})

test("what falls short of a sideways step carries over to the next move", () => {
  const steps = Array.from({ length: 4 }, (_, index) => swipe([at(0, -(SLOP_PX + 1) - index * (CELL / 2))], index))

  const { effects } = run(down([START]), ...steps)

  expect(columns(effects)).toBe(Math.trunc((SLOP_PX + 1 + 3 * (CELL / 2)) / CELL))
})

test("a drag keeps the axis it started on", () => {
  const sideways = run(down([START]), swipe([at(0, -2 * CELL)], 10), swipe([at(-10 * CELL, -2 * CELL)], 20))
  const upright = run(down([START]), swipe([at(-2 * CELL)], 10), swipe([at(-2 * CELL, -10 * CELL)], 20))

  expect([columns(sideways.effects), lines(sideways.effects)]).toEqual([2, 0])
  expect([columns(upright.effects), lines(upright.effects)]).toEqual([0, 2])
})

test("a sideways drag does not fling", () => {
  const speed = 4 * FLING_MIN_PX_PER_MS
  const moves = [1, 2, 3].map((index) => swipe([at(0, -index * speed * FRAME_MS - SLOP_PX)], index * FRAME_MS))
  const lifted = 3 * FRAME_MS

  const { gesture, effects } = run(down([START]), ...moves, up([], lifted), frame(lifted + FRAME_MS))

  expect(gesture).toEqual(IDLE)
  expect(effects.slice(-2).every((effect) => effect.columns === 0 && effect.lines === 0)).toBe(true)
})

test("a second finger turns a sideways drag into a pinch", () => {
  const { gesture, effects } = run(down([START]), swipe([at(0, -2 * CELL)], 10), down(apart(100), 20), swipe(apart(200), 30))

  expect(gesture.kind).toBe("pinching")
  expect(columns(effects.slice(2))).toBe(0)
  expect(effects.at(-1)!.resize).toBe(2 * FONT)
})

test("a selection's sideways drag extends it where the target scrolls sideways", () => {
  const { effects } = run(down([START]), hold(), swipe([at(0, -5 * CELL)], 600))

  expect(extensions(effects)).toEqual([at(0, -5 * CELL)])
  expect(columns(effects)).toBe(0)
})

/** A quick drag up that lifts at once, then the frames after it. */
function flick(fling: boolean, frames: number) {
  const speed = 4 * FLING_MIN_PX_PER_MS
  const moves = [1, 2, 3].map((index) => move([at(-index * speed * FRAME_MS - SLOP_PX)], index * FRAME_MS))
  const lifted = 3 * FRAME_MS
  const after = Array.from({ length: frames }, (_, index) => frame(lifted + (index + 1) * FRAME_MS))
  return run(down([START]), ...moves, up([], lifted, fling), ...after)
}

test("a flick keeps scrolling the same way, slowing until it stops", () => {
  const coasting = flick(true, 1)
  const settled = flick(true, Math.ceil((20 * FLING_DECAY_MS) / FRAME_MS))

  expect(coasting.gesture.kind).toBe("flinging")
  expect(settled.gesture).toEqual(IDLE)
  expect(lines(settled.effects)).toBeGreaterThan(lines(coasting.effects))
  expect(settled.effects.every((effect) => effect.lines >= 0)).toBe(true)
})

test("a flick does not coast when the reader asked for less motion", () => {
  const { gesture, effects } = flick(false, 10)

  expect(gesture).toEqual(IDLE)
  expect(effects.slice(-10).every((effect) => effect.lines === 0)).toBe(true)
})

test("a finger that rests before it lifts does not fling", () => {
  const { gesture } = run(down([START]), move([at(-5 * CELL)], 10), up([], 10 + RESTED_MS))

  expect(gesture).toEqual(IDLE)
})

test("a new touch stops a fling", () => {
  const { gesture } = flick(true, 1)
  const [next, effect] = step(step(gesture, down([START], 100))[0], frame(116))

  expect(next.kind).toBe("pending")
  expect(effect.lines).toBe(0)
})

const apart = (distance: number): Point[] => [at(0, -distance / 2), at(0, distance / 2)]

test.each([
  ["twice as far apart doubles it", 200, 2 * FONT],
  ["a little further rounds to a whole size", 108, Math.round(FONT * 1.08)],
  ["far apart stops at the largest", 2000, MAX_FONT_SIZE],
  ["pinched together stops at the smallest", 10, MIN_FONT_SIZE],
])("a pinch with fingers %s", (_, distance, size) => {
  const { effects } = run(down([START]), down(apart(100)), move(apart(distance)), up([apart(distance)[0]!], 100), up([], 110))

  expect(effects.map((effect) => effect.resize).filter((resize) => resize !== null)).toEqual([size])
  expect(effects.map((effect) => effect.resized).filter((resized) => resized !== null)).toEqual([size])
})

test("a pinch shows each new size once, and keeps none it ended where it began", () => {
  const { effects } = run(down(apart(100)), move(apart(101)), move(apart(150)), move(apart(151)), move(apart(100)), up([], 100))

  expect(effects.map((effect) => effect.resize).filter((resize) => resize !== null)).toEqual([Math.round(FONT * 1.5), FONT])
  expect(effects.at(-1)!.resized).toBeNull()
})

test("a second finger turns a scroll into a pinch, and the last finger left does not scroll", () => {
  const { gesture, effects } = run(
    down([START]),
    move([at(-2 * CELL)], 10),
    down(apart(100), 20),
    up([START], 30),
    move([at(-10 * CELL)], 40)
  )

  expect(gesture.kind).toBe("spent")
  expect(lines(effects.slice(2))).toBe(0)
})

const hold = (now = LONG_PRESS_MS, presses = false): TouchInput => ({ kind: "hold", now, presses })
const selects = (effects: Effect[]) => effects.flatMap((effect) => (effect.select ? [effect.select] : []))
const extensions = (effects: Effect[]) => effects.flatMap((effect) => (effect.extend ? [effect.extend] : []))

test("a finger held still selects the word where it went down, and its drag extends the selection", () => {
  const { gesture, effects } = run(down([START]), move([at(2)], 100), hold(), move([at(3 * CELL)], 600), move([at(5 * CELL, 40)], 700), up([], 800))

  expect(selects(effects)).toEqual([START])
  expect(extensions(effects)).toEqual([at(3 * CELL), at(5 * CELL, 40)])
  expect(lines(effects)).toBe(0)
  expect(effects.slice(3).every((effect) => effect.claimed)).toBe(true)
  expect(effects.some((effect) => effect.tapped)).toBe(false)
  expect(gesture).toEqual(IDLE)
})

test.each([
  ["comes early", [down([START], 100), hold(100 + LONG_PRESS_MS - 1)]],
  ["follows a drag", [down([START]), move([at(-2 * CELL)], 10), hold()]],
  ["follows a pinch", [down(apart(100)), hold()]],
  ["follows a lift", [down([START]), up([], 10), hold()]],
])("a hold that %s selects nothing", (_, inputs) => {
  expect(selects(run(...inputs).effects)).toEqual([])
})

test("a tap says so as it lifts, and a drag or a selection does not", () => {
  expect(run(down([START]), up([], 10)).effects.at(-1)!.tapped).toBe(true)
  expect(run(down([START]), move([at(-2 * CELL)], 10), up([], RESTED_MS)).effects.at(-1)!.tapped).toBe(false)
  expect(run(down([START]), hold(), up([], RESTED_MS)).effects.at(-1)!.tapped).toBe(false)
})

test("a second finger turns a selection into a pinch", () => {
  const { gesture, effects } = run(down([START]), hold(), down(apart(100), 500), move(apart(200), 510))

  expect(gesture.kind).toBe("pinching")
  expect(extensions(effects)).toEqual([])
  expect(effects.at(-1)!.resize).toBe(2 * FONT)
})

const press = (now = LONG_PRESS_MS) => hold(now, true)
const buttons = (effects: Effect[]) => effects.flatMap((effect) => (effect.button ? [effect.button] : []))

test("a finger held still in a program that takes the mouse presses its button, drags it, and lets it go where it lifts", () => {
  const { gesture, effects } = run(down([START]), press(), move([at(3 * CELL)], 600), move([at(5 * CELL, 40)], 700), up([], 800))

  expect(buttons(effects)).toEqual([
    { action: "press", at: START },
    { action: "drag", at: at(3 * CELL) },
    { action: "drag", at: at(5 * CELL, 40) },
    { action: "release", at: at(5 * CELL, 40) },
  ])
  expect(selects(effects)).toEqual([])
  expect(lines(effects)).toBe(0)
  expect(effects.slice(2).every((effect) => effect.claimed)).toBe(true)
  expect(effects.some((effect) => effect.tapped)).toBe(false)
  expect(gesture).toEqual(IDLE)
})

test("a press lets the button go where it went down when the finger lifts unmoved", () => {
  expect(buttons(run(down([START]), press(), up([], RESTED_MS)).effects)).toEqual([
    { action: "press", at: START },
    { action: "release", at: START },
  ])
})

test("a second finger lets the program's button go and pinches", () => {
  const { gesture, effects } = run(down([START]), press(), move([at(2 * CELL)], 500), down(apart(100), 600), move(apart(200), 610), up([], 700))

  expect(gesture).toEqual(IDLE)
  expect(buttons(effects).map((button) => button.action)).toEqual(["press", "drag", "release"])
  expect(effects[3]!.button).toEqual({ action: "release", at: at(2 * CELL) })
  expect(effects[4]!.resize).toBe(2 * FONT)
})

test.each([
  ["comes early", [down([START], 100), press(100 + LONG_PRESS_MS - 1)]],
  ["follows a drag", [down([START]), move([at(-2 * CELL)], 10), press()]],
  ["follows a lift", [down([START]), up([], 10), press()]],
])("a hold that %s presses no button", (_, inputs) => {
  expect(buttons(run(...inputs).effects)).toEqual([])
})

test.each<[Parameters<typeof scrollsBack>[0], Parameters<typeof scrollsBack>[1], boolean]>([
  ["normal", "none", true],
  ["normal", "x10", true],
  ["normal", "vt200", false],
  ["normal", "drag", false],
  ["normal", "any", false],
  ["alternate", "none", false],
  ["alternate", "any", false],
])("on the %s screen with %s mouse reports, a drag scrolls back: %p", (buffer, mouse, expected) => {
  expect(scrollsBack(buffer, mouse)).toBe(expected)
})

test.each<[string | null, number]>([
  [null, DEFAULT_FONT_SIZE],
  ["", DEFAULT_FONT_SIZE],
  ["big", DEFAULT_FONT_SIZE],
  ["14.5", DEFAULT_FONT_SIZE],
  [String(MAX_FONT_SIZE + 1), DEFAULT_FONT_SIZE],
  [String(MIN_FONT_SIZE - 1), DEFAULT_FONT_SIZE],
  [String(MIN_FONT_SIZE), MIN_FONT_SIZE],
  ["20", 20],
])("a kept font size of %j reads as %d", (kept, size) => {
  expect(keptFontSize(kept)).toBe(size)
})
