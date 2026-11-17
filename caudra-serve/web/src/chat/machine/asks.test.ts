import { describe, expect, test } from "bun:test"
import { createElement } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import { answeredText, DEFERRED_ANSWER, questionReply, type QuestionDelivery } from "@/acp/controls"
import { PermissionCard } from "@/chat/ask-card"
import type { AskDraft } from "@/chat/question"
import { itemsOf, UNSHOWN_TEXT } from "@/chat/reducer"
import type { Ask } from "@/chat/types"
import { scopedRequestId } from "@/chat/machine/asks"
import {
  ALLOW,
  ALLOWED,
  alsoReady,
  ASKED,
  CANCELLED,
  chatStory,
  chunk,
  effects,
  given,
  linkedNode,
  linkedReady,
  LINKED_KEY,
  listing,
  message,
  model,
  permission,
  says,
  SECOND_SESSION,
  SELF,
  selfReady,
  SESSION,
  transcript,
} from "@/chat/machine/fixtures"

const NATIVE = "native-1"
const ASKED_AGAIN = "asked-again"
const CALL = "call-question"
const OTHER_CALL = "call-other"
const CHILD = "reviewer"
const NOTE = "check staging first"
const DOCKED: QuestionDelivery = { kind: "deferred", task_id: "task-1", docked: true }
const SAID_FIRST = "Let me check the build."
const PICKED = questionReply([["Yes"]])
const REFUSED = "That question is no longer open."
const PAUSED = "Remote control is paused in this process"
const POLICY_DENIED = "Saving a permission rule needs a higher link cap"
const STOOD_IN = "[message, 9.0 MiB, not shown in the browser]"
const EDIT = "edit"
const RELEASE = "release-1"
const REJECTS = [
  { optionId: "reject_once", name: "Reject once", kind: "reject_once" as const },
  { optionId: "reject_always", name: "Reject always", kind: "reject_always" as const },
]

function question(requestId: string = ASKED, nativeId: string = NATIVE): Ask {
  return { kind: "question", requestId, nativeId, message: "Ship it?", questions: [], source: null, subagentId: null }
}

/** The question the call `CALL` asks under `requestId`, the agent waiting on it as `delivery` says. */
function deferrable(requestId: string, delivery: QuestionDelivery): Ask {
  return { ...(question(requestId, requestId) as Extract<Ask, { kind: "question" }>), callId: CALL, delivery }
}

type Permission = Extract<Ask, { kind: "permission" }>

function permissionWith(change: Partial<Permission>): Ask {
  return { ...(permission() as Permission), ...change }
}

function textOf(item: { type: string }): string | undefined {
  return "text" in item ? String(item.text) : undefined
}

test("a question asked again after it was settled is answered as cancelled unseen", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    effects.none(),
    message({ type: "FlushDue" }),
    model((current) => expect(current.sessions[SESSION]!.asks.map((ask) => ask.requestId)).toEqual([ASKED])),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.expectExact([{ type: "AnswerAsk", requestId: ASKED, answer: ALLOWED }, { type: "ScheduleFlush" }]),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    effects.expectExact([{ type: "AnswerAsk", requestId: ASKED, answer: CANCELLED }]),
    model((current) => expect(current.pendingAsks).toEqual({}))
  )
})

test("a refused answer opens the question again", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.ignore(),
    message({ type: "RequestRefused", key: SELF, channel: 1, sessionId: SESSION, requestId: ASKED, kind: "paused", message: REFUSED }),
    model((current) => expect(current.settledAsks[SESSION]).toEqual({})),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    model((current) => expect(Object.keys(current.pendingAsks)).toEqual([ASKED])),
    effects.ignore("ScheduleFlush")
  )
})

test("a question over a socket that is no longer open is answered as cancelled", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 0, sessionId: SESSION, ask: permission() }),
    effects.expectExact([{ type: "AnswerAsk", requestId: ASKED, answer: CANCELLED }]),
    model((current) => expect(current.pendingAsks).toEqual({}))
  )
})

test("two instances asking under one id are answered apart", () => {
  const linkedAsk = String(scopedRequestId(LINKED_KEY, ASKED))
  chatStory(
    given({}, { nodeListing: listing(linkedNode()) }),
    ...selfReady(),
    ...linkedReady(SECOND_SESSION),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    message({ type: "AskArrived", key: LINKED_KEY, channel: 2, sessionId: SECOND_SESSION, ask: permission() }),
    effects.ignore("ScheduleFlush"),
    model((current) => expect(Object.keys(current.pendingAsks).sort()).toEqual([ASKED, linkedAsk].sort())),
    message({ type: "AnsweredAsk", requestId: linkedAsk, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: linkedAsk, answer: ALLOWED }),
    effects.ignore("ScheduleFlush"),
    model((current) => expect(Object.keys(current.pendingAsks)).toEqual([ASKED]))
  )
})

test("a question answered on this page tells no one it was answered, and one answered elsewhere does", () => {
  const final = chatStory(
    given(),
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: question() }),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: PICKED }),
    effects.expect("AnswerAsk", { requestId: ASKED, answer: PICKED }),
    effects.ignore("ScheduleFlush"),
    message({ type: "FlushDue" }),
    message({ type: "QuestionResolved", key: SELF, channel: 1, resolved: { sessionId: SESSION, requestId: NATIVE, status: "answered", by: "user" } }),
    effects.none(),
    model((current) => expect(current.answeredHere).toEqual({})),
    message({ type: "QuestionResolved", key: SELF, channel: 1, resolved: { sessionId: SESSION, requestId: "native-2", status: "answered", by: "user" } }),
    effects.expectExact([{ type: "ScheduleFlush" }]),
    message({ type: "FlushDue" })
  )

  expect(itemsOf(final.sessions[SESSION]!).map(textOf).filter((text) => text !== undefined)).toEqual([answeredText("user", "question")])
})

test("what arrives between flushes applies in one pass, in order", () => {
  const final = chatStory(
    given(),
    ...selfReady(),
    message({ type: "Unshown", key: SELF, channel: 1, sessionId: SESSION }),
    message({ type: "PermissionResolved", key: SELF, channel: 1, resolved: { sessionId: SESSION, requestId: ASKED, by: null } }),
    effects.expectExact([{ type: "ScheduleFlush" }]),
    message({ type: "FlushDue" }),
    effects.none()
  )

  expect(itemsOf(final.sessions[SESSION]!).map(textOf)).toEqual([expect.any(String), answeredText(null, "permission")])
  expect(final.queued).toBeNull()
})

test("a turn told it was not all shown says so, and a permission standing in for one is marked", () => {
  const final = chatStory(
    given(),
    ...selfReady(),
    message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: "p0" }),
    message({ type: "Unshown", key: SELF, channel: 1, sessionId: SESSION }),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permissionWith({ replaced: true }) }),
    effects.expectExact([{ type: "ScheduleFlush" }]),
    message({ type: "FlushDue" })
  )

  const session = final.sessions[SESSION]!
  expect(itemsOf(session).some((item) => item.type === "notice" && item.text === UNSHOWN_TEXT)).toBe(true)
  expect(session.asks[0]).toMatchObject({ kind: "permission", replaced: true })
})

test("a permission asked again as a stand-in after a change shown shortened offers only reject and Dismiss", () => {
  const stoodIn = permissionWith({ toolCall: { toolCallId: EDIT, title: STOOD_IN }, options: REJECTS, replaced: true })
  const final = chatStory(
    given(),
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permissionWith({ options: [ALLOW, ...REJECTS] }) }),
    message({
      type: "ReceivedUpdate",
      key: SELF,
      channel: 1,
      sessionId: SESSION,
      update: { sessionUpdate: "tool_call_update", toolCallId: EDIT, content: [{ type: "content", content: { type: "text", text: STOOD_IN } }] },
    }),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: stoodIn }),
    effects.expectExact([{ type: "ScheduleFlush" }]),
    message({ type: "FlushDue" }),
    model((current) => expect(current.sessions[SESSION]!.asks).toEqual([stoodIn])),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: CANCELLED }),
    effects.expectExact([{ type: "AnswerAsk", requestId: ASKED, answer: CANCELLED }, { type: "ScheduleFlush" }]),
    model((current) => expect(current.sessions[SESSION]!.asks).toHaveLength(1))
  )

  const [ask] = final.sessions[SESSION]!.asks
  if (ask?.kind !== "permission") throw new Error("a permission")
  const card = document.createElement("div")
  card.innerHTML = renderToStaticMarkup(createElement(PermissionCard, { ask, answer: () => undefined }))
  expect([...card.querySelectorAll("button")].map((button) => button.textContent)).toEqual(["Reject once", "Reject always", "Dismiss"])
})

test("a paused answer is reopened by refusal and can be answered once after resume", () => {
  const asks = (count: number) => model((current) => expect(current.sessions[SESSION]!.asks).toHaveLength(count))
  const final = chatStory(
    given(),
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    message({ type: "FlushDue" }),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: ASKED, answer: ALLOWED }),
    message({ type: "FlushDue" }),
    asks(0),
    message({ type: "RequestRefused", key: SELF, channel: 1, sessionId: SESSION, requestId: ASKED, kind: "paused", message: PAUSED }),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    effects.expectNo("AnswerAsk"),
    message({ type: "FlushDue" }),
    asks(1),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: ASKED, answer: ALLOWED }),
    message({ type: "RequestResolved", key: SELF, channel: 1, requestId: ASKED }),
    effects.expectNo("AnswerAsk"),
    message({ type: "FlushDue" }),
    asks(0),
    effects.ignore("ScheduleFlush")
  )

  expect(itemsOf(final.sessions[SESSION]!).some((item) => item.type === "notice" && item.text === PAUSED)).toBe(true)
})

test("a policy refusal stays on the re-sent permission card and permits another answer", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.ignore(),
    message({ type: "RequestRefused", key: SELF, channel: 1, sessionId: SESSION, requestId: ASKED, kind: "policy_denied", message: POLICY_DENIED }),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    effects.expectNo("AnswerAsk"),
    message({ type: "FlushDue" }),
    model((current) => {
      const [ask] = current.sessions[SESSION]!.asks
      if (ask?.kind !== "permission") throw new Error("a permission")
      const card = document.createElement("div")
      card.innerHTML = renderToStaticMarkup(createElement(PermissionCard, { ask, answer: () => undefined }))
      expect(card.textContent).toContain(POLICY_DENIED)
      const buttons = [...card.querySelectorAll("button")]
      expect(buttons).toHaveLength(1)
      expect(buttons.every((button) => !button.disabled)).toBe(true)
    }),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: ASKED, answer: ALLOWED }),
    message({ type: "FlushDue" }),
    model((current) => expect(current.sessions[SESSION]!.asks).toEqual([])),
    effects.ignore("ScheduleFlush")
  )
})

test.each([true, false])("a stand-in that crosses the answer to its permission shows no card and waits on nothing (resolved: %s)", (resolved) => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    message({ type: "FlushDue" }),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: ASKED, answer: ALLOWED }),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permissionWith({ options: REJECTS, replaced: true }) }),
    effects.expect("AnswerAsk", { requestId: ASKED, answer: CANCELLED }),
    ...(resolved ? [message({ type: "RequestResolved", key: SELF, channel: 1, requestId: ASKED })] : []),
    effects.expectNo("AnswerAsk"),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    model((current) => {
      expect(current.sessions[SESSION]!.asks).toEqual([])
      expect(current.pendingAsks).toEqual({})
    })
  )
})

test("a permission answered as its session was released is shown when the reopened session is asked it again", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    message({ type: "AnsweredAsk", requestId: ASKED, answer: ALLOWED }),
    effects.expect("AnswerAsk", { requestId: ASKED, answer: ALLOWED }),
    effects.ignore("ScheduleFlush"),
    message({ type: "ReleasedSession", request: RELEASE, sessionId: SESSION }),
    effects.resolve("CloseSession", ({ request }) => ({ type: "CloseAnswered", request, sessionId: SESSION })),
    effects.expect("Done", { request: RELEASE }),
    effects.expect("CloseChat", { sessionId: SESSION }),
    ...alsoReady(SESSION),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    effects.none(),
    message({ type: "FlushDue" }),
    model((current) => expect(current.sessions[SESSION]!.asks.map((ask) => ask.requestId)).toEqual([ASKED]))
  )
})

describe("what the person holds on a question", () => {
  const drafted = (check: (draft: AskDraft | undefined) => void) => model((current) => check(current.askDrafts[SESSION]?.[CALL]))
  const noted = message({ type: "EditedAsk", sessionId: SESSION, key: CALL, change: { note: NOTE, noting: true } })
  const turnEnds = [message({ type: "TurnEnded", key: SELF, channel: 1, sessionId: SESSION, promptId: null, stopReason: "end_turn", error: null }), effects.ignore("EndRun", "ScheduleFlush")]
  const asides = (expected: Record<string, boolean>) =>
    model((current) => expect(Object.fromEntries(Object.entries(current.askDrafts[SESSION] ?? {}).map(([key, draft]) => [key, draft.aside]))).toEqual(expected))
  const putOff = (requestId: string, callId: string, docked: boolean): Ask => ({ ...deferrable(requestId, { ...DOCKED, docked }), callId } as Ask)

  test("survives putting the question off, comes back with it, and ends with its answer", () => {
    chatStory(
      given(),
      ...selfReady(),
      message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: deferrable(ASKED, { kind: "deferrable" }) }),
      noted,
      message({ type: "AnsweredAsk", requestId: ASKED, answer: DEFERRED_ANSWER }),
      effects.expect("AnswerAsk", { requestId: ASKED, answer: DEFERRED_ANSWER }),
      effects.ignore("ScheduleFlush"),
      drafted((draft) => expect(draft?.note).toBe(NOTE)),
      message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: deferrable(ASKED_AGAIN, DOCKED) }),
      drafted((draft) => expect(draft).toMatchObject({ note: NOTE, noting: true, aside: false })),
      message({ type: "AnsweredAsk", requestId: ASKED_AGAIN, answer: questionReply(null, NOTE) }),
      effects.expect("AnswerAsk", { requestId: ASKED_AGAIN, answer: questionReply(null, NOTE) }),
      effects.ignore("ScheduleFlush"),
      model((current) => expect(current.askDrafts[SESSION]).toEqual({}))
    )
  })

  test("of a question put off where nothing shows it at once waits aside, and showing it keeps what was picked", () => {
    const picked = { answers: [], note: NOTE, noting: false, aside: true, reviewing: false }
    chatStory(
      given(),
      ...selfReady(),
      message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: deferrable(ASKED, { ...DOCKED, docked: false }) }),
      drafted((draft) => expect(draft?.aside).toBe(true)),
      message({ type: "EditedAsk", sessionId: SESSION, key: CALL, change: { note: NOTE } }),
      message({ type: "EditedAsk", sessionId: SESSION, key: CALL, change: { aside: false } }),
      drafted((draft) => expect(draft).toEqual({ ...picked, aside: false })),
      effects.ignore("ScheduleFlush")
    )
  })

  test("is never held for a question the session does not show", () => {
    chatStory(
      given(),
      ...selfReady(),
      noted,
      effects.none(),
      model((current) => expect(current.askDrafts).toEqual({}))
    )
  })

  test("a turn's end drops drafts no open question holds, and keeps the rest", () => {
    chatStory(
      given(),
      ...selfReady(),
      message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: deferrable(ASKED, { kind: "deferrable" }) }),
      noted,
      message({ type: "AnsweredAsk", requestId: ASKED, answer: DEFERRED_ANSWER }),
      message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: putOff(ASKED_AGAIN, OTHER_CALL, true) }),
      effects.ignore(),
      model((current) => expect(Object.keys(current.askDrafts[SESSION]!).sort()).toEqual([CALL, OTHER_CALL].sort())),
      ...turnEnds,
      model((current) => expect(Object.keys(current.askDrafts[SESSION]!)).toEqual([OTHER_CALL]))
    )
  })

  test("at a turn's end, the oldest question put off comes back from aside where none shows, as in the terminal", () => {
    chatStory(
      given(),
      ...selfReady(),
      message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: putOff(ASKED, CALL, false) }),
      message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: putOff(ASKED_AGAIN, OTHER_CALL, false) }),
      effects.ignore("ScheduleFlush"),
      asides({ [CALL]: true, [OTHER_CALL]: true }),
      ...turnEnds,
      asides({ [CALL]: false, [OTHER_CALL]: true }),
      ...turnEnds,
      asides({ [CALL]: false, [OTHER_CALL]: true })
    )
  })

  test("goes when the question is withdrawn", () => {
    chatStory(
      given(),
      ...selfReady(),
      message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: deferrable(ASKED, { kind: "deferrable" }) }),
      noted,
      message({ type: "RequestResolved", key: SELF, channel: 1, requestId: ASKED }),
      effects.ignore(),
      drafted((draft) => expect(draft).toBeUndefined())
    )
  })

  test("a stop from the question stops the run and puts its note in the composer, never in an answer", () => {
    chatStory(
      given(),
      ...selfReady(),
      message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: deferrable(ASKED, { kind: "deferrable" }) }),
      noted,
      message({ type: "StoppedFromAsk", sessionId: SESSION, requestId: ASKED, asker: null }),
      effects.expect("CancelTurn", { key: SELF, channel: 1, sessionId: SESSION }),
      effects.expect("ReturnDraft", { sessionId: SESSION, draft: { text: NOTE, attachments: [] } }),
      effects.expectNo("AnswerAsk"),
      effects.ignore("ScheduleFlush"),
      drafted((draft) => expect(draft).toMatchObject({ note: "", noting: false }))
    )
  })

  test("a stop from a child's question leaves the session's run going, and still puts the note in the composer", () => {
    const asked = { ...(deferrable(ASKED, { kind: "deferrable" }) as Extract<Ask, { kind: "question" }>), subagentId: CHILD }
    chatStory(
      given(),
      ...selfReady(),
      message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: asked }),
      noted,
      message({ type: "StoppedFromAsk", sessionId: SESSION, requestId: ASKED, asker: CHILD }),
      effects.expectExact([{ type: "ReturnDraft", sessionId: SESSION, draft: { text: NOTE, attachments: [] } }]),
      drafted((draft) => expect(draft).toMatchObject({ note: "", noting: false }))
    )
  })

  test("a stop from a question with no note only stops the run", () => {
    chatStory(
      given(),
      ...selfReady(),
      message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: deferrable(ASKED, { kind: "deferrable" }) }),
      message({ type: "StoppedFromAsk", sessionId: SESSION, requestId: ASKED, asker: null }),
      effects.expect("CancelTurn", { sessionId: SESSION }),
      effects.expectNo("ReturnDraft"),
      effects.ignore("ScheduleFlush")
    )
  })
})

test("a question is shown the moment it arrives, after everything said before it, without waiting for a frame", () => {
  chatStory(
    given(),
    ...selfReady(),
    says(SESSION, chunk("agent_message_chunk", SAID_FIRST)),
    effects.expectExact([{ type: "ScheduleFlush" }]),
    model((current) => expect(transcript(current)).toEqual([])),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    effects.none(),
    model((current) => {
      expect(transcript(current)).toEqual([["agent", SAID_FIRST], "ask"])
      expect(current.sessions[SESSION]!.asks.map((ask) => ask.requestId)).toEqual([ASKED])
      expect(current.queued).toBeNull()
    }),
    message({ type: "FlushDue" }),
    effects.none(),
    model((current) => expect(transcript(current)).toEqual([["agent", SAID_FIRST], "ask"]))
  )
})
