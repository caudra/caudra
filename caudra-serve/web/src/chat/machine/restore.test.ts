import { expect, test } from "bun:test"
import type { ContentBlock } from "@agentclientprotocol/sdk"

import { OPTION_UNAVAILABLE } from "@/acp/controls"
import { DIRECTORY_ASKS_AT_ONCE, TRY_AGAIN, TRY_AGAIN_FIRST_MS } from "@/chat/machine/loads"
import type { Msg } from "@/chat/machine/messages"
import {
  ALLOWED,
  alsoReady,
  ASKED,
  chatStory,
  chunk,
  drops,
  effects,
  given,
  LOAD_SIDE_EFFECTS,
  loads,
  message,
  model,
  opens,
  permission,
  REPLIED,
  reconnects,
  replays,
  SAID,
  says,
  SECOND_SESSION,
  SELF,
  selfReady,
  SESSION,
  staysPut,
  transcript,
  type ChatStep,
} from "@/chat/machine/fixtures"

const REFUSED = "still sending an earlier replay"
const BUSY = "busy starting other sessions"
const LIVE = "said after the load"
const FIRST = "first"
const MOVED = "/work/app"
const WORKTREE = "/work/app.worktrees/login"
const PICKED = "/picked"
const MISSING = "s9"
const TURN_PROMPT = "prompt-before-the-reload"
const INTERNAL_ERROR = -32603
const ABORTED = { message: "The operation was aborted." }
const OMITTED = 4
const SHOWN: [string, string][] = [
  ["user", SAID],
  ["agent", REPLIED],
]
const MODE_OPTION = {
  id: "mode",
  name: "Mode",
  type: "select" as const,
  currentValue: "build",
  options: [{ value: "build", name: "Build" }],
}

function content(text: string): ContentBlock[] {
  return [{ type: "text", text }]
}

function sent(text: string): ChatStep {
  return message({ type: "SentPrompt", sessionId: SESSION, promptId: `p-${text}`, messageId: `m-${text}`, text, content: content(text) })
}

function loadFails(code: number, text: string): ChatStep {
  return effects.resolve("Load", ({ restoration }) => ({ type: "LoadFailed", restoration, error: { code, message: text } }), { sessionId: SESSION })
}

function waitsOut(partial: Record<string, unknown>): ChatStep {
  return effects.resolve("StartTimer", ({ then }) => then, partial)
}

/** Gives up the ask where `sessionId` works, as the runtime does once a dropped socket aborts it. */
function aborted(sessionId: string): ChatStep {
  return effects.resolve("AskDirectory", ({ restoration }) => ({ type: "DirectoryFailed", restoration, error: ABORTED }), { sessionId })
}

/** Takes the pending load of `sessionId`, to answer later with `answered`. */
function holds(load: { restoration: number }, sessionId: string = SESSION): ChatStep {
  return effects.expect("Load", { sessionId }, ({ restoration }) => void (load.restoration = restoration))
}

function answered(load: { restoration: number }): ChatStep {
  return (run) => message({ type: "LoadAnswered", restoration: load.restoration, configOptions: [], meta: undefined })(run)
}

function readiness(sessionId: string = SESSION) {
  return (current: { sessions: Record<string, { readiness: string }> }) => current.sessions[sessionId]!.readiness
}

/** `SESSION` showing its replayed transcript, its socket just dropped. */
function reloaded(): ChatStep[] {
  return [
    ...selfReady(),
    ...reconnects(),
    staysPut(SESSION),
    ...replays(),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => expect(transcript(current)).toEqual(SHOWN)),
    drops(),
    effects.ignore("AbortDirectories"),
  ]
}

/** The reconnect after a dropped socket, up to its load of `SESSION`, unanswered. */
function reloading(): ChatStep[] {
  return [waitsOut({ id: `retry:${SELF}` }), opens(SELF), effects.ignore("SetServerFeatures"), staysPut(SESSION), effects.ignore("RefreshProjects")]
}

test("each reconnect shows every open session's transcript once", () => {
  const reconnect = [
    ...reconnects(),
    staysPut(SESSION),
    staysPut(SECOND_SESSION),
    ...replays(SESSION),
    loads(SESSION),
    ...replays(SECOND_SESSION),
    loads(SECOND_SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
  ]
  const final = chatStory(given(), ...selfReady(), ...alsoReady(SECOND_SESSION), ...reconnect, ...reconnect)

  expect(Object.keys(final.sessions).sort()).toEqual([SESSION, SECOND_SESSION])
  for (const sessionId of [SESSION, SECOND_SESSION]) expect(transcript(final, sessionId)).toEqual(SHOWN)
})

test.each([
  ["earlier replays arrive", REFUSED],
  ["the server starts other sessions", BUSY],
])("a load refused while %s keeps the view, catches up, and tries again", (_, refusal) => {
  const keeps = model((current) => {
    expect(current.sessions[SESSION]!.catchingUp).toBe(true)
    expect(transcript(current)).toEqual(SHOWN)
  })
  chatStory(
    given(),
    ...reloaded(),
    ...reloading(),
    loadFails(TRY_AGAIN, refusal),
    keeps,
    waitsOut({ ms: TRY_AGAIN_FIRST_MS }),
    loadFails(TRY_AGAIN, refusal),
    keeps,
    waitsOut({ ms: 2 * TRY_AGAIN_FIRST_MS }),
    ...replays(),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => {
      expect(current.sessions[SESSION]!.catchingUp).toBe(false)
      expect(transcript(current)).toEqual(SHOWN)
      expect(current.chatError).toBeNull()
    })
  )
})

test("a socket dropped while a load waits to try again reconnects and loads afresh", () => {
  chatStory(
    given(),
    ...reloaded(),
    ...reloading(),
    loadFails(TRY_AGAIN, REFUSED),
    waitsOut({ ms: TRY_AGAIN_FIRST_MS }),
    loadFails(TRY_AGAIN, REFUSED),
    effects.expect("StartTimer", { ms: 2 * TRY_AGAIN_FIRST_MS }),
    drops(),
    effects.expect("CancelTimer"),
    effects.ignore("AbortDirectories"),
    model((current) => expect(current.sessions[SESSION]!.catchingUp).toBe(false)),
    ...reloading(),
    ...replays(),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => {
      expect(current.sessions[SESSION]!.catchingUp).toBe(false)
      expect(transcript(current)).toEqual(SHOWN)
      expect(current.chatError).toBeNull()
    })
  )
})

test.each([
  ["answers", (restoration: number): Msg => ({ type: "LoadAnswered", restoration, configOptions: [], meta: undefined })],
  ["fails", (restoration: number): Msg => ({ type: "LoadFailed", restoration, error: { code: INTERNAL_ERROR, message: REFUSED } })],
])("a dropped socket's load that %s after the next socket's load began changes nothing", (_, outcome) => {
  const dropped = { restoration: 0 }
  const next = { restoration: 0 }
  const final = chatStory(
    given(),
    ...reloaded(),
    ...reloading(),
    holds(dropped),
    ...replays(),
    drops(),
    effects.ignore("AbortDirectories"),
    ...reloading(),
    holds(next),
    ...replays(),
    (run) => message(outcome(dropped.restoration))(run),
    effects.none(),
    says(SESSION, chunk("user_message_chunk", LIVE)),
    effects.ignore("Held"),
    model((current) => {
      expect(transcript(current)).toEqual(SHOWN)
      expect(current.sessions[SESSION]).toMatchObject({ catchingUp: false, readiness: "loading" })
      expect(current.chatError).toBeNull()
    }),
    answered(next),
    effects.ignore(...LOAD_SIDE_EFFECTS)
  )

  expect(final.sessions[SESSION]!.readiness).toBe("ready")
  expect(transcript(final)).toEqual([...SHOWN, ["user", LIVE]])
})

test("a session takes no stop or option change until its load shows, and a prompt sent meanwhile goes out once it does", () => {
  const load = { restoration: 0 }
  const final = chatStory(
    given(),
    ...reloaded(),
    ...reloading(),
    holds(load),
    model((current) => expect(readiness()(current)).toBe("loading")),
    sent(FIRST),
    message({ type: "ClickedStop", sessionId: SESSION }),
    effects.none(),
    message({ type: "ChangedOption", request: "option-1", sessionId: SESSION, configId: MODE_OPTION.id, value: MODE_OPTION.currentValue }),
    effects.expectExact([{ type: "Done", request: "option-1", option: OPTION_UNAVAILABLE }]),
    ...replays(),
    answered(load),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    effects.expectExact([expect.objectContaining({ type: "Send", sessionId: SESSION, content: content(FIRST) })])
  )

  expect(transcript(final)).toEqual([...SHOWN, ["user", FIRST]])
})

test("a session a reconnect loads again sends no prompt yet, though what came before it has not painted yet", () => {
  chatStory(
    given(),
    ...selfReady(),
    says(SESSION, chunk("agent_message_chunk", LIVE)),
    effects.expectExact([{ type: "ScheduleFlush" }]),
    ...reconnects(),
    effects.expect("AskDirectory", { sessionId: SESSION }),
    message({ type: "FlushDue" }),
    model((current) => expect(readiness()(current)).toBe("loading")),
    sent(FIRST),
    effects.none()
  )
})

test("a load the host cut short counts the settings it left out", () => {
  chatStory(
    given(),
    ...reloaded(),
    ...reloading(),
    loads(SESSION, { caudra: { omitted: OMITTED } }),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => expect(current.sessions[SESSION]!.configOmitted).toBe(OMITTED))
  )
})

test("what a load replays shows before what the agent says after the load answers", () => {
  chatStory(
    given(),
    ...reloaded(),
    ...reloading(),
    ...replays(),
    effects.resolve("Load", ({ restoration }) => ({ type: "LoadAnswered", restoration, configOptions: [MODE_OPTION], meta: undefined })),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => expect(current.sessions[SESSION]!.configOptions).toHaveLength(1)),
    says(SESSION, chunk("user_message_chunk", LIVE)),
    effects.expectExact([{ type: "ScheduleFlush" }]),
    message({ type: "FlushDue" }),
    model((current) => expect(transcript(current)).toEqual([...SHOWN, ["user", LIVE]]))
  )
})

test("a reconnect loads its sessions one after another", () => {
  const first = { restoration: 0 }
  chatStory(
    given(),
    ...selfReady(),
    ...alsoReady(SECOND_SESSION),
    ...reconnects(),
    staysPut(SESSION),
    staysPut(SECOND_SESSION),
    effects.ignore("RefreshProjects"),
    holds(first),
    effects.expectNo("Load"),
    answered(first),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    effects.expectExact([expect.objectContaining({ type: "Load", sessionId: SECOND_SESSION })])
  )
})

test("a session opened while a reconnect loads another keeps its running turn and question, loaded once", () => {
  const unlisted = effects.resolve("ListPage", ({ restoration }) => ({ type: "Listed", restoration, sessions: [], nextCursor: null }))
  const final = chatStory(
    given(),
    ...selfReady(),
    message({ type: "Resumed", sessionId: MISSING }),
    effects.expect("ShowSession", { sessionId: MISSING }),
    unlisted,
    model((current) => expect(current.sessions[MISSING]!.missing).toBe(true)),
    ...reconnects(),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    effects.expect("Load", { sessionId: SESSION }),
    unlisted,
    message({ type: "PickedDirectory", sessionId: MISSING, cwd: PICKED }),
    effects.ignore("RefreshProjects"),
    message({ type: "TurnStarted", key: SELF, channel: 2, sessionId: MISSING, promptId: TURN_PROMPT }),
    message({ type: "AskArrived", key: SELF, channel: 2, sessionId: MISSING, ask: permission() }),
    effects.ignore("Held"),
    loads(MISSING),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    effects.expectNo("Load")
  )

  expect(final.sessions[MISSING]).toMatchObject({ readiness: "ready", turn: { promptId: TURN_PROMPT } })
  expect(final.sessions[MISSING]!.asks.map((ask) => ask.requestId)).toEqual([ASKED])
})

test("a question is answered while its session loads", () => {
  chatStory(
    given(),
    ...selfReady(),
    ...reconnects(),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    message({ type: "AskArrived", key: SELF, channel: 2, sessionId: SESSION, ask: permission() }),
    effects.expect("Held", { sessionId: SESSION }),
    model((current) => expect(readiness()(current)).toBe("loading")),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: ASKED, answer: ALLOWED }),
    effects.ignore("Held", "Load")
  )
})

test("a question is answered while its session catches up", () => {
  chatStory(
    given(),
    ...selfReady(),
    ...reconnects(),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    loadFails(TRY_AGAIN, REFUSED),
    effects.expect("StartTimer", { ms: TRY_AGAIN_FIRST_MS }),
    message({ type: "AskArrived", key: SELF, channel: 2, sessionId: SESSION, ask: permission() }),
    effects.none(),
    message({ type: "FlushDue" }),
    model((current) => {
      expect(current.sessions[SESSION]!.asks).toHaveLength(1)
      expect(readiness()(current)).toBe("loading")
    }),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: ASKED, answer: ALLOWED }),
    effects.ignore("ScheduleFlush")
  )
})

test("a reconnect restores every other session while one waits to hear where it moved", () => {
  chatStory(
    given(),
    ...selfReady(SESSION, WORKTREE),
    ...alsoReady(SECOND_SESSION),
    ...reconnects(),
    staysPut(SECOND_SESSION),
    loads(SECOND_SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => {
      expect(readiness(SECOND_SESSION)(current)).toBe("ready")
      expect(readiness()(current)).toBe("loading")
    }),
    effects.expectNo("Load"),
    effects.resolve("AskDirectory", ({ restoration }) => ({ type: "DirectoryAnswered", restoration, cwd: MOVED }), { sessionId: SESSION }),
    effects.ignore("RefreshProjects"),
    effects.expectExact([expect.objectContaining({ type: "Load", sessionId: SESSION, cwd: MOVED })])
  )
})

test("reconnects while one session's ask hangs restore the others at once, asking for it once at a time", () => {
  const reconnect = (dropped: number): ChatStep[] => [
    drops(),
    effects.expect("AbortDirectories", { key: SELF }),
    ...(dropped === 0 ? [] : [aborted(SESSION)]),
    effects.expectNo("AskDirectory"),
    waitsOut({ id: `retry:${SELF}` }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    staysPut(SECOND_SESSION),
    loads(SECOND_SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => {
      expect(readiness(SECOND_SESSION)(current)).toBe("ready")
      expect(current.directoryAsks).toEqual({ running: 1, waiting: [] })
    }),
  ]
  chatStory(
    given(),
    ...selfReady(SESSION, WORKTREE),
    ...alsoReady(SECOND_SESSION),
    ...Array.from({ length: DIRECTORY_ASKS_AT_ONCE + 1 }, (_, dropped) => reconnect(dropped)).flat(),
    model((current) => expect(readiness()(current)).toBe("loading")),
    effects.expect("AskDirectory", { sessionId: SESSION })
  )
})

test("a dropped socket gives up its asks, and those still waiting their turn are never sent", () => {
  const ids = Array.from({ length: DIRECTORY_ASKS_AT_ONCE + 1 }, (_, index) => `s${index + 1}`)
  chatStory(
    given(),
    ...selfReady(ids[0]),
    ...ids.slice(1).flatMap((id) => alsoReady(id)),
    ...reconnects(),
    model((current) => {
      expect(current.directoryAsks.running).toBe(DIRECTORY_ASKS_AT_ONCE)
      expect(current.directoryAsks.waiting).toHaveLength(1)
    }),
    drops(),
    effects.expect("AbortDirectories", { key: SELF }),
    effects.ignore("StartTimer"),
    ...ids.slice(0, DIRECTORY_ASKS_AT_ONCE).map((id) => aborted(id)),
    effects.none(),
    model((current) => expect(current.directoryAsks).toEqual({ running: 0, waiting: [] }))
  )
})

test("a reconnect that missed the close notice loads its session where the server moved it", () => {
  chatStory(
    given(),
    ...selfReady(SESSION, WORKTREE),
    ...reconnects(),
    effects.expectNo("Load"),
    effects.resolve("AskDirectory", ({ restoration }) => ({ type: "DirectoryAnswered", restoration, cwd: MOVED })),
    effects.ignore("RefreshProjects"),
    effects.expect("Load", { sessionId: SESSION, cwd: MOVED }),
    effects.none(),
    model((current) => expect(current.sessions[SESSION]!.cwd).toBe(MOVED))
  )
})
