import { expect, test } from "bun:test"

import { LINK_DISABLED_CLOSE, LINK_END_TEXT, LINK_LOST_CLOSE, LINK_REFUSED_CLOSE, LINK_REMOVED_CLOSE, LINK_VERSION_CLOSE } from "@/lib/link-end"
import { SESSION_REFUSED, linkEndedText } from "@/chat/machine/selectors"
import { SESSION_IN_USE } from "@/chat/machine/loads"
import { sessionOn, targetKey } from "@/nodes/routing"
import { RETRY_FIRST_MS, RETRY_MAX_MS, type ChatModel } from "@/chat/machine/model"
import { KEPT_WARM } from "@/chat/machine/sockets"
import {
  type ChatStep,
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
  loads,
  message,
  model,
  NEXT_TENURE,
  opens,
  permission,
  SECOND_INSTANCE,
  SECOND_KEY,
  SECOND_SESSION,
  SELF,
  selfReady,
  SESSION,
  shownSession,
  staysPut,
  world,
} from "@/chat/machine/fixtures"

const ONLINE = { connection: "online" as const }
const LINKED_LISTING = { nodeListing: listing(linkedNode()) }
const TWO_TUIS = {
  nodeListing: listing(linkedNode([instanceRow(INSTANCE, { process_kind: "tui" }), instanceRow(SECOND_INSTANCE, { process_kind: "tui", pid: 2 })])),
  statuses: { [SESSION]: heldBy(SESSION, LINKED, INSTANCE), [SECOND_SESSION]: heldBy(SECOND_SESSION, LINKED, SECOND_INSTANCE) },
  shown: [SESSION, SECOND_SESSION],
}
/** A node whose one instance relays the sessions of its TUIs. */
const NODE_TUI = { ...LINKED_LISTING, statuses: { [SESSION]: heldBy(SESSION, LINKED, INSTANCE) }, shown: [SESSION] }
const MODELS = { models: [], favorites: [] } as never
const NODE_TARGET = { node: LINKED }
const START = "new-1"
const NEW_SESSION = "s-new"
const FIRST_PROMPT = "p1"
const FIRST_MESSAGE = "m-p1"
const FIRST_TEXT = "Fix the build."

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

const shownAsks = (current: ChatModel) => current.sessions[SESSION]!.asks.map((ask) => ask.requestId)

/** Opens `SESSION` with a question asked over channel 1, then moves its
 * socket to channel 2, which takes over and loads the session again. */
function movedWithAQuestion() {
  return [
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    message({ type: "RouteOpened" }),
    effects.ignore("OpenSocket"),
    message({ type: "SocketOpened", key: SELF, channel: 2, features: [], models: null }),
    message({ type: "FlushDue" }),
    effects.expect("CloseSocket", { key: SELF, channel: 1 }),
    effects.expect("AnswerAsk", { requestId: ASKED, answer: CANCELLED }),
    effects.ignore("AbortDirectories", "SetServerFeatures", "ScheduleFlush"),
    model((current) => expect(shownAsks(current)).toEqual([ASKED])),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
  ]
}

test.each([
  ["under the id it had", ASKED],
  ["under a new id", "ask-2"],
])("a socket that takes the open one's place keeps the question the session shows until its load asks it again %s", (_, again) => {
  chatStory(
    given({}, ONLINE),
    ...movedWithAQuestion(),
    message({ type: "AskArrived", key: SELF, channel: 2, sessionId: SESSION, ask: permission(again) }),
    message({ type: "FlushDue" }),
    model((current) => expect(shownAsks(current)).toEqual([ASKED])),
    loads(SESSION),
    message({ type: "FlushDue" }),
    effects.ignore(...LOAD_SIDE_EFFECTS, "Held", "ScheduleFlush"),
    model((current) => {
      expect(shownAsks(current)).toEqual([again])
      expect(Object.keys(current.pendingAsks)).toEqual([again])
    }),
    message({ type: "AnsweredAsk", requestId: again, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: again, answer: ALLOWED }),
    effects.ignore("ScheduleFlush")
  )
})

test("a question handed over takes no answer until the load over the new socket asks it again", () => {
  chatStory(
    given({}, ONLINE),
    ...movedWithAQuestion(),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.expectNo("AnswerAsk"),
    effects.expectNo("ScheduleFlush"),
    message({ type: "AskArrived", key: SELF, channel: 2, sessionId: SESSION, ask: permission() }),
    effects.ignore("Held"),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS, "ScheduleFlush"),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: ASKED, answer: ALLOWED }),
    effects.ignore("ScheduleFlush")
  )
})

test.each([
  ["drops before its load answered", [message({ type: "SocketClosed", key: SELF, channel: 2, code: DROPPED_CLOSE }), effects.ignore("AbortDirectories", "StartTimer", "Load")]],
  ["fails to load the session", [effects.resolve("Load", ({ restoration }) => ({ type: "LoadFailed", restoration, error: { message: "gone" } }), { sessionId: SESSION })]],
])("a question handed over to a socket that %s goes from the session", (_, steps) => {
  chatStory(
    given({}, ONLINE),
    ...movedWithAQuestion(),
    ...steps,
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    model((current) => {
      expect(shownAsks(current)).toEqual([])
      expect(current.pendingAsks).toEqual({})
    })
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
  [LINK_REMOVED_CLOSE, "removed" as const],
])("a linked socket closed with %d says why and stays closed until its session is opened again", (code, end) => {
  chatStory(
    given({}, LINKED_LISTING),
    ...linkedReady(),
    message({ type: "SocketClosed", key: LINKED_KEY, channel: 1, code }),
    effects.expectExact([{ type: "AbortDirectories", key: LINKED_KEY }]),
    model((current) => {
      expect(current.nodeChats[LINKED_KEY]).toMatchObject({ connection: "idle", ended: end })
      expect(linkEndedText(current, sessionOn(LINKED, SESSION))).toBe(end === "refused" ? SESSION_REFUSED : LINK_END_TEXT[end])
      expect(linkEndedText(current, { node: SELF })).toBeNull()
    }),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null, node: LINKED }, placement: "retarget" }),
    effects.expect("ShowSession"),
    opens(LINKED_KEY),
    effects.expect("AskDirectory", { sessionId: SESSION }),
    model((current) => expect(current.nodeChats[LINKED_KEY]).toMatchObject({ connection: "open", ended: null }))
  )
})

test("a refused opening waits for a live holder and sends its waiting prompt once after loading", () => {
  const holder = heldBy(SESSION, LINKED, INSTANCE)
  chatStory(
    given({}, { ...LINKED_LISTING, statusLive: true }),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null, node: LINKED }, placement: "retarget" }),
    effects.expect("ShowSession"),
    message({ type: "SentPrompt", sessionId: SESSION, promptId: FIRST_PROMPT, messageId: FIRST_MESSAGE, text: FIRST_TEXT, content: [{ type: "text", text: FIRST_TEXT }], draft: { text: FIRST_TEXT, attachments: [] } }),
    effects.resolve("OpenSocket", ({ channel, key }) => ({ type: "SocketFailed", key, channel, code: LINK_REFUSED_CLOSE, error: { message: SESSION_REFUSED } })),
    model((current) => expect(linkEndedText(current, sessionOn(LINKED, SESSION))).toBe(SESSION_REFUSED)),
    world({ statuses: { [SESSION]: { ...holder, offline: true } } }),
    effects.none(),
    world({ statuses: { [SESSION]: holder } }),
    opens(LINKED_KEY),
    staysPut(SESSION),
    effects.expectNo("Send"),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    effects.expect("Send", { key: LINKED_KEY, channel: 2, messageId: FIRST_MESSAGE }),
    world({ statuses: { [SESSION]: { ...holder, state: "working" } } }),
    effects.none()
  )
})

test.each(["before", "after"])("a holder announced %s the in-use reply gets one new socket per tenure", (when) => {
  const announced = world({ statuses: NODE_TUI.statuses })
  const refused = () => effects.resolve("Load", ({ restoration }) => ({ type: "LoadFailed", restoration, error: { code: SESSION_IN_USE, message: "in use" } }))
  chatStory(
    given({}, { ...LINKED_LISTING, statusLive: true }),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null, node: LINKED }, placement: "retarget" }),
    effects.expect("ShowSession"),
    opens(LINKED_KEY),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    ...(when === "before" ? [announced, refused()] : [refused(), effects.resolve("FetchHolder", ({ restoration }) => ({ type: "HolderFound", restoration, holder: null })), announced]),
    effects.expect("CloseSocket", { key: LINKED_KEY, channel: 1 }),
    effects.ignore("AbortDirectories"),
    opens(LINKED_KEY),
    staysPut(SESSION),
    refused(),
    effects.expect("CloseSocket", { key: LINKED_KEY, channel: 2 }),
    effects.ignore("AbortDirectories", "RefreshProjects"),
    world({ statuses: { [SESSION]: { ...heldBy(SESSION, LINKED, INSTANCE), state: "working" } } }),
    effects.none(),
    world({ statuses: { [SESSION]: heldBy(SESSION, LINKED, INSTANCE, NEXT_TENURE) } }),
    effects.expect("OpenSocket", { key: LINKED_KEY, channel: 3 })
  )
})

test("reopening a held linked session keeps its new socket until the load answers", () => {
  const open = message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null, node: LINKED }, placement: "retarget" })
  chatStory(
    given({}, { ...NODE_TUI, statusLive: true }),
    open,
    opens(LINKED_KEY),
    staysPut(SESSION),
    effects.resolve("Load", ({ restoration }) => ({ type: "LoadFailed", restoration, error: { code: SESSION_IN_USE, message: "in use" } })),
    effects.ignore("ShowSession", "RefreshProjects", "CloseSocket", "AbortDirectories"),
    open,
    effects.expect("ShowSession"),
    opens(LINKED_KEY),
    staysPut(SESSION),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => expect(current.sessions[SESSION]?.readiness).toBe("ready"))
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

test("a session on a linked node loads over its own socket, and its asks answer there", () => {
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

test("two sessions on one node keep separate sockets, questions, and reconnects", () => {
  chatStory(
    given({}, TWO_TUIS),
    ...linkedReady(SESSION),
    ...linkedReady(SECOND_SESSION),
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
    effects.expect("AskDirectory", { target: sessionOn(LINKED, SESSION), sessionId: SESSION }),
    effects.none()
  )
})

test("a node that comes back opens its sessions' sockets again and loads them", () => {
  chatStory(
    given({}, TWO_TUIS),
    ...linkedReady(SESSION),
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

const RESTARTED_TUI = {
  nodeListing: listing(linkedNode([instanceRow(SECOND_INSTANCE, { process_kind: "tui", pid: 2 })])),
  statuses: { [SESSION]: heldBy(SESSION, LINKED, SECOND_INSTANCE) },
}

test("a session whose TUI restarted as another instance keeps its socket, which the node routes", () => {
  chatStory(
    given({}, TWO_TUIS),
    ...linkedReady(SESSION),
    world(RESTARTED_TUI),
    effects.none(),
    model((current) => expect(current.links[LINKED_KEY]).toMatchObject({ channel: 1, open: true }))
  )
})

test("a saved session on a linked node loads over its own socket", () => {
  chatStory(
    given({}, RESTARTED_TUI),
    message({ type: "OpenedSaved", session: { ...shownSession(SESSION, LINKED), readiness: "ready" } }),
    opens(LINKED_KEY),
    staysPut(SESSION),
    effects.expect("Load", { key: LINKED_KEY, sessionId: SESSION }),
    effects.ignore("RefreshProjects"),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ node: LINKED, readiness: "loading" }))
  )
})

test("a session whose TUI quit loads on the server, which serves it now", () => {
  chatStory(
    given({}, TWO_TUIS),
    ...linkedReady(SESSION),
    world({ ...ONLINE, nodeListing: RESTARTED_TUI.nodeListing, statuses: { [SESSION]: { ...heldBy(SESSION, SELF, INSTANCE), held_by: undefined, holder: "server" } } }),
    effects.expect("ShowSession", { sessionId: SESSION }),
    effects.expect("CloseSocket", { key: LINKED_KEY, channel: 1 }),
    effects.ignore("AbortDirectories"),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    staysPut(SESSION),
    effects.expect("Load", { key: SELF, sessionId: SESSION }),
    effects.ignore("RefreshProjects"),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ node: SELF, readiness: "loading" }))
  )
})

const OTHER_HUB = "hub"
/** A TUI of the server's own machine holds the session, which the page shows through it. */
const THIS_MACHINES_TUI = { ...ONLINE, ...NODE_TUI, hubNode: LINKED, statusLive: true }

test("a session a TUI of this machine let go of loads on the server, which hosts it now", () => {
  chatStory(
    given({}, THIS_MACHINES_TUI),
    ...linkedReady(SESSION),
    world({ statuses: {}, nodeListing: listing() }),
    effects.expect("ShowSession", { sessionId: SESSION }),
    effects.expect("CloseSocket", { key: LINKED_KEY, channel: 1 }),
    effects.ignore("AbortDirectories"),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    staysPut(SESSION),
    effects.expect("Load", { key: SELF, sessionId: SESSION }),
    effects.ignore("RefreshProjects"),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ node: SELF, readiness: "loading" }))
  )
})

test.each([
  ["a remote node's", { hubNode: OTHER_HUB }],
  ["a stream that dropped's", { statusLive: false }],
])("a session %s status no longer names stays on its node", (_, changed) => {
  chatStory(
    given({}, THIS_MACHINES_TUI),
    ...linkedReady(SESSION),
    world({ ...changed, statuses: {} }),
    effects.expectNo("CloseSocket"),
    effects.expectNo("Load"),
    effects.expect("OpenSocket", { key: SELF }),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ node: LINKED, readiness: "ready" }))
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
    target: sessionOn(LINKED, SESSION),
    channel: null,
    open: false,
    superseding: null,
    retryMs: RETRY_FIRST_MS,
    retrying: false,
    heldBy: null,
    off: null,
  })
  expect(ended.nodeChats[LINKED_KEY]).toMatchObject({ connection: "idle", ended: null })
})

test("a node that turns its link off ends the same whichever the page hears first", () => {
  expect(linkTurnedOff("closed before the listing")).toEqual(linkTurnedOff("listed before the close"))
})

const BLOCKED_LISTING = { nodeListing: listing(linkedNode(undefined, { spaces: { confirmed: null, blocked: "Update Caudra on this machine." } })) }
const CLOSED_REFUSED = message({ type: "SocketClosed", key: LINKED_KEY, channel: 1, code: LINK_REFUSED_CLOSE })
const REFUSED_ORDERS = {
  "closed before the listing": [CLOSED_REFUSED, effects.ignore("AbortDirectories"), world(BLOCKED_LISTING)],
  "listed before the close": [world(BLOCKED_LISTING), effects.none(), CLOSED_REFUSED, effects.ignore("AbortDirectories")],
}

test.each(Object.keys(REFUSED_ORDERS) as (keyof typeof REFUSED_ORDERS)[])("a chat on a machine that does not apply the spaces, %s, connects again on its own once the machine does", (order) => {
  chatStory(
    given({}, LINKED_LISTING),
    ...linkedReady(),
    ...REFUSED_ORDERS[order],
    model((current) => expect(current.nodeChats[LINKED_KEY]).toMatchObject({ connection: "idle", ended: null })),
    world({ statuses: {} }),
    effects.none(),
    world(LINKED_LISTING),
    opens(LINKED_KEY),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    effects.expectExact([expect.objectContaining({ type: "Load", key: LINKED_KEY, channel: 2, sessionId: SESSION })])
  )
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
    effects.expectExact([{ type: "OpenSocket", key: LINKED_KEY, target: sessionOn(LINKED, SESSION), channel: 2 }]),
    model((current) => expect(current.links[LINKED_KEY]?.off).toBeNull())
  )
})

test("a request on a linked node with nothing shown opens a socket only while it runs", () => {
  chatStory(
    given({}, LINKED_LISTING),
    message({ type: "TookLease", lease: "lease-1", target: NODE_TARGET }),
    effects.expectExact([{ type: "OpenSocket", key: LINKED, target: NODE_TARGET, channel: 1 }]),
    message({ type: "SocketOpened", key: LINKED, channel: 1, features: [], models: MODELS }),
    effects.expectExact([{ type: "LeaseReady", lease: "lease-1", channel: 1 }]),
    model((current) => expect(current.nodeChats[LINKED]).toMatchObject({ connection: "open", models: MODELS })),
    message({ type: "TookLease", lease: "lease-2", target: NODE_TARGET }),
    effects.expectExact([{ type: "LeaseReady", lease: "lease-2", channel: 1 }]),
    message({ type: "ReleasedLease", lease: "lease-1" }),
    effects.none(),
    message({ type: "ReleasedLease", lease: "lease-2" }),
    effects.expectExact([
      { type: "CloseSocket", key: LINKED, channel: 1 },
      { type: "AbortDirectories", key: LINKED },
    ])
  )
})

test("a request whose socket cannot open fails, and nothing waits to reconnect once it lets go", () => {
  chatStory(
    given({}, LINKED_LISTING),
    message({ type: "TookLease", lease: "lease-1", target: NODE_TARGET }),
    effects.resolve("OpenSocket", ({ channel }) => ({ type: "SocketFailed", key: LINKED, channel, error: { message: "no ticket" } })),
    effects.expect("LeaseFailed", { lease: "lease-1", error: { message: "no ticket" } }),
    effects.expect("StartTimer", { id: `retry:${LINKED}` }),
    message({ type: "ReleasedLease", lease: "lease-1" }),
    effects.expectExact([{ type: "CancelTimer", id: `retry:${LINKED}` }]),
    model((current) => expect(current.nodeChats[LINKED]?.connection).toBe("idle"))
  )
})

test("a socket that opens after nothing needs it any more is closed", () => {
  chatStory(
    given({}, LINKED_LISTING),
    message({ type: "TookLease", lease: "lease-1", target: NODE_TARGET }),
    effects.expect("OpenSocket", { channel: 1 }),
    message({ type: "ReleasedLease", lease: "lease-1" }),
    effects.expect("CloseSocket", { key: LINKED, channel: 1 }),
    effects.ignore("AbortDirectories"),
    message({ type: "SocketOpened", key: LINKED, channel: 1, features: [], models: null }),
    effects.expectExact([{ type: "CloseSocket", key: LINKED, channel: 1 }])
  )
})

test("a new session on a linked node goes over the node's own socket, which picks the process", () => {
  chatStory(
    given({}, TWO_TUIS),
    message({ type: "StartedNewSession", request: "new-1", cwd: DIR, node: LINKED, placement: "tab" }),
    effects.expectExact([{ type: "OpenSocket", key: LINKED, target: NODE_TARGET, channel: 1 }]),
    model((current) => expect(current.starts["new-1"]).toMatchObject({ key: LINKED, target: NODE_TARGET, node: LINKED }))
  )
})

test("a new session on a linked node moves from the node's socket to its own, which loads it and sends its first prompt", () => {
  const newKey = targetKey(sessionOn(LINKED, NEW_SESSION))
  chatStory(
    given({}, TWO_TUIS),
    message({ type: "StartedNewSession", request: START, cwd: DIR, node: LINKED, placement: "tab" }),
    opens(LINKED),
    effects.resolve("NewSession", () => ({ type: "NewSessionAnswered", request: START, sessionId: NEW_SESSION, configOptions: [], meta: undefined }), { key: LINKED }),
    effects.expect("Done", { request: START, session: NEW_SESSION }),
    effects.expect("CloseSocket", { key: LINKED, channel: 1 }),
    effects.ignore("ReceiveSessionMeta", "ShowSession", "RefreshProjects", "AbortDirectories"),
    message({ type: "SentPrompt", sessionId: NEW_SESSION, promptId: FIRST_PROMPT, messageId: FIRST_MESSAGE, text: FIRST_TEXT, content: [{ type: "text", text: FIRST_TEXT }] }),
    effects.expectNo("Send"),
    opens(newKey),
    staysPut(NEW_SESSION),
    loads(NEW_SESSION),
    effects.expect("Send", { key: newKey, channel: 2, sessionId: NEW_SESSION, messageId: FIRST_MESSAGE }),
    effects.ignore(),
    model((current) => expect(Object.keys(current.links).filter((key) => current.links[key]!.channel !== null)).toEqual([newKey]))
  )
})

const HIDDEN = { ...TWO_TUIS, shown: [] }
const OTHERS = Array.from({ length: KEPT_WARM }, (_, index) => `s-other-${index}`)

/** Shows as many other linked sessions as the page keeps warm, so the ones shown before them are not. */
function showOthers(): ChatStep[] {
  return OTHERS.flatMap((sessionId) => linkedReady(sessionId))
}

test("a ready linked session no chat shows keeps its socket while it was shown lately, so showing it again loads nothing", () => {
  chatStory(
    given({}, HIDDEN),
    ...linkedReady(SESSION),
    ...linkedReady(SECOND_SESSION),
    effects.expectNo("CloseSocket"),
    world({ shown: [SESSION] }),
    effects.expectNo("OpenSocket"),
    effects.expectNo("Load")
  )
})

test("a ready linked session no chat shows lets its socket go once others were shown since, and opens it again once a chat shows it", () => {
  chatStory(
    given({}, HIDDEN),
    ...linkedReady(SESSION),
    ...linkedReady(SECOND_SESSION),
    ...showOthers(),
    effects.expect("CloseSocket", { key: LINKED_KEY, channel: 1 }),
    effects.expect("CloseSocket", { key: SECOND_KEY, channel: 2 }),
    effects.ignore("AbortDirectories"),
    model((current) => expect(current.sessions[SESSION]?.readiness).toBe("ready")),
    world({ shown: [SESSION] }),
    opens(LINKED_KEY),
    effects.expectNo("CloseSocket"),
    staysPut(SESSION),
    effects.expect("Load", { key: LINKED_KEY, channel: 6, sessionId: SESSION }),
    effects.ignore("RefreshProjects")
  )
})

test.each([
  ["works", "working" as const],
  ["waits on a permission", { blocked: "permission" as const }],
])("a linked session no chat shows opens its socket again while the hub says another client's turn %s there", (_, state) => {
  chatStory(
    given({}, HIDDEN),
    ...linkedReady(SESSION),
    ...linkedReady(SECOND_SESSION),
    ...showOthers(),
    effects.expect("CloseSocket", { key: LINKED_KEY, channel: 1 }),
    effects.expect("CloseSocket", { key: SECOND_KEY, channel: 2 }),
    effects.ignore("AbortDirectories"),
    world({ statuses: { ...HIDDEN.statuses, [SESSION]: { ...heldBy(SESSION, LINKED, INSTANCE), state } } }),
    opens(LINKED_KEY),
    staysPut(SESSION),
    effects.expect("Load", { key: LINKED_KEY, channel: 6, sessionId: SESSION }),
    effects.ignore("RefreshProjects")
  )
})

test("a linked session the route left lets its socket go once others were shown since, and opens it again once the route names it", () => {
  chatStory(
    given({}, HIDDEN),
    ...linkedReady(SESSION),
    message({ type: "Resumed", sessionId: null }),
    effects.expectNo("CloseSocket"),
    ...showOthers(),
    effects.expect("CloseSocket", { key: LINKED_KEY, channel: 1 }),
    effects.ignore("AbortDirectories"),
    message({ type: "Resumed", sessionId: SESSION, node: LINKED }),
    effects.expect("ShowSession", { sessionId: SESSION, placement: "follow" }),
    opens(LINKED_KEY),
    staysPut(SESSION),
    effects.expect("Load", { key: LINKED_KEY, channel: 5, sessionId: SESSION }),
    effects.expect("CloseSocket", { key: targetKey(sessionOn(LINKED, OTHERS[0]!)), channel: 2 }),
    effects.ignore("AbortDirectories"),
    effects.ignore("RefreshProjects")
  )
})

test("a linked session no chat shows keeps its socket while a question waits on the person, and lets it go once answered", () => {
  const linkedAsk = `${LINKED_KEY}:${ASKED}`
  chatStory(
    given({}, HIDDEN),
    ...linkedReady(SESSION),
    message({ type: "AskArrived", key: LINKED_KEY, channel: 1, sessionId: SESSION, ask: permission() }),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    ...linkedReady(SECOND_SESSION),
    ...showOthers(),
    effects.expect("CloseSocket", { key: SECOND_KEY, channel: 2 }),
    effects.expectNo("CloseSocket"),
    message({ type: "AnsweredAsk", requestId: linkedAsk, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: linkedAsk }),
    message({ type: "FlushDue" }),
    effects.expect("CloseSocket", { key: LINKED_KEY, channel: 1 }),
    effects.ignore()
  )
})

test("a socket the node closed for a move between its TUIs connects at once when the status names the new tenure", () => {
  chatStory(
    given({}, NODE_TUI),
    ...linkedReady(SESSION),
    message({ type: "SocketClosed", key: LINKED_KEY, channel: 1, code: LINK_LOST_CLOSE }),
    effects.expectExact([
      { type: "AbortDirectories", key: LINKED_KEY },
      { type: "StartTimer", id: `retry:${LINKED_KEY}`, ms: RETRY_FIRST_MS, then: { type: "RetryElapsed", key: LINKED_KEY } },
    ]),
    world({ statuses: { [SESSION]: { ...heldBy(SESSION, LINKED, INSTANCE), state: "working" } } }),
    effects.none(),
    world({ statuses: { [SESSION]: heldBy(SESSION, LINKED, INSTANCE, NEXT_TENURE) } }),
    effects.expect("CancelTimer", { id: `retry:${LINKED_KEY}` }),
    opens(LINKED_KEY),
    staysPut(SESSION),
    effects.expect("Load", { key: LINKED_KEY, channel: 2, sessionId: SESSION }),
    effects.ignore("RefreshProjects")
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
