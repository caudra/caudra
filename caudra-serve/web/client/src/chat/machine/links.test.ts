import { expect, test } from "bun:test"

import { LINK_DISABLED_CLOSE, LINK_END_TEXT, LINK_LOST_CLOSE, LINK_REFUSED_CLOSE, LINK_VERSION_CLOSE } from "@/lib/link-end"
import { linkEndedText } from "@/chat/machine/selectors"
import { NEW_SESSIONS_OFF, SESSION_NOT_SERVED } from "@/nodes/routing"
import { RETRY_FIRST_MS, RETRY_MAX_MS, type ChatModel } from "@/chat/machine/model"
import {
  ALLOWED,
  ASKED,
  CANCELLED,
  chatStory,
  DIR,
  DROPPED_CLOSE,
  effects,
  given,
  heldBy,
  INSTANCE,
  instanceRow,
  linkedNode,
  linkedReady,
  LINKED,
  LINKED_KEY,
  listing,
  LOAD_SIDE_EFFECTS,
  message,
  model,
  opens,
  permission,
  SECOND_INSTANCE,
  SECOND_KEY,
  SECOND_SESSION,
  SELF,
  selfReady,
  SESSION,
  staysPut,
  world,
} from "@/chat/machine/fixtures"

const ONLINE = { connection: "online" as const }
const LINKED_LISTING = { nodeListing: listing(linkedNode()) }
const TWO_TUIS = {
  nodeListing: listing(linkedNode([instanceRow(INSTANCE, { process_kind: "tui" }), instanceRow(SECOND_INSTANCE, { process_kind: "tui", pid: 2 })])),
  statuses: { [SESSION]: heldBy(SESSION, LINKED, INSTANCE), [SECOND_SESSION]: heldBy(SECOND_SESSION, LINKED, SECOND_INSTANCE) },
}
const MODELS = { models: [], favorites: [] } as never

test("the server's own socket opens once signed in and says what the server supports", () => {
  chatStory(
    given(),
    world(ONLINE),
    effects.expectExact([{ type: "OpenSocket", key: SELF, target: { node: SELF }, channel: 1 }]),
    model((current) => expect(current.chatConnection).toBe("connecting")),
    message({ type: "SocketOpened", key: SELF, channel: 1, features: ["session/cancel"], models: MODELS }),
    effects.expectExact([
      { type: "SetServerFeatures", features: ["session/cancel"] },
      { type: "SetModels", models: MODELS },
    ]),
    model((current) => expect(current).toMatchObject({ chatConnection: "open", chatError: null }))
  )
})

test("a dropped socket backs off, doubling up to its cap, and reconnects", () => {
  const failures = [RETRY_FIRST_MS, 2 * RETRY_FIRST_MS, 4 * RETRY_FIRST_MS, 8 * RETRY_FIRST_MS, RETRY_MAX_MS, RETRY_MAX_MS]
  chatStory(
    given({}, ONLINE),
    world(ONLINE),
    opens(SELF),
    effects.ignore(),
    message({ type: "SocketClosed", key: SELF, channel: 1, code: DROPPED_CLOSE }),
    model((current) => expect(current.chatConnection).toBe("reconnecting")),
    effects.expect("AbortDirectories", { key: SELF }),
    ...failures.flatMap((ms, index) => [
      effects.resolve("StartTimer", ({ then }) => then, { id: `retry:${SELF}`, ms }),
      effects.resolve("OpenSocket", ({ channel }) => ({ type: "SocketFailed", key: SELF, channel, error: { message: "down" } }), { channel: index + 2 }),
      model((current) => expect(current).toMatchObject({ chatConnection: "reconnecting", chatError: "down" })),
    ]),
    effects.resolve("StartTimer", ({ then }) => then, { ms: RETRY_MAX_MS }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    model((current) => expect(current).toMatchObject({ chatConnection: "open", chatError: null })),
    message({ type: "SocketClosed", key: SELF, channel: 8, code: DROPPED_CLOSE }),
    effects.expect("StartTimer", { ms: RETRY_FIRST_MS }),
    effects.ignore("AbortDirectories")
  )
})

test("a route that opened takes the open socket's place once its own socket opened, and the chat never reconnects", () => {
  chatStory(
    given({}, ONLINE),
    ...selfReady(),
    message({ type: "RouteOpened" }),
    effects.expectExact([{ type: "OpenSocket", key: SELF, target: { node: SELF }, channel: 2 }]),
    model((current) => {
      expect(current.chatConnection).toBe("open")
      expect(current.links[SELF]).toMatchObject({ channel: 1, open: true, superseding: 2 })
    }),
    message({ type: "SocketOpened", key: SELF, channel: 2, features: [], models: null }),
    effects.expect("CloseSocket", { key: SELF, channel: 1 }),
    effects.ignore("AbortDirectories", "SetServerFeatures"),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    effects.expectExact([expect.objectContaining({ type: "Load", key: SELF, channel: 2, sessionId: SESSION })]),
    model((current) => {
      expect(current.chatConnection).toBe("open")
      expect(current.links[SELF]).toMatchObject({ channel: 2, open: true, superseding: null })
    }),
    message({ type: "SocketClosed", key: SELF, channel: 1, code: DROPPED_CLOSE }),
    effects.none(),
    model((current) => expect(current.chatConnection).toBe("open"))
  )
})

test("a socket that failed to take the open one's place leaves it carrying the chat", () => {
  chatStory(
    given({}, ONLINE),
    ...selfReady(),
    message({ type: "RouteOpened" }),
    effects.ignore("OpenSocket"),
    message({ type: "SocketFailed", key: SELF, channel: 2, error: { message: "down" } }),
    effects.none(),
    model((current) => {
      expect(current).toMatchObject({ chatConnection: "open", chatError: null })
      expect(current.links[SELF]).toMatchObject({ channel: 1, open: true, superseding: null })
    })
  )
})

test("a socket the open one dropped before it could take its place takes it once it opened", () => {
  chatStory(
    given({}, ONLINE),
    ...selfReady(),
    message({ type: "RouteOpened" }),
    effects.ignore("OpenSocket"),
    message({ type: "SocketClosed", key: SELF, channel: 1, code: DROPPED_CLOSE }),
    effects.expect("StartTimer", { id: `retry:${SELF}` }),
    effects.ignore("AbortDirectories"),
    message({ type: "SocketOpened", key: SELF, channel: 2, features: [], models: null }),
    effects.expect("CancelTimer", { id: `retry:${SELF}` }),
    effects.ignore("SetServerFeatures"),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    effects.expectExact([expect.objectContaining({ type: "Load", key: SELF, channel: 2, sessionId: SESSION })]),
    model((current) => {
      expect(current.chatConnection).toBe("open")
      expect(current.links[SELF]).toMatchObject({ channel: 2, open: true, retrying: false })
    })
  )
})

test("a reconnect waits while the browser is signed out, then opens once it is not", () => {
  chatStory(
    given({}, ONLINE),
    world(ONLINE),
    opens(SELF),
    effects.ignore(),
    world({ connection: "signed-out" }),
    effects.expect("CloseSocket", { key: SELF, channel: 1 }),
    effects.ignore("AbortDirectories"),
    model((current) => expect(current.chatConnection).toBe("idle")),
    world(ONLINE),
    effects.expectExact([{ type: "OpenSocket", key: SELF, target: { node: SELF }, channel: 2 }]),
    message({ type: "SocketClosed", key: SELF, channel: 2, code: DROPPED_CLOSE }),
    effects.ignore("AbortDirectories"),
    world({ connection: "signed-out" }),
    effects.expect("CancelTimer", { id: `retry:${SELF}` }),
    effects.expectExact([{ type: "StartTimer", id: `retry:${SELF}`, ms: RETRY_FIRST_MS, then: { type: "RetryElapsed", key: SELF } }])
  )
})

test("a retry that comes due while signed out waits again", () => {
  chatStory(
    given({}, ONLINE),
    ...selfReady(),
    message({ type: "SocketClosed", key: SELF, channel: 1, code: DROPPED_CLOSE }),
    effects.ignore("AbortDirectories"),
    world({ connection: "signed-out" }),
    effects.resolve("StartTimer", ({ then }) => then, { ms: RETRY_FIRST_MS }),
    effects.expectExact([{ type: "StartTimer", id: `retry:${SELF}`, ms: 2 * RETRY_FIRST_MS, then: { type: "RetryElapsed", key: SELF } }]),
    world(ONLINE),
    effects.none()
  )
})

test.each([
  [LINK_REFUSED_CLOSE, "refused" as const],
  [LINK_VERSION_CLOSE, "version" as const],
])("a linked socket closed with %d says why and stays closed until its session is opened again", (code, end) => {
  chatStory(
    given({}, LINKED_LISTING),
    ...linkedReady(),
    message({ type: "SocketClosed", key: LINKED_KEY, channel: 1, code }),
    effects.expectExact([{ type: "AbortDirectories", key: LINKED_KEY }]),
    model((current) => {
      expect(current.nodeChats[LINKED_KEY]).toMatchObject({ connection: "idle", ended: end })
      expect(linkEndedText(current, LINKED, INSTANCE)).toBe(LINK_END_TEXT[end])
      expect(linkEndedText(current, SELF)).toBeNull()
    }),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null, node: LINKED }, placement: "retarget" }),
    effects.expect("ShowSession"),
    opens(LINKED_KEY),
    effects.expect("AskDirectory", { sessionId: SESSION }),
    model((current) => expect(current.nodeChats[LINKED_KEY]).toMatchObject({ connection: "open", ended: null }))
  )
})

test("a linked node's lost link reconnects with backoff and loads its session again", () => {
  chatStory(
    given({}, LINKED_LISTING),
    ...linkedReady(),
    message({ type: "SocketClosed", key: LINKED_KEY, channel: 1, code: LINK_LOST_CLOSE }),
    effects.ignore("AbortDirectories"),
    model((current) => expect(current.nodeChats[LINKED_KEY]).toMatchObject({ connection: "reconnecting", ended: null })),
    effects.resolve("StartTimer", ({ then }) => then, { ms: RETRY_FIRST_MS }),
    opens(LINKED_KEY),
    model((current) => expect(current.nodeChats[LINKED_KEY]?.connection).toBe("open")),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    effects.expectExact([expect.objectContaining({ type: "Load", key: LINKED_KEY, channel: 2, sessionId: SESSION })])
  )
})

test("a session on a linked node loads over that node's socket, and its asks answer there", () => {
  const linkedAsk = `${LINKED_KEY}:${ASKED}`
  chatStory(
    given({}, LINKED_LISTING),
    ...linkedReady(),
    message({ type: "AskArrived", key: LINKED_KEY, channel: 1, sessionId: SESSION, ask: permission() }),
    message({ type: "FlushDue" }),
    model((current) => expect(current.sessions[SESSION]!.asks.map((ask) => ask.requestId)).toEqual([linkedAsk])),
    message({ type: "AnsweredAsk", requestId: linkedAsk, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: linkedAsk, answer: ALLOWED }),
    effects.ignore("ScheduleFlush"),
    model((current) => {
      expect(current.chatConnection).toBe("idle")
      expect(current.nodeChats[LINKED_KEY]?.connection).toBe("open")
      expect(Object.keys(current.links)).toEqual([LINKED_KEY])
    })
  )
})

test("two TUI instances keep separate sockets, questions, and reconnects", () => {
  chatStory(
    given({}, TWO_TUIS),
    ...linkedReady(SESSION, INSTANCE),
    ...linkedReady(SECOND_SESSION, SECOND_INSTANCE),
    model((current) => {
      expect(current.links[LINKED_KEY]?.channel).toBe(1)
      expect(current.links[SECOND_KEY]?.channel).toBe(2)
    }),
    message({ type: "AskArrived", key: LINKED_KEY, channel: 1, sessionId: SESSION, ask: permission() }),
    message({ type: "AskArrived", key: SECOND_KEY, channel: 2, sessionId: SECOND_SESSION, ask: permission() }),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    model((current) => {
      expect(current.sessions[SESSION]!.asks.map((ask) => ask.requestId)).toEqual([`${LINKED_KEY}:ask-1`])
      expect(current.sessions[SECOND_SESSION]!.asks.map((ask) => ask.requestId)).toEqual([`${SECOND_KEY}:ask-1`])
    }),
    message({ type: "AnsweredAsk", requestId: `${LINKED_KEY}:ask-1`, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: `${LINKED_KEY}:ask-1`, answer: ALLOWED }),
    effects.ignore("ScheduleFlush"),
    message({ type: "SocketClosed", key: LINKED_KEY, channel: 1, code: LINK_LOST_CLOSE }),
    effects.expectExact([
      { type: "AbortDirectories", key: LINKED_KEY },
      { type: "StartTimer", id: `retry:${LINKED_KEY}`, ms: RETRY_FIRST_MS, then: { type: "RetryElapsed", key: LINKED_KEY } },
    ]),
    model((current) => {
      expect(current.nodeChats[SECOND_KEY]?.connection).toBe("open")
      expect(current.pendingAsks[`${SECOND_KEY}:ask-1`]).toBeDefined()
    }),
    message({ type: "RetryElapsed", key: LINKED_KEY }),
    opens(LINKED_KEY),
    effects.expect("AskDirectory", { target: { node: LINKED, instance: INSTANCE }, sessionId: SESSION }),
    effects.none()
  )
})

test("an instance that leaves the listing has its socket closed, its questions cancelled, and no reconnect", () => {
  chatStory(
    given({}, TWO_TUIS),
    ...linkedReady(SESSION, INSTANCE),
    message({ type: "AskArrived", key: LINKED_KEY, channel: 1, sessionId: SESSION, ask: permission() }),
    effects.ignore("ScheduleFlush"),
    world({ nodeListing: listing(linkedNode([instanceRow(SECOND_INSTANCE, { process_kind: "tui", pid: 2 })])) }),
    effects.expectExact([
      { type: "CloseSocket", key: LINKED_KEY, channel: 1 },
      { type: "AbortDirectories", key: LINKED_KEY },
      { type: "AnswerAsk", requestId: `${LINKED_KEY}:ask-1`, answer: CANCELLED },
      { type: "ScheduleFlush" },
    ]),
    model((current) => {
      expect(current.nodeChats[LINKED_KEY]?.connection).toBe("idle")
      expect(current.links[LINKED_KEY]).toMatchObject({ channel: null, retrying: false })
      expect(current.sessions[SESSION]?.readiness).toBe("ready")
    }),
    message({ type: "SocketClosed", key: LINKED_KEY, channel: 1, code: DROPPED_CLOSE }),
    effects.none()
  )
})

test("an instance that comes back opens its socket again and loads its sessions", () => {
  chatStory(
    given({}, TWO_TUIS),
    ...linkedReady(SESSION, INSTANCE),
    world({ nodeListing: listing(linkedNode([], { online: false })) }),
    effects.expect("CloseSocket", { key: LINKED_KEY }),
    effects.ignore("AbortDirectories"),
    world({ nodeListing: TWO_TUIS.nodeListing }),
    opens(LINKED_KEY),
    model((current) => expect(current.sessions[SESSION]?.readiness).toBe("loading")),
    effects.resolve("AskDirectory", ({ restoration }) => ({ type: "DirectoryAnswered", restoration, cwd: null })),
    effects.expect("Load", { key: LINKED_KEY, channel: 2, sessionId: SESSION, cwd: DIR }),
    effects.ignore("RefreshProjects")
  )
})

test("a revoked node's socket closes", () => {
  chatStory(
    given({}, LINKED_LISTING),
    ...linkedReady(),
    world({ nodeListing: listing(linkedNode(undefined, { revoked_at: 1 })) }),
    effects.expect("CloseSocket", { key: LINKED_KEY, channel: 1 }),
    effects.ignore("AbortDirectories")
  )
})

const LINK_OFF = { nodeListing: listing(linkedNode(undefined, { online: false })) }
const CLOSED_OFF = message({ type: "SocketClosed", key: LINKED_KEY, channel: 1, code: LINK_DISABLED_CLOSE })
const LINK_OFF_ORDERS = {
  "closed before the listing": [
    CLOSED_OFF,
    effects.expectExact([{ type: "AbortDirectories", key: LINKED_KEY }]),
    model((current) => expect(current.nodeChats[LINKED_KEY]?.connection).toBe("idle")),
    world({ statuses: {} }),
    effects.none(),
    world(LINK_OFF),
    effects.none(),
  ],
  "listed before the close": [
    world(LINK_OFF),
    effects.expectExact([
      { type: "CloseSocket", key: LINKED_KEY, channel: 1 },
      { type: "AbortDirectories", key: LINKED_KEY },
    ]),
    CLOSED_OFF,
    effects.none(),
  ],
}
type LinkOffOrder = keyof typeof LINK_OFF_ORDERS

function linkTurnedOff(order: LinkOffOrder): ChatModel {
  return chatStory(given({}, LINKED_LISTING), ...linkedReady(), ...LINK_OFF_ORDERS[order])
}

test.each(Object.keys(LINK_OFF_ORDERS) as LinkOffOrder[])("a node that turns its link off, %s, leaves its socket closed with no reconnect waiting", (order) => {
  const ended = linkTurnedOff(order)
  expect(ended.links[LINKED_KEY]).toEqual({
    target: { node: LINKED, instance: INSTANCE },
    channel: null,
    open: false,
    superseding: null,
    retryMs: RETRY_FIRST_MS,
    retrying: false,
    off: null,
  })
  expect(ended.nodeChats[LINKED_KEY]).toMatchObject({ connection: "idle", ended: null })
})

test("a node that turns its link off ends the same whichever the page hears first", () => {
  expect(linkTurnedOff("closed before the listing")).toEqual(linkTurnedOff("listed before the close"))
})

test("a node that turned its link off connects again once the hub lists it anew", () => {
  chatStory(
    given({}, LINKED_LISTING),
    ...linkedReady(),
    CLOSED_OFF,
    effects.ignore("AbortDirectories"),
    world(LINKED_LISTING),
    effects.none(),
    world({ nodeListing: listing(linkedNode()) }),
    effects.expectExact([{ type: "OpenSocket", key: LINKED_KEY, target: { node: LINKED, instance: INSTANCE }, channel: 2 }]),
    model((current) => expect(current.links[LINKED_KEY]?.off).toBeNull())
  )
})

test("a request on a linked node with nothing shown opens a socket only while it runs", () => {
  chatStory(
    given({}, LINKED_LISTING),
    message({ type: "TookLease", lease: "lease-1", target: { node: LINKED, instance: INSTANCE } }),
    effects.expectExact([{ type: "OpenSocket", key: LINKED_KEY, target: { node: LINKED, instance: INSTANCE }, channel: 1 }]),
    message({ type: "SocketOpened", key: LINKED_KEY, channel: 1, features: [], models: MODELS }),
    effects.expectExact([{ type: "LeaseReady", lease: "lease-1", channel: 1 }]),
    model((current) => expect(current.nodeChats[LINKED_KEY]).toMatchObject({ connection: "open", models: MODELS })),
    message({ type: "TookLease", lease: "lease-2", target: { node: LINKED, instance: INSTANCE } }),
    effects.expectExact([{ type: "LeaseReady", lease: "lease-2", channel: 1 }]),
    message({ type: "ReleasedLease", lease: "lease-1" }),
    effects.none(),
    message({ type: "ReleasedLease", lease: "lease-2" }),
    effects.expectExact([
      { type: "CloseSocket", key: LINKED_KEY, channel: 1 },
      { type: "AbortDirectories", key: LINKED_KEY },
    ])
  )
})

test("a request whose socket cannot open fails, and nothing waits to reconnect once it lets go", () => {
  chatStory(
    given({}, LINKED_LISTING),
    message({ type: "TookLease", lease: "lease-1", target: { node: LINKED, instance: INSTANCE } }),
    effects.resolve("OpenSocket", ({ channel }) => ({ type: "SocketFailed", key: LINKED_KEY, channel, error: { message: "no ticket" } })),
    effects.expect("LeaseFailed", { lease: "lease-1", error: { message: "no ticket" } }),
    effects.expect("StartTimer", { id: `retry:${LINKED_KEY}` }),
    message({ type: "ReleasedLease", lease: "lease-1" }),
    effects.expectExact([{ type: "CancelTimer", id: `retry:${LINKED_KEY}` }]),
    model((current) => expect(current.nodeChats[LINKED_KEY]?.connection).toBe("idle"))
  )
})

test("a socket that opens after nothing needs it any more is closed", () => {
  chatStory(
    given({}, LINKED_LISTING),
    message({ type: "TookLease", lease: "lease-1", target: { node: LINKED, instance: INSTANCE } }),
    effects.expect("OpenSocket", { channel: 1 }),
    message({ type: "ReleasedLease", lease: "lease-1" }),
    effects.expect("CloseSocket", { key: LINKED_KEY, channel: 1 }),
    effects.ignore("AbortDirectories"),
    message({ type: "SocketOpened", key: LINKED_KEY, channel: 1, features: [], models: null }),
    effects.expectExact([{ type: "CloseSocket", key: LINKED_KEY, channel: 1 }])
  )
})

test.each([
  ["a TUI that serves no saved session", [instanceRow(INSTANCE, { process_kind: "tui" })], SESSION_NOT_SERVED],
  ["two instances that both admit it", [instanceRow(INSTANCE), instanceRow(SECOND_INSTANCE)], "More than one instance admits this request. Select an instance"],
])("a session routed to %s fails without opening a socket", (_, instances, failure) => {
  chatStory(
    given({}, { nodeListing: listing(linkedNode(instances)) }),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null, node: LINKED }, placement: "retarget" }),
    effects.expectExact([{ type: "ShowSession", sessionId: SESSION, placement: "retarget" }]),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ readiness: "failed", failure }))
  )
})

test("a new session no instance admits explains each candidate without opening a socket", () => {
  const off = instanceRow(INSTANCE, { policy: { ...instanceRow(INSTANCE).policy, allow_new_sessions: false } })
  chatStory(
    given({}, { nodeListing: listing(linkedNode([off, { ...off, instance: SECOND_INSTANCE, process_kind: "tui", pid: 2 }])) }),
    message({ type: "StartedNewSession", request: "new-1", cwd: DIR, node: LINKED, placement: "tab" }),
    effects.expectExact([{ type: "Done", request: "new-1" }]),
    model((current) => expect(current.chatError).toBe(`Headless node (PID 1): ${NEW_SESSIONS_OFF}; TUI (PID 2): ${NEW_SESSIONS_OFF}`))
  )
})

test("the server's own socket stays open past its last session until the browser signs out", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "ReleasedSession", request: "release-1", sessionId: SESSION }),
    effects.resolve("CloseSession", ({ request }) => ({ type: "CloseAnswered", request, sessionId: SESSION })),
    effects.expectExact([
      { type: "CloseChat", sessionId: SESSION },
      { type: "Done", request: "release-1" },
    ]),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    world({ connection: "signed-out" }),
    effects.expectExact([
      { type: "CloseSocket", key: SELF, channel: 1 },
      { type: "AbortDirectories", key: SELF },
    ])
  )
})
