import { expect, test } from "bun:test"

import { answeredText } from "@/acp/controls"
import { UNSHOWN_TEXT } from "@/chat/reducer"
import type { Readiness } from "@/chat/types"
import {
  DIRECTORY_ASKS_AT_ONCE,
  openFailure,
  SESSION_IN_USE,
  TRY_AGAIN,
  TRY_AGAIN_ATTEMPTS,
  tryAgainDelay,
} from "@/chat/machine/loads"
import { RETRY_FIRST_MS } from "@/chat/machine/model"
import {
  chatStory,
  DIR,
  DROPPED_CLOSE,
  effects,
  given,
  heldBy,
  INSTANCE,
  LINKED,
  LINKED_KEY,
  linkedNode,
  listing,
  LOAD_SIDE_EFFECTS,
  loads,
  message,
  model,
  opens,
  SECOND_SESSION,
  SELF,
  selfReady,
  SESSION,
  staysPut,
  world,
  type ChatStep,
} from "@/chat/machine/fixtures"

const BUSY = "busy replaying another load"
const MOVED = "/proj-moved"
const WORKTREE = "/proj/.worktrees/feature"
const HOLDER_PID = 42

/** Opens `SESSION` on the server's own node up to its load, unanswered. */
function loading(): ChatStep[] {
  return [
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null } }),
    effects.expect("WriteRoute", { sessionId: SESSION }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
  ]
}

function loadFails(code: number, text: string = BUSY): ChatStep {
  return effects.resolve("Load", ({ restoration }) => ({ type: "LoadFailed", restoration, error: { code, message: text } }), { sessionId: SESSION })
}

function readiness(expected: Readiness, sessionId: string = SESSION): ChatStep {
  return model((current) => expect(current.sessions[sessionId]?.readiness).toBe(expected))
}

test("what arrives while a session loads shows after its replay, in order", () => {
  const final = chatStory(
    given(),
    ...loading(),
    message({ type: "Unshown", key: SELF, channel: 1, sessionId: SESSION }),
    message({ type: "PermissionResolved", key: SELF, channel: 1, resolved: { sessionId: SESSION, requestId: "r", by: null } }),
    effects.expect("Held", { sessionId: SESSION, count: 1 }),
    effects.expect("Held", { sessionId: SESSION, count: 2 }),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    readiness("ready")
  )

  const texts = final.sessions[SESSION]!.items.flatMap((item) => ("text" in item ? [item.text] : []))
  expect(texts).toEqual([UNSHOWN_TEXT, answeredText(null, "permission")])
  expect(final.held).toEqual({})
})

test("a load the server cannot take yet backs off, doubling, then gives up", () => {
  const retries: ChatStep[] = []
  for (let attempt = 1; attempt < TRY_AGAIN_ATTEMPTS; attempt++) {
    retries.push(
      loadFails(TRY_AGAIN),
      model((current) => expect(current.sessions[SESSION]!.catchingUp).toBe(true)),
      effects.resolve("StartTimer", ({ then }) => then, { ms: tryAgainDelay(attempt) })
    )
  }
  chatStory(
    given(),
    ...loading(),
    ...retries,
    loadFails(TRY_AGAIN),
    effects.none(),
    model((current) =>
      expect(current.sessions[SESSION]).toMatchObject({ readiness: "failed", failure: openFailure(DIR, BUSY), catchingUp: false })
    )
  )
})

test("a socket that drops while a load backs off cancels its wait", () => {
  chatStory(
    given(),
    ...loading(),
    loadFails(TRY_AGAIN),
    effects.expect("StartTimer", { ms: tryAgainDelay(1) }),
    message({ type: "SocketClosed", key: SELF, channel: 1, code: DROPPED_CLOSE }),
    effects.expect("CancelTimer", { id: "backoff:2" }),
    effects.expect("StartTimer", { ms: RETRY_FIRST_MS }),
    effects.ignore("AbortDirectories"),
    model((current) => {
      expect(current.restorations).toEqual({})
      expect(current.sessions[SESSION]!.catchingUp).toBe(false)
    })
  )
})

test("a boundary during a load loads again, and the earlier load's answer changes nothing", () => {
  chatStory(
    given(),
    ...loading(),
    message({ type: "BoundaryCrossed", key: SELF, channel: 1, sessionId: SESSION, runId: 2 }),
    effects.expect("SeeRun", { sessionId: SESSION, runId: 2 }),
    effects.ignore("RefreshProjects"),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    readiness("loading"),
    model((current) => expect(Object.keys(current.restorations)).toHaveLength(1)),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    readiness("ready")
  )
})

test("a directory answer for a load whose socket dropped changes nothing", () => {
  chatStory(
    given(),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null } }),
    effects.ignore("WriteRoute"),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    message({ type: "SocketClosed", key: SELF, channel: 1, code: DROPPED_CLOSE }),
    effects.ignore("StartTimer", "AbortDirectories"),
    effects.resolve("AskDirectory", ({ restoration }) => ({ type: "DirectoryAnswered", restoration, cwd: MOVED })),
    effects.none(),
    model((current) => expect(current.sessions[SESSION]!.cwd).toBe(DIR))
  )
})

test(`the page asks where at most ${DIRECTORY_ASKS_AT_ONCE} sessions work at once`, () => {
  const ids = Array.from({ length: DIRECTORY_ASKS_AT_ONCE + 1 }, (_, index) => `s${index + 1}`)
  chatStory(
    given(),
    ...ids.map((id) => message({ type: "OpenedSession", listed: { id, cwd: DIR, title: null } })),
    effects.ignore("WriteRoute"),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    model((current) => {
      expect(current.directoryAsks.running).toBe(DIRECTORY_ASKS_AT_ONCE)
      expect(current.directoryAsks.waiting).toHaveLength(1)
    }),
    effects.expect("AskDirectory", { sessionId: ids[1] }),
    effects.expect("AskDirectory", { sessionId: ids[2] }),
    effects.expect("AskDirectory", { sessionId: ids[3] }),
    staysPut(ids[0]!),
    effects.expectExact([
      expect.objectContaining({ type: "AskDirectory", sessionId: ids[DIRECTORY_ASKS_AT_ONCE] }),
      { type: "RefreshProjects", cwd: DIR, node: SELF },
      expect.objectContaining({ type: "Load", sessionId: ids[0] }),
    ])
  )
})

test("a session the server closed for a removal loads where the server moved it, once asked to", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "SessionClosed", key: SELF, channel: 1, sessionId: SESSION, worktree: WORKTREE }),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    readiness("closed"),
    message({ type: "ClickedReopen" }),
    message({ type: "ClickedReopen" }),
    effects.expectExact([{ type: "AskWhereReopened", target: { node: SELF }, sessionId: SESSION }]),
    message({ type: "ReopenPlaced", sessionId: SESSION, cwd: MOVED }),
    effects.ignore("RefreshSessions", "RefreshProjects"),
    effects.expect("Load", { sessionId: SESSION, cwd: MOVED }),
    readiness("loading")
  )
})

test("a session another process holds shows who holds it", () => {
  chatStory(
    given(),
    ...loading(),
    loadFails(SESSION_IN_USE),
    effects.resolve("FetchHolder", ({ restoration }) => ({ type: "HolderFound", restoration, holder: { pid: HOLDER_PID, takeOver: true } })),
    model((current) =>
      expect(current.sessions[SESSION]).toMatchObject({ readiness: "held", blockedBy: { pid: HOLDER_PID, kind: "tui", takeOver: true } })
    )
  )
})

test("a session the status says a linked TUI holds moves there, and the load it left changes nothing", () => {
  chatStory(
    given({}, { nodeListing: listing(linkedNode()) }),
    ...loading(),
    world({ statuses: { [SESSION]: heldBy(SESSION, LINKED, INSTANCE) } }),
    effects.expect("WriteRoute", { sessionId: SESSION }),
    effects.expect("OpenSocket", { key: LINKED_KEY }),
    loadFails(SESSION_IN_USE),
    effects.none(),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ node: LINKED, instance: INSTANCE, readiness: "loading" }))
  )
})

test("a session opened while the socket is open loads at once, without asking where it works", () => {
  chatStory(
    given(),
    ...loading(),
    message({ type: "OpenedSession", listed: { id: SECOND_SESSION, cwd: DIR, title: null } }),
    effects.expect("WriteRoute", { sessionId: SECOND_SESSION }),
    effects.expect("Load", { sessionId: SECOND_SESSION, channel: 1 }),
    effects.expectNo("AskDirectory"),
    readiness("loading", SECOND_SESSION),
    effects.ignore()
  )
})
