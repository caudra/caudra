import { expect, test } from "bun:test"

import { nodeIdSchema } from "@/lib/node"
import { NODE_EVENT, NODES_EVENT, parseEvents, RENEW_EVENT, SNAPSHOT_EVENT, STATUS_EVENT, type SessionStatus } from "@/status/stream"

const WORKING: SessionStatus = { session: "s1", state: "working", subagents: [], more: 0, holder: "server" }
const KEEP_ALIVE = ":\n\n"
const NODE = nodeIdSchema.parse("r".repeat(43))
const OTHER_NODE = nodeIdSchema.parse("o".repeat(43))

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
  const presence = { node: NODE, online: false, revoked: true, instances: [] }
  expect(parseEvents(frame(NODE_EVENT, presence)).events).toEqual([{ kind: NODE_EVENT, presences: [presence] }])
})

test("the nodes a stream opens with are told as one event, without the ones of another shape", () => {
  const revoked = { node: NODE, online: false, revoked: true, instances: [] }
  const linked = { node: OTHER_NODE, online: true, revoked: false, instances: [] }
  const events = parseEvents(frame(NODES_EVENT, [revoked, { node: NODE }, linked])).events
  expect(events).toEqual([{ kind: NODE_EVENT, presences: [revoked, linked] }])
})

test.each([
  ["an id no node has", NODE_EVENT, { node: "not a node", online: true, revoked: false, instances: [] }],
  ["no revocation", NODE_EVENT, { node: NODE, online: true, instances: [] }],
  ["no instances", NODE_EVENT, { node: NODE, online: true, revoked: false }],
  ["one node rather than a list", NODES_EVENT, { node: NODE, online: true, revoked: false, instances: [] }],
  ["no node of a node event's shape", NODES_EVENT, [{ node: NODE }]],
])("a presence with %s is skipped", (_, name, data) => {
  expect(parseEvents(frame(name, data)).events).toEqual([])
})
