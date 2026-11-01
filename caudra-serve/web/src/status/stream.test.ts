import { expect, test } from "bun:test"

import { nodeIdSchema } from "@/lib/node"
import { NODE_EVENT, parseEvents, RENEW_EVENT, SNAPSHOT_EVENT, STATUS_EVENT, type SessionStatus } from "@/status/stream"

const WORKING: SessionStatus = { session: "s1", state: "working", subagents: [], more: 0, holder: "server" }
const KEEP_ALIVE = ":\n\n"
const NODE = nodeIdSchema.parse("r".repeat(43))

function frame(name: string, data: unknown): string {
  return `event: ${name}\ndata: ${JSON.stringify(data)}\n\n`
}

test("events split across reads are told once whole", () => {
  const whole = frame(SNAPSHOT_EVENT, [WORKING]) + KEEP_ALIVE + frame(STATUS_EVENT, WORKING)
  const cut = whole.length - 5

  const first = parseEvents(whole.slice(0, cut))
  const second = parseEvents(first.rest + whole.slice(cut))

  expect(first.events).toEqual([{ kind: SNAPSHOT_EVENT, sessions: [WORKING] }])
  expect(second.events).toEqual([{ kind: STATUS_EVENT, status: WORKING }])
  expect(second.rest).toBe("")
})

test("a renewal is told", () => {
  expect(parseEvents(frame(RENEW_EVENT, {})).events).toEqual([{ kind: RENEW_EVENT }])
})

test("events of other names are skipped", () => {
  expect(parseEvents(frame("other", WORKING)).events).toEqual([])
})

test("a node's presence is told with its id", () => {
  const presence = { node: NODE, online: false, revoked: true }
  expect(parseEvents(frame(NODE_EVENT, presence)).events).toEqual([{ kind: NODE_EVENT, presence }])
})

test.each([
  ["an id no node has", { node: "not a node", online: true, revoked: false }],
  ["no revocation", { node: NODE, online: true }],
])("a node event with %s is skipped", (_, data) => {
  expect(parseEvents(frame(NODE_EVENT, data)).events).toEqual([])
})
