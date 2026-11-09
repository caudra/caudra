import { expect, test } from "bun:test"

import { nodeIdSchema } from "@/lib/node"
import { NODES_PATH, type LinkedNode, type NodePolicy } from "@/nodes/api"
import {
  NODE_EVENT,
  NODES_EVENT,
  RENEW_EVENT,
  SNAPSHOT_EVENT,
  STATUS_EVENT,
  EVENTS_PATH,
  type NodePresence,
  type SessionStatus,
} from "@/events/stream"
import { createAppStore, machineOf, STATUS_RETRY_FIRST_MS, STATUS_RETRY_MAX_MS, UNAUTHORIZED } from "@/store"

const SERVER_BUSY = 503
const BUSY_REASON = "too many Caudra tabs are open on this server. Close one and reload"
/** Enough turns of the event loop for a read to reach the store. */
const TURNS = 50
const NOT_REACHED = "the store never got there"
const NODE = nodeIdSchema.parse("r".repeat(43))
const UNLISTED = nodeIdSchema.parse("u".repeat(43))
const SEEN = Date.UTC(2026, 9, 30, 12)
const LINKED: LinkedNode = {
  id: NODE,
  label: "build box",
  kind: "remote",
  online: true,
  instances: [],
  sessions: { total: 0, offline: 0 },
  scopes: [],
  created_at: SEEN,
  last_seen: SEEN,
  revoked_at: null,
}
const SHARED_REVISION = 1
const POLICY: NodePolicy = {
  revision: SHARED_REVISION,
  paused: false,
  allow_new_sessions: true,
  max_permission_mode: "ask",
  services: [],
  roots: [],
}

function instances(policy: NodePolicy | null): LinkedNode["instances"] {
  if (policy === null) return []
  return [{ instance: "i-node", process_kind: "headless", pid: 1, app_version: "0.2.0", linked_at: SEEN, policy }]
}

const status = (session: string, state: SessionStatus["state"], holder: SessionStatus["holder"] = "server") => ({
  session,
  state,
  subagents: [],
  more: 0,
  holder,
})

function frame(name: string, data: unknown): string {
  return `event: ${name}\ndata: ${JSON.stringify(data)}\n\n`
}

/** A response whose body the test writes. */
function stream() {
  const encoder = new TextEncoder()
  let controller!: ReadableStreamDefaultController<Uint8Array>
  const body = new ReadableStream<Uint8Array>({
    start: (opened) => {
      controller = opened
    },
  })
  return {
    response: new Response(body),
    send: (text: string) => controller.enqueue(encoder.encode(text)),
    end: () => controller.close(),
  }
}

/** A store whose event stream answers each request with the next of
 * `answers`, and whose timers wait for the test to run them. */
function statusStore(answers: (() => Promise<Response>)[]) {
  const timers: { ms: number; run: () => void }[] = []
  const store = createAppStore({
    fetch: (async (path: string) => {
      expect(path).toBe(EVENTS_PATH)
      const answer = answers.shift()
      if (answer === undefined) {
        return new Promise(() => undefined)
      }
      return answer()
    }) as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: (run, ms) => {
      timers.push({ ms, run })
      return () => undefined
    },
  })
  store.setState({ refreshProjects: async () => undefined, refreshSessions: async () => undefined })
  return { store, timers }
}

const turn = () => new Promise((resolve) => setTimeout(resolve, 0))

async function until(reached: () => boolean) {
  for (let turns = 0; turns < TURNS && !reached(); turns++) {
    await turn()
  }
  expect(reached(), NOT_REACHED).toBe(true)
}

/** Lets every read the store started settle. */
async function settled() {
  for (let turns = 0; turns < TURNS; turns++) {
    await turn()
  }
}

test("a reconnect's snapshot replaces what was heard before the stream dropped", async () => {
  const first = stream()
  const second = stream()
  const { store, timers } = statusStore([async () => first.response, async () => second.response])
  store.getState().followEvents()
  first.send(frame(SNAPSHOT_EVENT, [status("s1", "working"), status("s2", { blocked: "permission" })]))
  first.send(frame(STATUS_EVENT, status("s1", "idle")))
  await until(() => store.getState().statuses.s1?.state === "idle")

  first.end()
  await until(() => timers.length === 1)
  expect(store.getState().statusLive).toBe(false)
  timers[0]!.run()
  second.send(frame(SNAPSHOT_EVENT, [status("s2", "idle", "terminal")]))
  await until(() => store.getState().statusLive)

  expect(store.getState().statuses).toEqual({ s2: status("s2", "idle", "terminal") })
})

test("a stream the server renews opens again at once and stays live until the next snapshot", async () => {
  const first = stream()
  const second = stream()
  const answers = [async () => first.response, async () => second.response]
  const { store, timers } = statusStore(answers)
  store.getState().followEvents()
  first.send(frame(SNAPSHOT_EVENT, [status("s1", "working")]))
  await until(() => store.getState().statusLive)

  first.send(frame(RENEW_EVENT, {}))
  first.end()
  await until(() => answers.length === 0)
  const meanwhile = store.getState()
  second.send(frame(SNAPSHOT_EVENT, [status("s2", "idle")]))
  await until(() => Object.hasOwn(store.getState().statuses, "s2"))

  expect(timers).toEqual([])
  expect(meanwhile.statusLive).toBe(true)
  expect(meanwhile.statuses).toEqual({ s1: status("s1", "working") })
  expect(store.getState().statuses).toEqual({ s2: status("s2", "idle") })
})

test("a session open nowhere drops out", async () => {
  const opened = stream()
  const { store } = statusStore([async () => opened.response])
  store.getState().followEvents()
  opened.send(frame(SNAPSHOT_EVENT, [status("s1", "working")]))
  await until(() => store.getState().statusLive)

  opened.send(frame(STATUS_EVENT, status("s1", null, null)))

  await until(() => !Object.hasOwn(store.getState().statuses, "s1"))
})

test("holder changes refresh session and project lists, ordinary activity does not", async () => {
  const opened = stream()
  const { store } = statusStore([async () => opened.response])
  let projects = 0
  let sessions = 0
  store.setState({
    refreshProjects: async () => { projects++ },
    refreshSessions: async () => { sessions++ },
  })
  store.getState().followEvents()
  opened.send(frame(SNAPSHOT_EVENT, [status("s1", "working")]))
  opened.send(frame(STATUS_EVENT, status("s1", "idle")))
  await until(() => store.getState().statuses.s1?.state === "idle")
  expect([projects, sessions]).toEqual([0, 0])
  opened.send(frame(STATUS_EVENT, status("s1", null, null)))
  await until(() => !Object.hasOwn(store.getState().statuses, "s1"))
  expect([projects, sessions]).toEqual([1, 1])
  opened.send(frame(STATUS_EVENT, status("s1", "idle", "terminal")))
  await until(() => store.getState().statuses.s1?.holder === "terminal")
  expect([projects, sessions]).toEqual([2, 2])
  store.getState().stopEvents()
})

test("a session told open before it was saved refreshes the lists again once it is saved", async () => {
  const opened = stream()
  const { store } = statusStore([async () => opened.response])
  let projects = 0
  let sessions = 0
  store.setState({
    refreshProjects: async () => { projects++ },
    refreshSessions: async () => { sessions++ },
  })
  store.getState().followEvents()
  opened.send(frame(SNAPSHOT_EVENT, []))
  opened.send(frame(STATUS_EVENT, status("s1", "idle", "terminal")))
  await until(() => store.getState().statuses.s1?.holder === "terminal")
  expect([projects, sessions]).toEqual([1, 1])

  opened.send(frame(STATUS_EVENT, { ...status("s1", "idle", "terminal"), saved: true }))
  await until(() => store.getState().statuses.s1?.saved === true)
  expect([projects, sessions]).toEqual([2, 2])
  opened.send(frame(STATUS_EVENT, { ...status("s1", "working", "terminal"), saved: true }))
  await until(() => store.getState().statuses.s1?.state === "working")
  expect([projects, sessions]).toEqual([2, 2])
  store.getState().stopEvents()
})

test("reconnects back off to a cap, and start over once a stream opens", async () => {
  const opened = stream()
  const refusals = Array.from({ length: 6 }, () => async () => new Response(BUSY_REASON, { status: SERVER_BUSY }))
  const { store, timers } = statusStore([...refusals, async () => opened.response])
  store.getState().followEvents()

  for (let attempt = 1; attempt <= refusals.length; attempt++) {
    await until(() => timers.length === attempt)
    timers.at(-1)!.run()
  }
  opened.send(frame(SNAPSHOT_EVENT, []))
  await until(() => store.getState().statusLive)
  opened.end()
  await until(() => timers.length === refusals.length + 1)

  expect(timers.map((timer) => timer.ms)).toEqual([
    STATUS_RETRY_FIRST_MS,
    STATUS_RETRY_FIRST_MS * 2,
    STATUS_RETRY_FIRST_MS * 4,
    STATUS_RETRY_FIRST_MS * 8,
    STATUS_RETRY_MAX_MS,
    STATUS_RETRY_MAX_MS,
    STATUS_RETRY_FIRST_MS,
  ])
})

test("a signed-out browser stops asking", async () => {
  let asked = false
  const { store, timers } = statusStore([
    async () => {
      asked = true
      return new Response(null, { status: UNAUTHORIZED })
    },
  ])

  store.getState().followEvents()
  await until(() => asked)
  await settled()

  expect(timers).toEqual([])
})

/** A store following an open event stream, whose hub lists `nodes`, or
 * answers with `listed` when given, and counts how often it was asked to. */
async function presenceStore(nodes: LinkedNode[], listed?: Promise<LinkedNode[]>) {
  const opened = stream()
  let listings = 0
  const store = createAppStore({
    fetch: (async (path: string) => {
      if (path === NODES_PATH) {
        listings++
        return Response.json(await (listed ?? nodes))
      }
      expect(path).toBe(EVENTS_PATH)
      return opened.response
    }) as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ nodeListing: { kind: "listed", nodes } })
  store.getState().followEvents()
  opened.send(frame(SNAPSHOT_EVENT, []))
  await until(() => store.getState().statusLive)
  return {
    reach: () => machineOf(store.getState(), NODE)?.reach,
    send: (node: string, online: boolean, revoked: boolean, policy: number | null = null) =>
      opened.send(frame(NODE_EVENT, { node, online, revoked, instances: online ? instances(policy === null ? null : { ...POLICY, revision: policy }) : [] })),
    sendOpening: (presences: NodePresence[]) => opened.send(frame(NODES_EVENT, presences)),
    listings: () => listings,
  }
}

test("the nodes a stream opens with apply on top of the list", async () => {
  const { reach, sendOpening, listings } = await presenceStore([{ ...LINKED, online: false }])

  sendOpening([{ node: NODE, online: false, revoked: true, instances: [] }])
  await until(() => reach() === "revoked")
  await settled()

  expect(listings()).toBe(0)
})

test("a presence told while the hub lists the nodes outlives that listing", async () => {
  let answer!: (nodes: LinkedNode[]) => void
  const { reach, send, listings } = await presenceStore([LINKED], new Promise((resolve) => (answer = resolve)))

  send(UNLISTED, true, false)
  await until(() => listings() === 1)
  send(NODE, false, false)
  await until(() => reach() === "offline")
  answer([LINKED])
  await settled()

  expect(reach()).toBe("offline")
})

test("a node that drops its link shows offline at once, without listing again", async () => {
  const { reach, send, listings } = await presenceStore([LINKED])

  send(NODE, false, false)
  await until(() => reach() === "offline")
  await settled()

  expect(listings()).toBe(0)
})

test("a node revoked while offline shows revoked", async () => {
  const { reach, send, listings } = await presenceStore([{ ...LINKED, online: false }])

  send(NODE, false, true)
  await until(() => reach() === "revoked")
  await settled()

  expect(listings()).toBe(0)
})

test.each([
  ["a node the list does not hold yet", UNLISTED, true, null, null, true],
  ["a node that links again", NODE, false, null, null, true],
  ["a node that stays linked", NODE, true, null, null, false],
  ["a node that tells its first policy", NODE, true, null, SHARED_REVISION, false],
  ["a node that tells another policy", NODE, true, POLICY, SHARED_REVISION + 1, false],
  ["a node that keeps its policy", NODE, true, POLICY, SHARED_REVISION, false],
])("%s is listed again only when its row may have changed", async (_, node, listedOnline, listedPolicy, told, again) => {
  const { send, listings } = await presenceStore([{ ...LINKED, online: listedOnline, instances: instances(listedPolicy) }])

  send(node, true, false, told)
  await settled()

  expect(listings()).toBe(again ? 1 : 0)
})
