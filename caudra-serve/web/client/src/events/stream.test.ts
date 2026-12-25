import { expect, test } from "bun:test"

import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import {
  APPS_EVENT,
  BOARD_EVENT,
  BROWSER_EVENT,
  COMPUTERS_EVENT,
  DEVICES_EVENT,
  INBOX_EVENT,
  INFO_EVENT,
  NODE_EVENT,
  NODES_EVENT,
  parseEvents,
  PROJECTS_EVENT,
  RENEW_EVENT,
  SESSIONS_EVENT,
  SNAPSHOT_EVENT,
  SPACES_EVENT,
  STATUS_EVENT,
  TERMINALS_EVENT,
  type SessionStatus,
  type StreamEvent,
} from "@/events/stream"

const WORKING: SessionStatus = { session: "s1", state: "working", subagents: [], more: 0, holder: "server" }
const KEEP_ALIVE = ":\n\n"
const NODE = testNodeId("node")
const OTHER_NODE = testNodeId("other_node")
const INFO = { version: "0.2.0", pid: 42, started_at: "2026-11-09T00:00:00Z", ephemeral: false }
const PROJECT = { id: "p1", root: "/work/p1", name: "p1", worktrees: null, sessions: [] }
const TERMINAL = { id: 1, cwd: "/work/p1", command: null, exited: false }
const NEWS = { node: SELF_NODE, project: PROJECT.id, running: false, tabs: [], install: { state: "idle" } }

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

test.each([
  [INFO_EVENT, INFO, { kind: INFO_EVENT, info: INFO }],
  [PROJECTS_EVENT, { node: SELF_NODE, tree: [PROJECT] }, { kind: PROJECTS_EVENT, node: SELF_NODE, tree: [PROJECT] }],
  [SESSIONS_EVENT, { node: SELF_NODE, clock: 7 }, { kind: SESSIONS_EVENT, node: SELF_NODE, clock: 7 }],
  [BOARD_EVENT, { node: SELF_NODE, repository: PROJECT.root, clock: 3 }, { kind: BOARD_EVENT, node: SELF_NODE, repository: PROJECT.root, clock: 3 }],
  [TERMINALS_EVENT, { node: SELF_NODE, terminals: [TERMINAL] }, { kind: TERMINALS_EVENT, node: SELF_NODE, terminals: [TERMINAL] }],
  [BROWSER_EVENT, NEWS, { kind: BROWSER_EVENT, browser: NEWS }],
  [DEVICES_EVENT, { clock: 4 }, { kind: DEVICES_EVENT, clock: 4 }],
  [COMPUTERS_EVENT, { node: SELF_NODE, clock: 5 }, { kind: COMPUTERS_EVENT, node: SELF_NODE, clock: 5 }],
  [INBOX_EVENT, { version: 6 }, { kind: INBOX_EVENT, version: 6 }],
  [SPACES_EVENT, { revision: 12 }, { kind: SPACES_EVENT, revision: 12 }],
])("a %s event is told", (name, data, told) => {
  expect(parseEvents(frame(name, data)).events).toEqual([told as StreamEvent])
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

test("an app change is told, and one of another shape is skipped", () => {
  const change = { app: "tracker", revision: "rev1", state_clock: 3 }
  const { events } = parseEvents(frame(APPS_EVENT, change) + frame(APPS_EVENT, { app: "tracker" }))
  expect(events).toEqual([{ kind: APPS_EVENT, change }])
})
