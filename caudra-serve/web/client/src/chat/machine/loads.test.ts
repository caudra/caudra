import { expect, test } from "bun:test"

import { answeredText } from "@/acp/controls"
import type { SessionPage } from "@/sessions/meta"
import { itemsOf, UNSHOWN_TEXT } from "@/chat/reducer"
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
import { HOST_STOPPED_CODE, HOST_STOPPED_MESSAGE } from "@/sessions/hosts"
import type { ChatModel } from "@/chat/machine/model"
import {
  alsoReady,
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
  reconnects,
  REPLIED,
  replays,
  SAID,
  says,
  SECOND_SESSION,
  SELF,
  selfReady,
  SESSION,
  staysPut,
  transcript,
  world,
  type ChatStep,
} from "@/chat/machine/fixtures"

const BUSY = "busy replaying another load"
const MOVED = "/proj-moved"
const WORKTREE = "/proj/.worktrees/feature"
const HOLDER_PID = 42
const START = "start-1"
const OTHER = "s8"
const OTHER_DIR = "/other"
const NEXT_PAGE = "1"
const LISTED_TITLE = "Explain the build"
const PICKED = "/picked"
const IN_USE = "session is in use by another process"
const INVALID_PARAMS = -32602
const BARE_INVALID = "Invalid params"
const INTERNAL_ERROR = -32603
const NO_DIRECTORY = "No such file or directory (os error 2)"
const FIRST = "first"
const SECOND = "second"
const TAIL = { total: 102, start: 100, end: 102, prevCursor: 100, snapshotId: "v1" }
const META = { caudra: { features: ["session/transcript"], transcript: TAIL } }
const ANSWER = { sessionUpdate: "agent_message_chunk", messageId: "answer", content: { type: "text", text: REPLIED } } as const
const CALL = { sessionUpdate: "tool_call", toolCallId: "c", title: "Read", status: "completed" } as const
const PAGE: SessionPage = {
  ...TAIL, start: 50, end: 100, prevCursor: 50, snapshotChanged: false,
  updates: [{ sessionUpdate: "user_message_chunk", messageId: "question", content: { type: "text", text: SAID } }],
}

const prompted = message({ type: "SentPrompt", sessionId: SESSION, promptId: "p1", messageId: "m1", text: FIRST, content: [{ type: "text", text: FIRST }] })

/** What the chat pane's status line says for the open session: its failure, else the chat's error. */
function status(current: ChatModel): string | null {
  const active = current.activeSessionId === null ? undefined : current.sessions[current.activeSessionId]
  return active?.failure ?? current.chatError
}

/** The server's own socket, opened once signed in. */
function signedIn(): ChatStep[] {
  return [world({ connection: "online" }), opens(SELF), effects.ignore("SetServerFeatures")]
}

/** Resumes `SESSION`, which the address names with no directory, up to its first look in the session list. */
function resumed(): ChatStep[] {
  return [message({ type: "Resumed", sessionId: SESSION }), effects.expect("ShowSession", { sessionId: SESSION }), opens(SELF), effects.ignore("SetServerFeatures")]
}

function listed(sessions: { sessionId: string; cwd: string; title?: string }[]): ChatStep {
  return effects.resolve("ListPage", ({ restoration }) => ({ type: "Listed", restoration, sessions, nextCursor: null }))
}

/** `SESSION`, whose load a TUI holding it refused. */
function held(): ChatStep[] {
  return [
    ...loading(),
    loadFails(SESSION_IN_USE, IN_USE),
    effects.resolve("FetchHolder", ({ restoration }) => ({ type: "HolderFound", restoration, holder: { pid: HOLDER_PID, takeOver: true } })),
  ]
}

/** Opens `SESSION` on the server's own node up to its load, unanswered. */
function loading(): ChatStep[] {
  return [
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null }, placement: "retarget" }),
    effects.expect("ShowSession", { sessionId: SESSION }),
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

function tail(meta: unknown = META): ChatStep[] {
  return [...loading(), says(SESSION, CALL), says(SESSION, ANSWER), effects.ignore("Held"), loads(SESSION, meta), effects.ignore(...LOAD_SIDE_EFFECTS)]
}

function earlier(): ChatStep {
  return message({ type: "RequestEarlierHistory", sessionId: SESSION })
}

function pageRead(page = PAGE, cursor = TAIL.prevCursor): ChatStep {
  return effects.resolve("ReadSessionPage", ({ sessionId, read }) => ({ type: "SessionPageRead", sessionId, read, page }), { sessionId: SESSION, cursor, snapshotId: TAIL.snapshotId })
}

test("a tail load keeps the transcript cursor", () => {
  const final = chatStory(given(), ...tail())
  expect(final.sessions[SESSION].history).toMatchObject({ start: 100, prevCursor: 100, total: 102, snapshotId: "v1", reading: null })
})

test("reaching the start twice issues one page read", () => {
  chatStory(given(), ...tail(), earlier(), earlier(), effects.expect("ReadSessionPage", { sessionId: SESSION, cursor: 100, snapshotId: "v1" }))
})

test("a page joins a split turn without repeating messages or calls", () => {
  const final = chatStory(given(), ...tail(), earlier(), pageRead({ ...PAGE, total: 103, updates: [...PAGE.updates, CALL, ANSWER] }))
  expect(transcript(final)).toEqual([["user", SAID], "tool", ["agent", REPLIED]])
  const { turns, history } = final.sessions[SESSION]
  expect(turns.order).toHaveLength(1)
  expect(turns.owner["user:question"]).toBe(turns.owner["agent:answer"])
  expect(history).toMatchObject({ prevCursor: 50, start: 50, total: 103 })
})

test("a page that crosses a compaction shows its divider where the compaction archived the turn before", () => {
  const seam = { sessionUpdate: "compaction_update", compactionId: "seam:item", status: "completed", _meta: { caudra: { transcriptSeam: true } } }
  const plain = { ...seam, compactionId: "live", _meta: {} }
  const final = chatStory(given(), ...tail(), earlier(), pageRead({ ...PAGE, updates: [...PAGE.updates, plain, seam] as SessionPage["updates"] }))
  expect(transcript(final)).toEqual([["user", SAID], "compaction", "tool", ["agent", REPLIED]])
})

test("live updates during a read win over the page and stay at the end", () => {
  const live = { ...ANSWER, messageId: "live", content: { type: "text", text: SECOND } } as const
  const final = chatStory(given(), ...tail(), earlier(), says(SESSION, live), effects.expect("ScheduleFlush"), message({ type: "FlushDue" }),
    model((current) => expect(transcript(current).at(-1)).toEqual(["agent", SECOND])),
    pageRead({ ...PAGE, updates: [...PAGE.updates, { ...ANSWER, messageId: live.messageId }] }))
  expect(transcript(final)).toEqual([["user", SAID], "tool", ["agent", REPLIED], ["agent", SECOND]])
})

test("a rewritten snapshot drops earlier pages and reloads the tail", () => {
  const final = chatStory(given(), ...tail(), earlier(), pageRead(), earlier(),
    pageRead({ ...PAGE, updates: [], snapshotChanged: true, snapshotId: "v2" }, 50),
    readiness("loading"), model((current) => expect(transcript(current)).toEqual(["tool", ["agent", REPLIED]])),
    ...tailAfterReload())
  expect(final.sessions[SESSION].history?.snapshotId).toBe("v2")
})

function tailAfterReload(): ChatStep[] {
  return [...replays(), loads(SESSION, { caudra: { ...META.caudra, transcript: { ...TAIL, snapshotId: "v2" } } }), effects.ignore(...LOAD_SIDE_EFFECTS)]
}

test("a late page from before a reload is ignored", () => {
  const final = chatStory(given(), ...tail(), earlier(), message({ type: "BoundaryCrossed", sessionId: SESSION, key: SELF, channel: 1, runId: null }),
    effects.ignore("SeeRun"), ...tailAfterReload(), pageRead())
  expect(final.sessions[SESSION].history?.snapshotId).toBe("v2")
})

test("full replay, missing feature and the first page never request earlier history", () => {
  const full = chatStory(given(), ...tail({ caudra: { features: META.caudra.features } }), earlier())
  expect(full.sessions[SESSION].history).toBeUndefined()
  expect(transcript(full)).toEqual(["tool", ["agent", REPLIED]])
  chatStory(given(), ...tail({ caudra: { transcript: TAIL } }), earlier())
  chatStory(given(), ...tail(), earlier(), pageRead(), earlier(), pageRead({ ...PAGE, start: 0, end: 50, prevCursor: null }, 50), earlier())
})

test("a failed page read can retry the same cursor", () => {
  const final = chatStory(given(), ...tail(), earlier(), effects.resolve("ReadSessionPage", ({ sessionId, read }) => ({ type: "SessionPageFailed", sessionId, read })),
    model((current) => expect(current.sessions[SESSION].history?.failed).toBe(true)), earlier(), pageRead())
  expect(final.sessions[SESSION].history).toMatchObject({ failed: false, reading: null, prevCursor: 50 })
})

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

  const texts = itemsOf(final.sessions[SESSION]!).flatMap((item) => ("text" in item ? [item.text] : []))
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
    ),
    prompted,
    effects.none()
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
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null }, placement: "retarget" }),
    effects.ignore("ShowSession"),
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
    ...ids.map((id) => message({ type: "OpenedSession", listed: { id, cwd: DIR, title: null }, placement: "retarget" })),
    effects.ignore("ShowSession"),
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
    message({ type: "ClickedReopen", sessionId: SESSION }),
    message({ type: "ClickedReopen", sessionId: SESSION }),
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
    effects.expect("ShowSession", { sessionId: SESSION }),
    effects.expect("OpenSocket", { key: LINKED_KEY }),
    loadFails(SESSION_IN_USE),
    effects.none(),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ node: LINKED, readiness: "loading" }))
  )
})

test("the address naming a session on a linked node opens it there before the statuses say", () => {
  chatStory(
    given({}, { nodeListing: listing(linkedNode()) }),
    message({ type: "Resumed", sessionId: SESSION, node: LINKED }),
    effects.expect("ShowSession", { sessionId: SESSION }),
    opens(LINKED_KEY),
    effects.resolve("AskDirectory", ({ restoration }) => ({ type: "DirectoryAnswered", restoration, cwd: DIR }), { sessionId: SESSION }),
    effects.ignore("RefreshProjects"),
    effects.expect("Load", { key: LINKED_KEY, sessionId: SESSION, cwd: DIR }),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ node: LINKED }))
  )
})

test("a session opened while the socket is open loads at once, without asking where it works", () => {
  chatStory(
    given(),
    ...loading(),
    message({ type: "OpenedSession", listed: { id: SECOND_SESSION, cwd: DIR, title: null }, placement: "retarget" }),
    effects.expect("ShowSession", { sessionId: SECOND_SESSION }),
    effects.expect("Load", { sessionId: SECOND_SESSION, channel: 1 }),
    effects.expectNo("AskDirectory"),
    readiness("loading", SECOND_SESSION),
    effects.ignore()
  )
})

test.each([
  [
    "created",
    [
      message({ type: "StartedNewSession", request: START, cwd: DIR, node: SELF, placement: "tab" }),
      opens(SELF),
      effects.resolve("NewSession", () => ({ type: "NewSessionAnswered", request: START, sessionId: SESSION, configOptions: [], meta: undefined })),
    ],
  ],
  [
    "opened",
    [message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null }, placement: "retarget" }), opens(SELF), staysPut(SESSION), loads(SESSION)],
  ],
])("a session %s asks the projects to cover its directory", (_, opening) => {
  chatStory(
    given(),
    ...opening,
    readiness("ready"),
    effects.expect("RefreshProjects", { cwd: DIR, node: SELF }),
    effects.expectNo("RefreshProjects"),
    effects.ignore()
  )
})

test("a session the address names loads where the server lists it, never where the link says", () => {
  chatStory(
    given(),
    ...resumed(),
    effects.resolve("ListPage", ({ restoration }) => ({ type: "Listed", restoration, sessions: [{ sessionId: OTHER, cwd: OTHER_DIR }], nextCursor: NEXT_PAGE }), {
      cursor: undefined,
    }),
    effects.resolve("ListPage", ({ restoration }) => ({ type: "Listed", restoration, sessions: [{ sessionId: SESSION, cwd: DIR }], nextCursor: null }), {
      cursor: NEXT_PAGE,
    }),
    effects.ignore("RefreshProjects"),
    effects.expectExact([expect.objectContaining({ type: "Load", sessionId: SESSION, cwd: DIR })]),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ cwd: DIR, missing: false }))
  )
})

test("a session the address names shows the title the server lists for it", () => {
  chatStory(
    given(),
    ...resumed(),
    listed([{ sessionId: SESSION, cwd: DIR, title: LISTED_TITLE }]),
    effects.ignore("RefreshProjects"),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => expect(current.sessions[SESSION]!.title).toBe(LISTED_TITLE))
  )
})

test("a session the server does not list waits for the user to pick its directory", () => {
  chatStory(
    given(),
    ...resumed(),
    listed([]),
    effects.none(),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ missing: true, readiness: "failed" })),
    message({ type: "PickedDirectory", sessionId: SESSION, cwd: PICKED }),
    effects.ignore("RefreshProjects"),
    effects.expect("Load", { sessionId: SESSION, cwd: PICKED }),
    effects.none()
  )
})

test("a directory picked while a reconnect still looks the session up keeps the session it opened", () => {
  const lookup = { restoration: 0 }
  chatStory(
    given(),
    ...resumed(),
    listed([]),
    ...reconnects(),
    effects.expect("ListPage", { channel: 2 }, ({ restoration }) => void (lookup.restoration = restoration)),
    message({ type: "PickedDirectory", sessionId: SESSION, cwd: PICKED }),
    effects.ignore("RefreshProjects"),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    readiness("ready"),
    (run) => message({ type: "Listed", restoration: lookup.restoration, sessions: [], nextCursor: null })(run),
    effects.none(),
    model((current) => {
      expect(current.sessions[SESSION]).toMatchObject({ cwd: PICKED, missing: false, readiness: "ready" })
      expect(current.chatError).toBeNull()
    })
  )
})

test("a session held by an unlinked TUI offers Move to server without replaying its transcript", () => {
  chatStory(
    given(),
    ...held(),
    effects.none(),
    model((current) => {
      expect(current.sessions[SESSION]).toMatchObject({ readiness: "held", entities: {}, blockedBy: { pid: HOLDER_PID, kind: "tui", takeOver: true } })
      expect(current.chatError).toBeNull()
    }),
    prompted,
    effects.none()
  )
})

test("opening a held session again loads it, and it takes prompts once its holder let go", () => {
  chatStory(
    given(),
    ...held(),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null }, placement: "retarget" }),
    effects.expect("ShowSession"),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    ...replays(),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    effects.none(),
    model((current) => {
      expect(current.sessions[SESSION]).toMatchObject({ readiness: "ready", blockedBy: null })
      expect(transcript(current)).toEqual([
        ["user", SAID],
        ["agent", REPLIED],
      ])
    }),
    prompted,
    effects.expect("Send", { sessionId: SESSION })
  )
})

test("a session a terminal of this machine still held loads once the statuses name no holder of it", () => {
  const terminal = { ...heldBy(SESSION, SELF, INSTANCE), held_by: undefined }
  chatStory(
    given({}, { statusLive: true, statuses: { [SESSION]: terminal } }),
    ...held(),
    model((current) => expect(current.sessions[SESSION]?.blockedBy).toMatchObject({ listed: true })),
    world({ statuses: {} }),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    readiness("ready"),
    world({ statuses: {} }),
    effects.none()
  )
})

test("a session held while the statuses named no holder stays held as they change", () => {
  chatStory(
    given({}, { statusLive: true }),
    ...held(),
    world({ statuses: {} }),
    effects.none(),
    model((current) => expect(current.sessions[SESSION]).toMatchObject({ readiness: "held", blockedBy: { listed: false } }))
  )
})

test("a stopped host stays parked on reconnect and holds its prompts until Start", () => {
  chatStory(
    given(),
    ...loading(),
    loadFails(HOST_STOPPED_CODE, HOST_STOPPED_MESSAGE),
    effects.none(),
    readiness("stopped"),
    model((current) => expect(status(current)).toBeNull()),
    prompted,
    effects.none(),
    ...reconnects(),
    effects.none(),
    readiness("stopped"),
    message({ type: "HostStarted", sessionId: SESSION }),
    readiness("loading"),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    readiness("ready"),
    effects.expect("Send", { sessionId: SESSION })
  )
})

test("stopping a loaded session's host stops it at once, and opening it again asks the server once", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "HostStopped", sessionId: SESSION }),
    effects.none(),
    readiness("stopped"),
    message({ type: "HostStarted", sessionId: OTHER }),
    effects.none(),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null }, placement: "retarget" }),
    effects.expect("ShowSession"),
    readiness("loading"),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    readiness("ready")
  )
})

test("a remote stop parks the viewer until navigation back to the chat", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "HostEnded", key: SELF, channel: 1, sessionId: SESSION }),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    effects.resolve("Load", ({ restoration }) => ({ type: "LoadFailed", restoration, error: { code: HOST_STOPPED_CODE, message: HOST_STOPPED_MESSAGE } }), { recoverHost: true }),
    readiness("stopped"),
    message({ type: "Resumed", sessionId: SESSION }),
    effects.none(),
    ...alsoReady(OTHER),
    message({ type: "Resumed", sessionId: SESSION }),
    effects.expect("ShowSession", { sessionId: SESSION }),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    effects.resolve("Load", ({ restoration }) => ({ type: "LoadAnswered", restoration, configOptions: [], meta: undefined }), { sessionId: SESSION, recoverHost: false }),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    readiness("ready")
  )
})

test("a host ending under one loaded chat loads only that chat again, over the socket it kept", () => {
  const ended = message({ type: "HostEnded", key: SELF, channel: 1, sessionId: SESSION })
  chatStory(
    given(),
    ...selfReady(),
    ...alsoReady(OTHER),
    ended,
    readiness("loading"),
    readiness("ready", OTHER),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    ended,
    readiness("loading"),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    readiness("ready"),
    readiness("ready", OTHER),
    message({ type: "HostEnded", key: SELF, channel: 1, sessionId: "ses_unknown" }),
    effects.none()
  )
})

test("a failed load's reason shows only while its session is open", () => {
  const failure = openFailure(DIR, BARE_INVALID)
  chatStory(
    given(),
    ...loading(),
    loadFails(INVALID_PARAMS, BARE_INVALID),
    model((current) => expect(status(current)).toBe(failure)),
    ...alsoReady(OTHER),
    model((current) => {
      expect(status(current)).toBeNull()
      expect(current.sessions[SESSION]!.failure).toBe(failure)
    })
  )
})

test("a session opened again after its load failed stops showing why while it loads", () => {
  chatStory(
    given(),
    ...loading(),
    loadFails(INVALID_PARAMS, BARE_INVALID),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null }, placement: "retarget" }),
    effects.expect("ShowSession"),
    readiness("loading"),
    model((current) => expect(status(current)).toBeNull()),
    staysPut(SESSION),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    readiness("ready"),
    model((current) => {
      expect(current.sessions[SESSION]!.failure).toBeNull()
      expect(status(current)).toBeNull()
    })
  )
})

test("a load that fails once another session is open leaves the open session's status alone", () => {
  chatStory(
    given(),
    ...signedIn(),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null }, placement: "retarget" }),
    message({ type: "OpenedSession", listed: { id: OTHER, cwd: DIR, title: null }, placement: "retarget" }),
    effects.ignore("ShowSession", "RefreshProjects"),
    loads(OTHER),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    readiness("ready", OTHER),
    loadFails(INVALID_PARAMS, BARE_INVALID),
    readiness("failed"),
    model((current) => {
      expect(current.activeSessionId).toBe(OTHER)
      expect(status(current)).toBeNull()
    })
  )
})

test.each([
  ["an updated", MOVED],
  ["a stale", WORKTREE],
])("a session whose load failed loads again from %s row where the server says it works now", (_, row) => {
  chatStory(
    given(),
    ...signedIn(),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: WORKTREE, title: null }, placement: "retarget" }),
    effects.ignore("ShowSession", "RefreshProjects"),
    effects.resolve("Load", ({ restoration }) => ({ type: "LoadFailed", restoration, error: { code: INTERNAL_ERROR, message: NO_DIRECTORY } }), { cwd: WORKTREE }),
    readiness("failed"),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: row, title: null }, placement: "retarget" }),
    effects.expect("ShowSession"),
    effects.expectNo("Load"),
    model((current) => expect(current.sessions[SESSION]!.cwd).toBe(row)),
    effects.resolve("AskDirectory", ({ restoration }) => ({ type: "DirectoryAnswered", restoration, cwd: MOVED })),
    effects.ignore("RefreshProjects"),
    effects.expect("Load", { sessionId: SESSION, cwd: MOVED }),
    effects.none()
  )
})

test("the address naming a loaded session shows it unless a tab does, and naming the shown one does nothing", () => {
  chatStory(
    given(),
    ...selfReady(),
    ...alsoReady(OTHER),
    message({ type: "Resumed", sessionId: SESSION }),
    effects.expectExact([{ type: "ShowSession", sessionId: SESSION, placement: "follow" }]),
    model((current) => expect(current.activeSessionId).toBe(SESSION)),
    message({ type: "Resumed", sessionId: SESSION }),
    effects.none(),
    message({ type: "Resumed", sessionId: null }),
    effects.none(),
    model((current) => expect(current.activeSessionId).toBeNull())
  )
})

test("a chat tab loads its session in the background, leaving the shown session and the address", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "OpenedInBackground", listed: { id: OTHER, cwd: OTHER_DIR, title: null } }),
    effects.expectNo("ShowSession"),
    loads(OTHER),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    readiness("ready", OTHER),
    model((current) => expect(current.activeSessionId).toBe(SESSION)),
    message({ type: "OpenedInBackground", listed: { id: OTHER, cwd: OTHER_DIR, title: null } }),
    effects.none()
  )
})

test("reopening names its session, so a chat beside the shown one reopens its own", () => {
  chatStory(
    given(),
    ...selfReady(SESSION, WORKTREE),
    ...alsoReady(OTHER),
    message({ type: "SessionClosed", key: SELF, channel: 1, sessionId: SESSION, worktree: WORKTREE }),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    readiness("closed"),
    model((current) => expect(current.activeSessionId).toBe(OTHER)),
    message({ type: "ClickedReopen", sessionId: OTHER }),
    effects.none(),
    message({ type: "ClickedReopen", sessionId: SESSION }),
    effects.expectExact([{ type: "AskWhereReopened", target: { node: SELF }, sessionId: SESSION }])
  )
})

test("a deleted session closes its chat, also one the page never loaded, and leaves other sessions open", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "DeletedSession", sessionId: SECOND_SESSION }),
    effects.expectExact([{ type: "CloseChat", sessionId: SECOND_SESSION }]),
    model((current) => expect(current.sessions[SESSION]?.readiness).toBe("ready")),
    message({ type: "DeletedSession", sessionId: SESSION }),
    effects.expect("CloseChat", { sessionId: SESSION }),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => expect(current.sessions[SESSION]).toBeUndefined())
  )
})
