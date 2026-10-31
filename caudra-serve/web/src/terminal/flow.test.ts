import { expect, test } from "bun:test"

import {
  type Flow,
  type FlowEffect,
  type FlowEvent,
  HIGH_WATERMARK,
  LOW_WATERMARK,
  startFlow,
  step,
} from "@/terminal/flow"

const FRAME_BYTES = 64 * 1024
const FRAMES_PAST_HIGH = HIGH_WATERMARK / FRAME_BYTES + 1
const REPLAY_FRAMES = 4
const DRAWN_TO_LOW = FRAMES_PAST_HIGH * FRAME_BYTES - LOW_WATERMARK
const ONE_SHORT_OF_LOW = DRAWN_TO_LOW - 1
const LIVE_CURSOR = 7

const frame = (fill: number) => new Uint8Array(FRAME_BYTES).fill(fill)
const output = (fill: number): FlowEvent => ({ kind: "output", body: frame(fill) })
const drawn = (bytes: number): FlowEvent => ({ kind: "drawn", bytes })
const kinds = (effects: FlowEffect[]) => effects.map((effect) => effect.kind)

/** Runs `events` from `flow`, with every effect they asked for in order. */
function run(flow: Flow, events: FlowEvent[]): [Flow, FlowEffect[]] {
  const effects: FlowEffect[] = []
  for (const event of events) {
    const [next, more] = step(flow, event)
    flow = next
    effects.push(...more)
  }
  return [flow, effects]
}

/** A live socket the screen has not drawn just past the high watermark of. */
function pastHigh(): Flow {
  const [flow] = run(startFlow(), [
    { kind: "opened" },
    { kind: "control", cursor: 0, truncated: false },
    ...Array.from({ length: FRAMES_PAST_HIGH }, () => output(0)),
  ])
  return flow
}

test("a held frame shows only once the screen drew down to the low watermark, and output after it closes the socket", () => {
  const [held] = run(pastHigh(), [output(1)])
  const [belowHigh, overtaking] = run(held, [drawn(FRAME_BYTES), output(2)])
  const [, atLow] = run(belowHigh, [drawn(DRAWN_TO_LOW - FRAME_BYTES)])

  expect(held.held).not.toBeNull()
  expect(kinds(overtaking)).toEqual(["close"])
  expect(belowHigh.held).toBeNull()
  expect(belowHigh.cursor).toBe(FRAMES_PAST_HIGH * FRAME_BYTES)
  expect(kinds(atLow)).toEqual(["connect"])
})

test("a held frame shows once the screen drew down to the low watermark, and not a byte before", () => {
  const [held] = run(pastHigh(), [output(1)])
  const [stillHeld, early] = run(held, [drawn(ONE_SHORT_OF_LOW)])
  const [shown, late] = run(stillHeld, [drawn(1)])

  expect(early).toEqual([])
  expect(late).toEqual([{ kind: "show", output: frame(1) }])
  expect(shown.cursor).toBe((FRAMES_PAST_HIGH + 1) * FRAME_BYTES)
  expect(shown.undrawn).toBe(LOW_WATERMARK + FRAME_BYTES)
})

test.each([
  ["behind", [] as FlowEvent[]],
  ["dropped", [{ kind: "waited" }] as FlowEvent[]],
] as const)("a socket %s connects once the screen drew down to the low watermark, and not a byte before", (why, wait) => {
  const [gone, closing] = run(pastHigh(), [{ kind: "closed", why }, ...wait])
  const [drawing, early] = run(gone, [drawn(ONE_SHORT_OF_LOW)])
  const [connected, late] = run(drawing, [drawn(1)])

  expect(kinds(closing)).toEqual(why === "dropped" ? ["backoff"] : [])
  expect(early).toEqual([])
  expect(kinds(late)).toEqual(["connect"])
  expect(connected.socket).toBe("open")
})

test("a dropped socket the screen drew for still waits out its backoff", () => {
  const [gone] = run(pastHigh(), [{ kind: "closed", why: "dropped" }])
  const [, drawing] = run(gone, [drawn(DRAWN_TO_LOW)])
  const [, waited] = run(gone, [drawn(DRAWN_TO_LOW), { kind: "waited" }])

  expect(drawing).toEqual([])
  expect(kinds(waited)).toEqual(["connect"])
})

test("replayed output counts as undrawn as it arrives, and leaves the count with a socket that goes before it shows", () => {
  const replaying = run(startFlow(), [{ kind: "opened" }, ...Array.from({ length: REPLAY_FRAMES }, () => output(0))])[0]
  const [gone] = run(replaying, [{ kind: "closed", why: "behind" }])
  const [shown, effects] = run(replaying, [{ kind: "control", cursor: LIVE_CURSOR, truncated: true }])

  expect(replaying.undrawn).toBe(REPLAY_FRAMES * FRAME_BYTES)
  expect(gone.undrawn).toBe(0)
  expect(kinds(effects)).toEqual(["reset", ...Array<FlowEffect["kind"]>(REPLAY_FRAMES).fill("show")])
  expect(shown.undrawn).toBe(REPLAY_FRAMES * FRAME_BYTES)
  expect(shown.cursor).toBe(LIVE_CURSOR)
})

test("an exit keeps the held frame for the screen and never connects", () => {
  const [ended, exiting] = run(pastHigh(), [output(1), { kind: "closed", why: "exited" }])
  const [, drawing] = run(ended, [drawn(DRAWN_TO_LOW), { kind: "waited" }])

  expect(kinds(exiting)).toEqual(["ended"])
  expect(kinds(drawing)).toEqual(["show"])
})

const replaying = () => step(startFlow(), { kind: "opened" })[0]
const replayFrame = (fill: number): FlowEvent => ({ kind: "output", body: new Uint8Array(FRAME_BYTES).fill(fill) })
/** The output the server's ring keeps. A replay longer than it and one more
 * frame is not one the server sends. */
const SERVER_RING_BYTES = 2 * 1024 * 1024
const FRAMES_IN_THE_LONGEST_REPLAY = SERVER_RING_BYTES / FRAME_BYTES + 1

test("a socket that falls behind before its control frame backs off, and one after it drains", () => {
  const [, before] = run(replaying(), [{ kind: "closed", why: "behind" }])
  const [, after] = run(replaying(), [
    { kind: "control", cursor: 0, truncated: false },
    { kind: "closed", why: "behind" },
  ])

  expect(kinds(before)).toEqual(["backoff"])
  expect(kinds(after)).toEqual(["connect"])
})

test("a replay longer than the ring and one more frame closes its socket, which backs off", () => {
  const [longest, fits] = run(replaying(), Array.from({ length: FRAMES_IN_THE_LONGEST_REPLAY }, () => replayFrame(0)))
  const [refused, overflowing] = run(longest, [replayFrame(1)])

  expect(fits).toEqual([])
  expect(kinds(overflowing)).toEqual(["close", "backoff"])
  expect(refused.undrawn).toBe(0)
  expect(refused.replay).toBeNull()
})

test("a socket that sent what the server never sends closes and backs off", () => {
  const [gone, effects] = run(pastHigh(), [{ kind: "invalid" }])

  expect(kinds(effects)).toEqual(["close", "backoff"])
  expect(gone.socket).toBe("backoff")
})
