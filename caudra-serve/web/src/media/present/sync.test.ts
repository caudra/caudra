import { expect, test } from "bun:test"

import type { Stroke } from "./ink"
import type { Command } from "./keys"
import { audienceSync, channelName, newer, parseMessage, presenterSync, slidePoint, type LiveInk, type PageInk, type Port, type PresentState, type SyncMessage } from "./sync"
import { STOPPED } from "./timer"

/** Ports on one channel, as `BroadcastChannel`s of one name are: each message reaches every port
 * but the one that sent it, as a structured clone. */
function channel() {
  const ports: { listeners: Set<(event: MessageEvent) => void> }[] = []
  const sent: SyncMessage[] = []
  const open = (): Port => {
    const port = { listeners: new Set<(event: MessageEvent) => void>() }
    ports.push(port)
    return {
      postMessage(message) {
        sent.push(message)
        for (const other of ports) if (other !== port) for (const listener of other.listeners) listener(new MessageEvent("message", { data: structuredClone(message) }))
      },
      addEventListener: (_, listener) => port.listeners.add(listener),
      removeEventListener: (_, listener) => port.listeners.delete(listener),
    }
  }
  return { open, sent }
}

const SHOWN: Omit<PresentState, "presenter" | "revision"> = { slide: { id: "intro", index: 0 }, step: 1, blank: null, timer: STOPPED, cursor: { x: 0.5, y: 0.25 } }
const STROKE: Stroke = { id: "s1", tool: "pen", color: "blue", points: [0.1, 0.2, 0.3, 0.4] }
const INK: PageInk = { presenter: "p", revision: 1, slide: "intro", strokes: [STROKE] }
const LIVE: LiveInk = { presenter: "p", revision: 1, slide: "intro", stroke: STROKE }

test("an audience that opens after the presenter asks for the state and gets the latest", () => {
  const { open } = channel()
  const presenter = presenterSync(open(), "p1", () => {})
  presenter.publish(SHOWN)
  presenter.publish({ ...SHOWN, step: 2 })
  const followed: PresentState[] = []
  audienceSync(open(), (state) => followed.push(state))
  expect(followed).toEqual([{ ...SHOWN, step: 2, presenter: "p1", revision: 2 }])
})

test("the audience follows each new state and forwards commands, and never sends a state", () => {
  const { open, sent } = channel()
  const commands: Command[] = []
  const presenter = presenterSync(open(), "p1", (command) => commands.push(command))
  const followed: number[] = []
  const audience = audienceSync(open(), (state) => followed.push(state.step))
  presenter.publish(SHOWN)
  presenter.publish({ ...SHOWN, step: 0 })
  audience.command("next-step")
  expect([followed, commands]).toEqual([[1, 0], ["next-step"]])
  expect(sent.filter(({ type }) => type === "state")).toHaveLength(2)
})

test("an audience takes no state older than the last from one presenter, and any state from a new one", () => {
  const state = (presenter: string, revision: number): PresentState => ({ ...SHOWN, presenter, revision })
  expect([newer(null, state("a", 1)), newer(state("a", 3), state("a", 2)), newer(state("a", 3), state("a", 4)), newer(state("a", 3), state("b", 1))]).toEqual([true, false, true, true])
})

test.each<[unknown, SyncMessage | null]>([
  [{ type: "hello" }, { type: "hello" }],
  [{ type: "command", command: "next-slide", presenter: "p" }, { type: "command", command: "next-slide", presenter: "p" }],
  [{ type: "command", command: "next-slide" }, null],
  [{ type: "command", command: "go-to", presenter: "p" }, null],
  [{ type: "end", presenter: "p", left: true }, { type: "end", presenter: "p", left: true }],
  [{ type: "end", presenter: "p" }, null],
  [{ type: "state", state: { ...SHOWN, presenter: "p".repeat(65), revision: 1 } }, null],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: 2 ** 53 } }, null],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: 1, step: 100 } }, null],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: 1, slide: { id: "f".repeat(257), index: 0 } } }, null],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: 1 } }, { type: "state", state: { ...SHOWN, presenter: "p", revision: 1 } }],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: 1, cursor: { x: 2, y: 0 } } }, null],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: 1, blank: "grey" } }, null],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: -1 } }, null],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: 1, timer: {} } }, null],
  [{ type: "ink", ink: INK }, { type: "ink", ink: INK }],
  [{ type: "ink", ink: { ...INK, strokes: [{ ...STROKE, points: [2, 0] }] } }, null],
  [{ type: "ink", ink: { ...INK, strokes: "all" } }, null],
  [{ type: "ink", ink: { ...INK, slide: 3 } }, null],
  [{ type: "live", live: LIVE }, { type: "live", live: LIVE }],
  [{ type: "live", live: { ...LIVE, stroke: null } }, { type: "live", live: { ...LIVE, stroke: null } }],
  [{ type: "live", live: { ...LIVE, stroke: { ...STROKE, tool: "spray" } } }, null],
  [{ type: "live", live: { ...LIVE, revision: -1 } }, null],
  ["hello", null],
  [null, null],
])("%o reads as %o", (data, message) => {
  expect(parseMessage(data)).toEqual(message)
})

test("a malformed message changes nothing at either end", () => {
  const { open } = channel()
  const commands: Command[] = []
  presenterSync(open(), "p1", (command) => commands.push(command))
  const followed: PresentState[] = []
  audienceSync(open(), (state) => followed.push(state))
  const stranger = open()
  stranger.postMessage({ type: "command", command: "escape" } as unknown as SyncMessage)
  stranger.postMessage({ type: "state", state: { step: 3 } } as unknown as SyncMessage)
  expect([commands, followed]).toEqual([[], []])
})

test.each<[number, number, { x: number; y: number } | null]>([
  [150, 100, { x: 0.5, y: 0 }],
  [200, 150, { x: 1, y: 0.5 }],
  [99, 120, null],
  [150, 201, null],
])("the laser at %d, %d over a picture at 100, 100 sized 100 by 100 points at %o", (x, y, point) => {
  expect(slidePoint({ left: 100, top: 100, width: 100, height: 100 }, x, y)).toEqual(point)
})

test("each talk about each deck has its own channel", () => {
  expect(new Set([channelName("a", "t"), channelName("b", "t"), channelName("a", "u")]).size).toBe(3)
})

test("an audience follows the first presenter it hears and forwards commands to it alone, until that presenter ends the talk", () => {
  const { open, sent } = channel()
  const steps: [string, number][] = []
  const ends: boolean[] = []
  const audience = audienceSync(open(), (state) => steps.push([state.presenter, state.step]), { end: (left) => ends.push(left) })
  const first = presenterSync(open(), "p1", () => {})
  const second = presenterSync(open(), "p2", () => {})
  first.publish(SHOWN)
  second.publish({ ...SHOWN, step: 3 })
  audience.command("next-step")
  second.end(true)
  first.end(false)
  second.publish({ ...SHOWN, step: 2 })
  expect([steps, ends]).toEqual([[["p1", 1], ["p2", 2]], [false]])
  expect(sent.filter(({ type }) => type === "command")).toEqual([{ type: "command", command: "next-step", presenter: "p1" }])
})

test("a presenter hears another presenter of the same talk until it ends, and takes only the commands sent to it", () => {
  const { open } = channel()
  const rivals: boolean[] = []
  const commands: Command[] = []
  presenterSync(open(), "p1", (command) => commands.push(command), (present) => rivals.push(present))
  const second = presenterSync(open(), "p2", () => {})
  second.publish(SHOWN)
  second.end(false)
  const stranger = open()
  stranger.postMessage({ type: "command", command: "next-step", presenter: "p2" })
  stranger.postMessage({ type: "command", command: "previous-step", presenter: "p1" })
  expect([rivals, commands]).toEqual([[true, false], ["previous-step"]])
})

test("the audience hears the presenter's ink and the stroke being drawn, each newer than the last of its kind, and an audience that opens late hears the latest ink", () => {
  const { open } = channel()
  const presenter = presenterSync(open(), "p1", () => {})
  presenter.publishInk({ slide: "intro", strokes: [] })
  presenter.publishInk({ slide: "intro", strokes: [STROKE] })
  const inks: PageInk[] = []
  const lives: (Stroke | null)[] = []
  audienceSync(open(), () => {}, { ink: (ink) => inks.push(ink), live: (live) => lives.push(live.stroke) })
  expect(inks.map(({ strokes, presenter }) => [strokes, presenter])).toEqual([[[STROKE], "p1"]])
  presenter.publishLive({ slide: "intro", stroke: STROKE })
  presenter.publishLive({ slide: "intro", stroke: null })
  presenter.publish(SHOWN)
  presenter.publishInk({ slide: "next", strokes: [] })
  expect([lives, inks.map(({ slide }) => slide)]).toEqual([[STROKE, null], ["intro", "next"]])
})

test("ink of a slide newer than the stroke drawn over it ends the stroke, and a later send of the stroke never brings it back", () => {
  const { open } = channel()
  const lives: (Stroke | null)[] = []
  audienceSync(open(), () => {}, { live: (live) => lives.push(live.stroke) })
  const presenter = open()
  presenter.postMessage({ type: "live", live: { ...LIVE, revision: 1 } })
  presenter.postMessage({ type: "ink", ink: { ...INK, revision: 2, slide: "other" } })
  presenter.postMessage({ type: "ink", ink: { ...INK, revision: 3 } })
  presenter.postMessage({ type: "live", live: { ...LIVE, revision: 2 } })
  expect(lives).toEqual([STROKE, null])
})

test("an audience takes no ink older than the last it took from a presenter", () => {
  const { open } = channel()
  const inks: number[] = []
  audienceSync(open(), () => {}, { ink: (ink) => inks.push(ink.revision) })
  const stranger = open()
  for (const revision of [2, 1, 3]) stranger.postMessage({ type: "ink", ink: { ...INK, revision } })
  expect(inks).toEqual([2, 3])
})
