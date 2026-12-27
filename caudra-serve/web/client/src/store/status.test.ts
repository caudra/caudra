import { expect, test } from "bun:test"

import { TEST_PAGE } from "@/test/page"
import { browserProjectKey, chatTab, HOME_TAB } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { NODES_PATH, type LinkedNode, type NodePolicy } from "@/nodes/api"
import type { Project } from "@/projects/api"
import {
  BROWSER_EVENT,
  DEVICES_EVENT,
  INFO_EVENT,
  NODE_EVENT,
  NODES_EVENT,
  PROJECTS_EVENT,
  RENEW_EVENT,
  SESSIONS_EVENT,
  SNAPSHOT_EVENT,
  STATUS_EVENT,
  EVENTS_PATH,
  TERMINALS_EVENT,
  type BrowserNews,
  type NodePresence,
  type SessionStatus,
} from "@/events/stream"
import {
  createAppStore,
  machineOf,
  type StoreDeps,
  STATUS_RETRY_FIRST_MS,
  STATUS_RETRY_MAX_MS,
  STREAM_SILENCE_MS,
  UNAUTHORIZED,
  UNSEEN_KEY,
  WORKING_GRACE_MS,
  type ServerInfo,
  type Update,
} from "@/store"
import type { TerminalInfo } from "@/terminal/api"

const SERVER_BUSY = 503
const BUSY_REASON = "too many Caudra tabs are open on this server. Close one and reload"
/** Enough turns of the event loop for a read to reach the store. */
const TURNS = 50
const NOT_REACHED = "the store never got there"
const CUT_SHORT = "network error"
const NODE = testNodeId("node")
const UNLISTED = testNodeId("unlisted")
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
const BUILD = "b".repeat(64)
const OLD_BUILD = "a".repeat(64)
const INFO: ServerInfo = { version: "0.2.0", pid: 42, started_at: "2026-11-09T00:00:00Z", ephemeral: false, web_ui: BUILD }
const OLD_VERSION = "0.1.9"
const RESTARTED_AT = "2026-11-09T01:00:00Z"
const RENAMED_HUB = "Studio"
const PROJECT: Project = { id: "p1", root: "/work/p1", name: "p1", worktrees: null, sessions: [] }
const TERMINAL: TerminalInfo = { id: 1, cwd: "/work/p1", command: null, exited: false }
const NEWS: BrowserNews = { node: SELF_NODE, project: PROJECT.id, running: true, profile: null, tabs: [], install: { state: "idle" } }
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
    fail: (error: Error) => controller.error(error),
  }
}

/** A store whose event stream answers each request with the next of
 * `answers`, and whose timers wait for the test to run them: `silences`
 * the watchdogs of a stream's silence, `timers` its reconnects and the holds
 * of sessions that stopped working, which `graces` picks out. */
function statusStore(answers: (() => Promise<Response>)[], deps: Partial<StoreDeps> = {}) {
  const timers: { ms: number; run: () => void; cancelled?: true }[] = []
  const silences: { ms: number; run: () => void }[] = []
  const store = createAppStore({
    page: TEST_PAGE,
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
      if (ms === STREAM_SILENCE_MS) {
        silences.push({ ms, run })
        return () => undefined
      }
      const timer: (typeof timers)[number] = { ms, run }
      if (ms >= STATUS_RETRY_FIRST_MS && ms <= STATUS_RETRY_MAX_MS) timers.push(timer)
      return () => void (timer.cancelled = true)
    },
    ...deps,
  })
  store.setState({ refreshProjects: async () => undefined, refreshSessions: async () => undefined })
  return { store, timers, silences, graces: () => timers.filter((timer) => timer.ms === WORKING_GRACE_MS) }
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
  first.send(frame(SNAPSHOT_EVENT, [status("s1", "idle"), status("s2", { blocked: "permission" })]))
  first.send(frame(STATUS_EVENT, status("s1", "working")))
  await until(() => store.getState().statuses.s1?.state === "working")

  first.end()
  await until(() => timers.length === 1)
  expect(store.getState().statusLive).toBe(false)
  timers[0]!.run()
  second.send(frame(SNAPSHOT_EVENT, [status("s2", "idle", "terminal")]))
  await until(() => store.getState().statusLive)

  expect(store.getState().statuses).toEqual({ s2: status("s2", "idle", "terminal") })
})

test.each([
  ["ends", (ended: ReturnType<typeof stream>) => ended.end()],
  ["drops before its end arrives", (ended: ReturnType<typeof stream>) => ended.fail(new TypeError(CUT_SHORT))],
])("a stream the server renews, which then %s, opens again at once and stays live until the next snapshot", async (_, close) => {
  const first = stream()
  const second = stream()
  const answers = [async () => first.response, async () => second.response]
  const { store, timers } = statusStore(answers)
  store.getState().followEvents()
  first.send(frame(SNAPSHOT_EVENT, [status("s1", "working")]))
  await until(() => store.getState().statusLive)

  first.send(frame(RENEW_EVENT, {}))
  await turn()
  close(first)
  await until(() => answers.length === 0)
  const meanwhile = store.getState()
  second.send(frame(SNAPSHOT_EVENT, [status("s2", "idle")]))
  await until(() => Object.hasOwn(store.getState().statuses, "s2"))

  expect(timers).toEqual([])
  expect(meanwhile.statusLive).toBe(true)
  expect(meanwhile.connection).toBe("online")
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

test("what the stream tells of the server, its projects, terminals and browsers reaches the page", async () => {
  const opened = stream()
  const { store } = statusStore([async () => opened.response])
  store.getState().followEvents()
  opened.send(frame(INFO_EVENT, INFO))
  opened.send(frame(SNAPSHOT_EVENT, []))
  opened.send(frame(PROJECTS_EVENT, { node: SELF_NODE, tree: [PROJECT] }))
  opened.send(frame(TERMINALS_EVENT, { node: SELF_NODE, terminals: [TERMINAL] }))
  opened.send(frame(BROWSER_EVENT, NEWS))
  await until(() => Object.keys(store.getState().browserNews).length === 1)

  expect(store.getState()).toMatchObject({
    connection: "online",
    info: INFO,
    projectTree: [PROJECT],
    terminals: [TERMINAL],
    browserNews: { [browserProjectKey(SELF_NODE, NEWS.project)]: NEWS },
  })
})

test("a linked node's projects name the node", async () => {
  const opened = stream()
  const { store } = statusStore([async () => opened.response])
  store.getState().followEvents()
  const worktree = { id: "w1", root: PROJECT.root, branch: "main", main: true, sessions: [] }
  opened.send(frame(SNAPSHOT_EVENT, []))
  opened.send(frame(PROJECTS_EVENT, { node: NODE, tree: [{ ...PROJECT, worktrees: [worktree] }] }))
  await until(() => store.getState().nodeProjects[NODE] !== undefined)

  expect(store.getState().nodeProjects[NODE]).toEqual([
    { ...PROJECT, node: NODE, worktrees: [{ ...worktree, node: NODE }] },
  ])
})

test.each<[string, Pick<StoreDeps, "bundleVersion" | "bundleBuild">, ServerInfo, Update]>([
  ["another version", { bundleVersion: OLD_VERSION, bundleBuild: BUILD }, INFO, { kind: "version", version: INFO.version }],
  [
    "another build on the same version",
    { bundleVersion: INFO.version, bundleBuild: OLD_BUILD },
    INFO,
    { kind: "build", build: BUILD },
  ],
])("a server on %s is announced once, across reconnects", async (_, bundle, info, update) => {
  const first = stream()
  const second = stream()
  const announced: Update[] = []
  const { store, timers } = statusStore([async () => first.response, async () => second.response], {
    ...bundle,
    announceUpdate: (update) => void announced.push(update),
  })
  store.getState().followEvents()
  first.send(frame(INFO_EVENT, info))
  first.send(frame(SNAPSHOT_EVENT, []))
  await until(() => store.getState().statusLive)
  first.end()
  await until(() => timers.length === 1)
  timers[0]!.run()
  second.send(frame(INFO_EVENT, { ...info, pid: info.pid + 1 }))
  second.send(frame(SNAPSHOT_EVENT, []))
  await until(() => store.getState().info?.pid === info.pid + 1)

  expect(announced).toEqual([update])
})

test.each<[string, string | null, ServerInfo]>([
  ["its own build", BUILD, INFO],
  ["a build the page cannot name", null, INFO],
  ["no build it names", OLD_BUILD, { ...INFO, web_ui: undefined }],
])("a server restarted on the page's version and %s is announced nowhere", async (_, bundleBuild, info) => {
  const opened = stream()
  const announced: Update[] = []
  const { store } = statusStore([async () => opened.response], {
    bundleVersion: INFO.version,
    bundleBuild,
    announceUpdate: (update) => void announced.push(update),
  })
  store.getState().followEvents()
  opened.send(frame(INFO_EVENT, { ...info, pid: info.pid + 1, started_at: RESTARTED_AT }))
  opened.send(frame(SNAPSHOT_EVENT, []))
  await until(() => store.getState().statusLive)

  expect(store.getState().info).toMatchObject({ pid: info.pid + 1, started_at: RESTARTED_AT })
  expect(announced).toEqual([])
})

test("info told after the stream opened renames the hub", async () => {
  const opened = stream()
  const { store } = statusStore([async () => opened.response])
  store.getState().followEvents()
  opened.send(frame(INFO_EVENT, INFO))
  opened.send(frame(SNAPSHOT_EVENT, []))
  await until(() => store.getState().statusLive)

  opened.send(frame(INFO_EVENT, { ...INFO, name: RENAMED_HUB }))
  await until(() => store.getState().info?.name === RENAMED_HUB)

  expect(store.getState().info).toEqual({ ...INFO, name: RENAMED_HUB })
})

test("sessions are listed again only when a node's clock moved, and not for a renewed stream's opening", async () => {
  const first = stream()
  const second = stream()
  const { store } = statusStore([async () => first.response, async () => second.response])
  const heard: string[] = []
  store.setState({ hearSessions: (node) => void heard.push(node) })
  store.getState().followEvents()
  first.send(frame(SNAPSHOT_EVENT, []))
  first.send(frame(SESSIONS_EVENT, { node: SELF_NODE, clock: 1 }))
  first.send(frame(SESSIONS_EVENT, { node: SELF_NODE, clock: 1 }))
  first.send(frame(SESSIONS_EVENT, { node: SELF_NODE, clock: 2 }))
  first.send(frame(RENEW_EVENT, {}))
  first.end()
  second.send(frame(SNAPSHOT_EVENT, []))
  second.send(frame(SESSIONS_EVENT, { node: SELF_NODE, clock: 2 }))
  second.send(frame(SESSIONS_EVENT, { node: SELF_NODE, clock: 3 }))
  await until(() => heard.length === 3)
  await settled()

  expect(heard).toEqual([SELF_NODE, SELF_NODE, SELF_NODE])
})

test("an open Devices panel lists again only when the devices clock moved", async () => {
  const opened = stream()
  const { store } = statusStore([async () => opened.response])
  let listed = 0
  store.setState({ refreshDevices: async () => void listed++ })
  store.getState().followEvents()
  opened.send(frame(SNAPSHOT_EVENT, []))
  opened.send(frame(DEVICES_EVENT, { clock: 1 }))
  await settled()
  expect(listed).toBe(0)

  store.setState({ devices: [] })
  opened.send(frame(DEVICES_EVENT, { clock: 1 }))
  opened.send(frame(DEVICES_EVENT, { clock: 2 }))
  await until(() => listed === 1)
  await settled()

  expect(listed).toBe(1)
})

test("the stream sets the connection: online with its snapshot, unreachable once it drops, and the server's reason when refused", async () => {
  const opened = stream()
  const { store, timers } = statusStore([async () => opened.response, async () => new Response(BUSY_REASON, { status: SERVER_BUSY })])
  const stop = store.getState().watch()
  opened.send(frame(SNAPSHOT_EVENT, []))
  await until(() => store.getState().connection === "online")

  opened.end()
  await until(() => store.getState().connection === "unreachable")
  expect(store.getState().streamRefusal).toBeNull()
  timers.at(-1)!.run()
  await until(() => store.getState().streamRefusal === BUSY_REASON)
  expect(store.getState().connection).toBe("unreachable")
  stop()
})

test("a stream silent for twice the keep-alive is dropped and opened again", async () => {
  const opened = stream()
  const { store, timers, silences } = statusStore([async () => opened.response])
  store.getState().followEvents()
  opened.send(frame(SNAPSHOT_EVENT, []))
  await until(() => store.getState().statusLive)

  silences.at(-1)!.run()
  await until(() => !store.getState().statusLive)

  expect(timers.at(-1)!.ms).toBe(STATUS_RETRY_FIRST_MS)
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
    page: TEST_PAGE,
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
    tell: (presence: NodePresence) => opened.send(frame(NODE_EVENT, presence)),
    listings: () => listings,
    listed: () => {
      const listing = store.getState().nodeListing
      return listing?.kind === "listed" ? listing.nodes.find((node) => node.id === NODE) : undefined
    },
  }
}

test("a node that hands the hub management is listed as managed without listing again", async () => {
  const { tell, listed, listings } = await presenceStore([{ ...LINKED, managed: false, no_manage: true }])

  tell({ node: NODE, online: true, revoked: false, instances: [], management: "managing" })
  await until(() => listed()?.managed === true)
  await settled()

  expect(listed()?.no_manage).toBe(false)
  expect(listings()).toBe(0)
})

test("a node tells how far it follows the spaces", async () => {
  const blocked = "Update Caudra on build box so that agents can work there."
  const { tell, listed } = await presenceStore([{ ...LINKED, spaces: { confirmed: null, blocked } }])
  expect(listed()?.spaces?.blocked).toBe(blocked)

  tell({ node: NODE, online: true, revoked: false, instances: [], spaces: { confirmed: SHARED_REVISION, blocked: null } })
  await until(() => listed()?.spaces?.blocked === null)

  expect(listed()?.spaces?.confirmed).toBe(SHARED_REVISION)
})

test("a node that tried to link speaking another wire version reaches the page as a version mismatch until it links", async () => {
  const { tell, reach } = await presenceStore([LINKED])

  tell({ node: NODE, online: false, revoked: false, instances: [], incompatible: true })
  await until(() => reach() === "version")
  tell({ node: NODE, online: true, revoked: false, instances: [] })
  await until(() => reach() === "online")
})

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

test("a node the hub removed leaves the list without listing again", async () => {
  const { tell, listed, listings } = await presenceStore([LINKED])

  tell({ node: NODE, online: false, revoked: false, removed: true, instances: [] })
  await until(() => listed() === undefined)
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

test("a session seen to finish stays unseen across page loads, until it is opened", async () => {
  const saved = new Map<string, string>()
  const storage = {
    getItem: (key: string) => saved.get(key) ?? null,
    setItem: (key: string, value: string) => void saved.set(key, value),
    removeItem: (key: string) => void saved.delete(key),
  }
  const opened = stream()
  const { store, graces } = statusStore([async () => opened.response], { storage })
  store.getState().followEvents()
  opened.send(frame(SNAPSHOT_EVENT, [status("s1", "working"), status("s2", "working")]))
  await until(() => store.getState().statusLive)

  opened.send(frame(STATUS_EVENT, status("s1", "idle")))
  opened.send(frame(STATUS_EVENT, status("s2", "idle")))
  await until(() => graces().length === 2)
  for (const grace of graces()) grace.run()
  expect(Object.keys(store.getState().unseenSessions)).toEqual(["s1", "s2"])
  store.getState().seeSession("s2")

  expect(statusStore([], { storage }).store.getState().unseenSessions).toEqual({ s1: true })
})

test("marking sessions read clears their done marks in one write and looks at each", () => {
  const saved = new Map<string, string>([[UNSEEN_KEY, JSON.stringify(["s1", "s2", "s3"])]])
  const storage = {
    getItem: (key: string) => saved.get(key) ?? null,
    setItem: (key: string, value: string) => void saved.set(key, value),
    removeItem: (key: string) => void saved.delete(key),
  }
  const { store } = statusStore([], { storage })
  const looked: string[] = []
  store.setState({ markLooked: (id: string) => void looked.push(id) })

  store.getState().seeSessions(["s1", "s3", "s4"])

  expect(store.getState().unseenSessions).toEqual({ s2: true })
  expect(JSON.parse(saved.get(UNSEEN_KEY)!)).toEqual(["s2"])
  expect(looked).toEqual(["s1", "s3", "s4"])
})

test("a stored list of unseen sessions that is not one is read as empty", () => {
  const storage = { getItem: () => "{", setItem: () => undefined, removeItem: () => undefined }

  expect(statusStore([], { storage }).store.getState().unseenSessions).toEqual({})
})

/** A store following a stream whose snapshot shows `s1` working. */
async function workingStore() {
  const opened = stream()
  const harness = statusStore([async () => opened.response])
  harness.store.getState().followEvents()
  opened.send(frame(SNAPSHOT_EVENT, [status("s1", "working")]))
  await until(() => harness.store.getState().statusLive)
  return { ...harness, send: opened.send }
}

test("a session that rests between its runs reads as working throughout and is never marked done", async () => {
  const { store, graces, send } = await workingStore()

  send(frame(STATUS_EVENT, status("s1", "idle")))
  await until(() => graces().length === 1)
  expect(store.getState().statuses.s1?.state).toBe("working")
  send(frame(STATUS_EVENT, status("s1", "working")))
  await until(() => graces()[0]!.cancelled === true)

  expect(store.getState().statuses.s1?.state).toBe("working")
  expect(store.getState().unseenSessions).toEqual({})
})

test("a session that rests past the grace reads as what it last said, and is marked done once", async () => {
  const { store, graces, send } = await workingStore()

  send(frame(STATUS_EVENT, status("s1", "idle")))
  send(frame(STATUS_EVENT, status("s1", "done")))
  await settled()
  expect(graces()).toHaveLength(1)
  expect(store.getState().statuses.s1?.state).toBe("working")
  graces()[0]!.run()

  expect(store.getState().statuses.s1?.state).toBe("done")
  expect(store.getState().unseenSessions).toEqual({ s1: true })
})

test("a session the page showed when it stopped is not marked done, though the page left it before the grace ended", async () => {
  const { store, graces, send } = await workingStore()
  store.getState().openCenterTab(chatTab("s1", SELF_NODE), { focus: true })

  send(frame(STATUS_EVENT, status("s1", "idle")))
  await until(() => graces().length === 1)
  store.getState().focusCenterTab(HOME_TAB)
  graces()[0]!.run()

  expect(store.getState().statuses.s1?.state).toBe("idle")
  expect(store.getState().unseenSessions).toEqual({})
})

test("a session that starts working goes first in the working order, and one that rests past the grace leaves it", async () => {
  const { store, graces, send } = await workingStore()
  expect(store.getState().workingOrder).toEqual(["s1"])

  send(frame(STATUS_EVENT, status("s2", "working")))
  await until(() => store.getState().workingOrder.length === 2)
  expect(store.getState().workingOrder).toEqual(["s2", "s1"])
  send(frame(STATUS_EVENT, status("s1", "idle")))
  await until(() => graces().length === 1)
  expect(store.getState().workingOrder).toEqual(["s2", "s1"])
  graces()[0]!.run()

  expect(store.getState().workingOrder).toEqual(["s2"])
})

test.each([
  ["waits for an approval", status("s1", { blocked: "permission" })],
  ["failed", status("s1", "error")],
  ["closed", status("s1", null, null)],
])("a working session that %s says so at once", async (_, told) => {
  const { store, graces, send } = await workingStore()

  send(frame(STATUS_EVENT, told))
  await until(() => store.getState().statuses.s1?.state !== "working")

  expect(graces()).toEqual([])
})

test("a snapshot during a hold replaces it, and the hold's end changes nothing", async () => {
  const { store, graces, send } = await workingStore()
  send(frame(STATUS_EVENT, status("s1", "idle")))
  await until(() => graces().length === 1)

  send(frame(SNAPSHOT_EVENT, [status("s2", "working")]))
  await until(() => graces()[0]!.cancelled === true)
  graces()[0]!.run()

  expect(store.getState().statuses).toEqual({ s2: status("s2", "working") })
  expect(store.getState().unseenSessions).toEqual({})
})
