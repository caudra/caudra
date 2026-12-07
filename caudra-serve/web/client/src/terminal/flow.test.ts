import { expect, test } from "bun:test"

import {
  type Flow,
  type FlowEffect,
  type FlowEvent,
  HIGH_WATERMARK,
  LOW_WATERMARK,
  REPLAY_ALL,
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
    { kind: "control", cursor: 0, truncated: false, unanswered: 0 },
    ...Array.from({ length: FRAMES_PAST_HIGH }, () => output(0)),
  ])
  return flow
}

test("a held frame shows only once the screen drew down to the low watermark, and output after it closes the socket", () => {
  const [held] = run(pastHigh(), [output(1)])
  const [belowHigh, overtaking] = run(held, [drawn(FRAME_BYTES), output(2)])
  const [, atLow] = run(belowHigh, [drawn(DRAWN_TO_LOW - FRAME_BYTES)])

  expect(held.held).not.toBeNull()
  expect(kinds(overtaking)).toEqual(["close", "behind"])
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
  const [shown, effects] = run(replaying, [{ kind: "control", cursor: LIVE_CURSOR, truncated: true, unanswered: 0 }])

  expect(replaying.undrawn).toBe(REPLAY_FRAMES * FRAME_BYTES)
  expect(gone.undrawn).toBe(0)
  expect(kinds(effects)).toEqual(["reset", ...Array<FlowEffect["kind"]>(REPLAY_FRAMES).fill("show")])
  expect(shown.undrawn).toBe(REPLAY_FRAMES * FRAME_BYTES)
  expect(shown.cursor).toBe(LIVE_CURSOR)
})

/** Each effect's kind, or a show's length. */
const lengths = (effects: FlowEffect[]) => effects.map((effect) => (effect.kind === "show" ? effect.output.length : effect.kind))

test.each([
  ["within a frame", FRAME_BYTES + 3, [FRAME_BYTES - 3, "answering", 3, FRAME_BYTES]],
  ["at a frame's start", FRAME_BYTES, [FRAME_BYTES, "answering", FRAME_BYTES]],
  ["across the whole replay", 2 * FRAME_BYTES, ["answering", FRAME_BYTES, FRAME_BYTES]],
  ["nowhere", 0, [FRAME_BYTES, FRAME_BYTES]],
] as const)("the replay's unanswered bytes follow an answering mark: %s", (_, unanswered, expected) => {
  const replayed = run(startFlow(), [{ kind: "opened" }, output(0), output(1)])[0]
  const [live, effects] = run(replayed, [{ kind: "control", cursor: LIVE_CURSOR, truncated: false, unanswered }])

  expect(lengths(effects)).toEqual([...expected])
  expect(live.undrawn).toBe(2 * FRAME_BYTES)
})

test("more unanswered bytes than the replay holds closes the socket", () => {
  const replayed = run(startFlow(), [{ kind: "opened" }, output(0)])[0]
  const [, effects] = run(replayed, [{ kind: "control", cursor: LIVE_CURSOR, truncated: false, unanswered: FRAME_BYTES + 1 }])

  expect(kinds(effects)).toEqual(["close", "backoff"])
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
    { kind: "control", cursor: 0, truncated: false, unanswered: 0 },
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

const FRAME_NUMBER = 3
const FRAME_AT = 9000
const OTHER_FRAME = FRAME_NUMBER + 1
const FRAME_PARTS = 3
const screenFrame = (number = FRAME_NUMBER, last = true): FlowEvent => ({ kind: "frame", number, at: FRAME_AT, body: frame(number), last })
const syncing = () => step(startFlow("sync"), { kind: "opened" })[0]

test("a frame in parts draws whole, in one write, once its last part came", () => {
  const [collecting, early] = run(syncing(), Array.from({ length: FRAME_PARTS - 1 }, () => screenFrame(FRAME_NUMBER, false)))
  const [shown, late] = run(collecting, [screenFrame()])

  expect(early).toEqual([])
  expect(collecting.cursor).toBe(REPLAY_ALL)
  expect(late).toEqual([{ kind: "frame", number: FRAME_NUMBER, body: new Uint8Array(FRAME_PARTS * FRAME_BYTES).fill(FRAME_NUMBER) }])
  expect(shown).toMatchObject({ cursor: FRAME_AT, parts: null })
})

test.each([
  ["a part", false],
  ["a last part", true],
])("%s of another frame before the last part of the one that came closes the socket", (_, last) => {
  const [gone, effects] = run(syncing(), [screenFrame(FRAME_NUMBER, false), screenFrame(OTHER_FRAME, last)])

  expect(kinds(effects)).toEqual(["close", "backoff"])
  expect(gone.parts).toBeNull()
})

test("the parts of a frame go with the socket that sent them", () => {
  const [gone] = run(syncing(), [screenFrame(FRAME_NUMBER, false), { kind: "closed", why: "dropped" }])
  const [, effects] = run(gone, [{ kind: "waited" }, { kind: "opened" }, screenFrame(OTHER_FRAME)])

  expect(effects).toEqual([{ kind: "connect" }, { kind: "frame", number: OTHER_FRAME, body: frame(OTHER_FRAME) }])
})

test("a sync socket replays nothing, and each frame draws, acks, and moves the cursor where it shows up to", () => {
  const opened = syncing()
  const [shown, effects] = run(opened, [screenFrame()])

  expect(opened.replay).toBeNull()
  expect(effects).toEqual([{ kind: "frame", number: FRAME_NUMBER, body: frame(FRAME_NUMBER) }])
  expect(shown.cursor).toBe(FRAME_AT)
  expect(shown.undrawn).toBe(0)
})

test.each([
  ["output on a sync socket", syncing, output(0)],
  ["a replay's control frame on a sync socket", syncing, { kind: "control", cursor: 0, truncated: false, unanswered: 0 }],
  ["a frame on a raw socket", replaying, screenFrame()],
  ["a frame's part on a raw socket", replaying, screenFrame(FRAME_NUMBER, false)],
] as const)("%s closes it, which backs off", (_, flow, event) => {
  const [gone, effects] = run(flow(), [event as FlowEvent])

  expect(kinds(effects)).toEqual(["close", "backoff"])
  expect(gone.socket).toBe("backoff")
})

test("a switch to sync closes the open socket and drops its held frame, then connects once the screen drew down to the low watermark", () => {
  const [held] = run(pastHigh(), [output(1)])
  const [closing, closed] = run(held, [{ kind: "mode", mode: "sync" }])
  const [connected, drawing] = run(closing, [drawn(DRAWN_TO_LOW)])

  expect(kinds(closed)).toEqual(["close"])
  expect(closing.held).toBeNull()
  expect(kinds(drawing)).toEqual(["connect"])
  expect(connected).toMatchObject({ mode: "sync", socket: "open", cursor: FRAMES_PAST_HIGH * FRAME_BYTES })
})

test("a switch drops a replay its socket had not confirmed from what is undrawn", () => {
  const replayed = run(replaying(), Array.from({ length: REPLAY_FRAMES }, () => output(0)))[0]
  const [switched, effects] = run(replayed, [{ kind: "mode", mode: "sync" }])

  expect(kinds(effects)).toEqual(["close", "connect"])
  expect(switched).toMatchObject({ mode: "sync", undrawn: 0, replay: null })
})

test("a switch back to raw resumes from where the last frame showed up to", () => {
  const [, effects] = run(syncing(), [screenFrame(), { kind: "mode", mode: "raw" }])
  const [resumed] = run(syncing(), [screenFrame(), { kind: "mode", mode: "raw" }, { kind: "opened" }])

  expect(kinds(effects)).toEqual(["frame", "close", "connect"])
  expect(resumed).toMatchObject({ mode: "raw", cursor: FRAME_AT, replay: [] })
})

test.each([
  ["a socket that waits out its backoff", { kind: "closed", why: "dropped" }, ["backoff"]],
  ["an ended terminal", { kind: "closed", why: "exited" }, ["ended"]],
] as const)("%s only takes the mode for the next socket", (_, gone, goneEffects) => {
  const [flow, effects] = run(replaying(), [gone, { kind: "mode", mode: "sync" }])

  expect(kinds(effects)).toEqual([...goneEffects])
  expect(flow.mode).toBe("sync")
})

test("a switch to the mode the link has changes nothing", () => {
  const flow = pastHigh()

  expect(step(flow, { kind: "mode", mode: "raw" })).toEqual([flow, []])
})

test("a socket that sent what the server never sends closes and backs off", () => {
  const [gone, effects] = run(pastHigh(), [{ kind: "invalid" }])

  expect(kinds(effects)).toEqual(["close", "backoff"])
  expect(gone.socket).toBe("backoff")
})
