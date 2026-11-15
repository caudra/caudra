import { expect, test } from "bun:test"
import { createElement } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import { answeredText, questionReply } from "@/acp/controls"
import { PermissionCard } from "@/chat/ask-card"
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
