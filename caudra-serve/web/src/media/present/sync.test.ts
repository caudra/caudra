import { expect, test } from "bun:test"

import type { Command } from "./keys"
import { audienceSync, channelName, newer, parseMessage, presenterSync, slidePoint, type Port, type PresentState, type SyncMessage } from "./sync"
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
  [{ type: "command", command: "next-slide" }, { type: "command", command: "next-slide" }],
  [{ type: "command", command: "go-to" }, null],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: 1 } }, { type: "state", state: { ...SHOWN, presenter: "p", revision: 1 } }],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: 1, cursor: { x: 2, y: 0 } } }, null],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: 1, blank: "grey" } }, null],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: -1 } }, null],
  [{ type: "state", state: { ...SHOWN, presenter: "p", revision: 1, timer: {} } }, null],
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

test("each deck has its own channel", () => {
  expect(channelName("a")).not.toBe(channelName("b"))
})
