import { expect, test } from "bun:test"

import { answeredText, questionReply } from "@/acp/controls"
import type { Ask } from "@/chat/types"
import { scopedRequestId } from "@/chat/machine/asks"
import {
  ALLOWED,
  ASKED,
  CANCELLED,
  chatStory,
  effects,
  given,
  linkedNode,
  linkedReady,
  LINKED_KEY,
  listing,
  message,
  model,
  permission,
  SECOND_SESSION,
  SELF,
  selfReady,
  SESSION,
} from "@/chat/machine/fixtures"

const NATIVE = "native-1"
const PICKED = questionReply([["Yes"]])
const REFUSED = "That question is no longer open."

function question(requestId: string = ASKED, nativeId: string = NATIVE): Ask {
  return { kind: "question", requestId, nativeId, message: "Ship it?", questions: [], source: null, subagentId: null }
}

function textOf(item: { type: string }): string | undefined {
  return "text" in item ? String(item.text) : undefined
}

test("a question asked again after it was settled is answered as cancelled unseen", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "AskArrived", key: SELF, channel: 1, sessionId: SESSION, ask: permission() }),
    effects.expectExact([{ type: "ScheduleFlush" }]),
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
    message({ type: "RequestRefused", key: SELF, channel: 1, sessionId: SESSION, requestId: ASKED, message: REFUSED }),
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

  expect(final.sessions[SESSION]!.items.map(textOf).filter((text) => text !== undefined)).toEqual([answeredText("user", "question")])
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

  expect(final.sessions[SESSION]!.items.map(textOf)).toEqual([expect.any(String), answeredText(null, "permission")])
  expect(final.queued).toBeNull()
})
