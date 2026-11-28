import { expect, test } from "bun:test"
import type { ContentBlock } from "@agentclientprotocol/sdk"

import { PLAN_CHOICE_CODE, PLAN_CHOICE_FEATURE, PLAN_CHOICE_KIND, STOP_FAILED_KIND, stopFailedText, type PlanChoice } from "@/acp/controls"
import { itemsOf } from "@/chat/reducer"
import type { Failure } from "@/chat/machine/messages"
import type { Draft } from "@/composer/draft"
import { NO_CONTROLS } from "@/store/controls"
import { chatStory, effects, given, message, model, says, SELF, selfReady, SESSION, transcript, type ChatStep } from "@/chat/machine/fixtures"

const RUNNING = "p0"
const PROMPT = "p1"
const SENT_ID = "m-p1"
const CHOSEN = "p2"
const CHOSEN_ID = "m-p2"
const OTHER = "p3"
const OTHER_ID = "m-p3"
const LATER = "p4"
const LATER_ID = "m-p4"
const REPORT_ID = "m-report"
const REPORT_TEXT = "The background task reported back."
const TEXT = "Plan the migration."
const OTHER_TEXT = "Plan the rollback."
const NAMED_IMAGE = "diagram.png"
const SENT: ContentBlock[] = [{ type: "text", text: TEXT }, { type: "image", mimeType: "image/png", data: "aGVsbG8=" }]
const DRAFT: Draft = { text: TEXT, attachments: [{ id: "a1", kind: "image", name: NAMED_IMAGE, size: 5, mimeType: "image/png", data: "aGVsbG8=" }] }
const OTHER_DRAFT: Draft = { text: OTHER_TEXT, attachments: [] }
const INVALID_PARAMS = -32602
const INTERNAL_ERROR = -32603
const NEEDS_CHOICE: Failure = { message: "the prompt would run in Plan behind work running outside Plan", code: PLAN_CHOICE_CODE, kind: PLAN_CHOICE_KIND }
const BAD_VALUE: Failure = { message: "_meta.caudra.planChoice takes \"queue\" or \"stop\"", code: INVALID_PARAMS }
const LINKED_REFUSAL: Failure = { message: "This session runtime cannot hold a prompt for the client's Plan choice", code: PLAN_CHOICE_CODE }
const KIND_UNDER_OTHER_CODE: Failure = { ...NEEDS_CHOICE, code: INVALID_PARAMS }
const TURN_FAILED: Failure = { message: "The model provider refused the request.", code: INTERNAL_ERROR }
const STOP_REASON = "the task runtime refused the stop"
const STOP_FAILED: Failure = {
  message: `the work running outside Plan did not stop: ${STOP_REASON}; send the prompt again to retry`,
  code: INTERNAL_ERROR,
  kind: STOP_FAILED_KIND,
  details: STOP_REASON,
}
const PLANNING = { sessionControls: { [SESSION]: { ...NO_CONTROLS, features: [PLAN_CHOICE_FEATURE] } } }

function sent(steer: boolean, promptId = PROMPT, messageId = SENT_ID, draft = DRAFT): ChatStep[] {
  return [
    message({ type: "SentPrompt", sessionId: SESSION, promptId, messageId, text: draft.text, content: SENT, draft }),
    effects.expect("Send", { promptId, steer }),
  ]
}

function running(): ChatStep[] {
  return [message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: RUNNING }), effects.ignore("ScheduleFlush"), message({ type: "FlushDue" })]
}

function refused(promptId: string, error: Failure, steer: boolean, queued = false): ChatStep {
  return message({ type: "PromptFailed", key: SELF, channel: 1, sessionId: SESSION, promptId, steer, queued, error })
}

function chose(choice: PlanChoice, promptId = CHOSEN, messageId = CHOSEN_ID): ChatStep {
  return message({ type: "ChosePlan", sessionId: SESSION, choice, promptId, messageId })
}

/** A prompt sent while a turn runs, refused for a Plan choice, its draft back in the composer. */
function askedWhileRunning(): ChatStep[] {
  return [...running(), ...sent(true), refused(PROMPT, NEEDS_CHOICE, true), effects.expect("ReturnDraft", { sessionId: SESSION, draft: DRAFT })]
}

test.each([
  ["on an idle session takes back the prompt it showed", false],
  ["while a turn runs leaves the turn as it was", true],
])("a prompt refused for a Plan choice %s, puts its draft back in the composer, and the session holds it as sent", (_, steer) => {
  const final = chatStory(
    given({}, PLANNING),
    ...selfReady(),
    ...(steer ? running() : []),
    ...sent(steer),
    refused(PROMPT, NEEDS_CHOICE, steer),
    effects.expectExact([{ type: "ReturnDraft", sessionId: SESSION, draft: DRAFT }]),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush")
  )

  expect(final.planChoices[SESSION]).toEqual([{ content: SENT, steer, draft: DRAFT }])
  expect(transcript(final)).toEqual([])
  expect(final.sessions[SESSION]!.turn?.promptId ?? null).toBe(steer ? RUNNING : null)
  expect(final.chatError).toBeNull()
})

test.each<[PlanChoice, boolean]>([
  ["queue", false],
  ["stop", false],
  ["queue", true],
  ["stop", true],
])("choosing %s takes the draft out of the composer and sends the same prompt again under a new message id, steering %p as it was sent", (choice, steer) => {
  const final = chatStory(
    given({}, PLANNING),
    ...selfReady(),
    ...(steer ? running() : []),
    ...sent(steer),
    refused(PROMPT, NEEDS_CHOICE, steer),
    effects.expect("ReturnDraft"),
    chose(choice),
    effects.expectExact([
      { type: "TakeDraft", sessionId: SESSION, draft: DRAFT },
      { type: "Send", key: SELF, channel: 1, sessionId: SESSION, promptId: CHOSEN, messageId: CHOSEN_ID, content: SENT, steer, draft: DRAFT, planChoice: choice },
    ]),
    effects.ignore("ScheduleFlush")
  )

  expect(final.planChoices).toEqual({})
})

test("a prompt queued while a turn runs keeps its delivery when it is sent again", () => {
  chatStory(
    given({}, PLANNING),
    ...selfReady(),
    message({ type: "QueuedPrompt", sessionId: SESSION, messageId: SENT_ID, content: SENT, delivery: "queue", draft: DRAFT }),
    effects.ignore("Send"),
    refused(SENT_ID, NEEDS_CHOICE, false, true),
    effects.expect("ReturnDraft", { draft: DRAFT }),
    chose("stop"),
    effects.expect("TakeDraft", { draft: DRAFT }),
    effects.expect("Send", { messageId: CHOSEN_ID, delivery: "queue", planChoice: "stop" })
  )
})

test("keeping on editing sends nothing and leaves the draft where the refusal put it", () => {
  const final = chatStory(given({}, PLANNING), ...selfReady(), ...askedWhileRunning(), message({ type: "KeptEditing", sessionId: SESSION }), effects.none())

  expect(final.planChoices).toEqual({})
})

test.each<[string, Failure]>([
  ["a bad value", BAD_VALUE],
  ["a failed turn", TURN_FAILED],
])("a prompt sent from a choice that fails with %s puts its draft back in the composer beside the error", (_, error) => {
  const final = chatStory(
    given({}, PLANNING),
    ...selfReady(),
    ...askedWhileRunning(),
    chose("queue"),
    effects.ignore("TakeDraft", "Send"),
    refused(CHOSEN, error, true, true),
    effects.expectExact([{ type: "ReturnDraft", sessionId: SESSION, draft: DRAFT }])
  )

  expect(final.planChoices).toEqual({})
  expect(final.chatError).toBe(error.message)
})

test("a prompt sent from a choice that is refused for a choice again asks again, its draft back in the composer", () => {
  const final = chatStory(
    given({}, PLANNING),
    ...selfReady(),
    ...askedWhileRunning(),
    chose("queue"),
    effects.ignore("TakeDraft", "Send"),
    refused(CHOSEN, NEEDS_CHOICE, true, true),
    effects.expectExact([{ type: "ReturnDraft", sessionId: SESSION, draft: DRAFT }])
  )

  expect(final.planChoices[SESSION]).toEqual([{ content: SENT, steer: true, draft: DRAFT }])
  expect(final.chatError).toBeNull()
})

test("a prompt sent from a choice whose echo arrived is the server's, so a later failure leaves the composer alone", () => {
  chatStory(
    given({}, PLANNING),
    ...selfReady(),
    ...askedWhileRunning(),
    chose("queue"),
    effects.ignore("TakeDraft", "Send"),
    says(SESSION, { sessionUpdate: "user_message_chunk", content: { type: "text", text: TEXT }, messageId: CHOSEN_ID }),
    effects.ignore("ScheduleFlush"),
    refused(CHOSEN, TURN_FAILED, true, true),
    effects.expectNo("ReturnDraft"),
    model((current) => expect(current.chatError).toBe(TURN_FAILED.message))
  )
})

test("two prompts refused for a choice wait one after the other, and each choice answers the oldest", () => {
  chatStory(
    given({}, PLANNING),
    ...selfReady(),
    ...askedWhileRunning(),
    ...sent(true, OTHER, OTHER_ID, OTHER_DRAFT),
    refused(OTHER, NEEDS_CHOICE, true),
    effects.expect("ReturnDraft", { draft: OTHER_DRAFT }),
    model((current) => expect(current.planChoices[SESSION]!.map((held) => held.draft)).toEqual([DRAFT, OTHER_DRAFT])),
    message({ type: "KeptEditing", sessionId: SESSION }),
    model((current) => expect(current.planChoices[SESSION]!.map((held) => held.draft)).toEqual([OTHER_DRAFT])),
    chose("stop"),
    effects.expect("TakeDraft", { draft: OTHER_DRAFT }),
    effects.expect("Send", { messageId: CHOSEN_ID, planChoice: "stop" }),
    model((current) => expect(current.planChoices).toEqual({}))
  )
})

test.each<[string, Failure, ReturnType<typeof given>["world"] | undefined]>([
  ["a bad value", BAD_VALUE, undefined],
  ["a linked session's refusal without a kind", LINKED_REFUSAL, undefined],
  ["a Plan choice kind under another code", KIND_UNDER_OTHER_CODE, undefined],
  ["a Plan choice refusal from a session that holds no prompt for one", NEEDS_CHOICE, given().world],
])("%s is an ordinary error", (_, error, world) => {
  const final = chatStory(
    given({}, world ?? PLANNING),
    ...selfReady(),
    ...sent(false),
    refused(PROMPT, error, false),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush")
  )

  expect(final.planChoices).toEqual({})
  expect(transcript(final)).toEqual([["user", TEXT], "notice"])
})

test.each([
  ["sent on an idle session takes back the prompt it showed", false],
  ["sent from a Stop choice leaves the turn it was to replace as it was", true],
])("a Plan prompt whose start could not stop the work %s, puts its draft back and says why in an error row", (_, chosen) => {
  const final = chatStory(
    given({}, PLANNING),
    ...selfReady(),
    ...(chosen ? [...askedWhileRunning(), chose("stop"), effects.ignore("TakeDraft", "Send")] : sent(false)),
    refused(chosen ? CHOSEN : PROMPT, STOP_FAILED, chosen, chosen),
    effects.expectExact([{ type: "ReturnDraft", sessionId: SESSION, draft: DRAFT }, { type: "ScheduleFlush" }]),
    message({ type: "FlushDue" })
  )

  expect(itemsOf(final.sessions[SESSION]!).map((item) => (item.type === "notice" ? [item.text, item.ended] : item.type))).toEqual([
    [stopFailedText(STOP_REASON), "error"],
  ])
  expect(final.sessions[SESSION]!.turn?.promptId ?? null).toBe(chosen ? RUNNING : null)
  expect(final.planChoices).toEqual({})
  expect(final.chatError).toBeNull()
})

test.each([
  ["a reply in the prompt's own turn ends that turn", false, null],
  ["a report run that started keeps running", true, RUNNING],
])("a Plan prompt that could not stop the work takes back only its prompt when something arrived meanwhile: %s", (_, reportRun, turn) => {
  const final = chatStory(
    given({}, PLANNING),
    ...selfReady(),
    ...sent(false),
    ...(reportRun ? [message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: RUNNING })] : []),
    says(SESSION, { sessionUpdate: "agent_message_chunk", content: { type: "text", text: REPORT_TEXT }, messageId: REPORT_ID }),
    effects.ignore("ScheduleFlush"),
    message({ type: "FlushDue" }),
    refused(PROMPT, STOP_FAILED, false),
    effects.expect("ReturnDraft", { draft: DRAFT }),
    effects.ignore("ScheduleFlush"),
    message({ type: "FlushDue" })
  )

  const session = final.sessions[SESSION]!
  expect(transcript(final)).toEqual([["agent", REPORT_TEXT], "notice"])
  expect(session.turn?.promptId ?? null).toBe(turn)
  expect(session.turns.order.map((id) => session.turns.byId[id]!.state)).toEqual([reportRun ? "running" : "finished"])
})

test("several Plan prompts that could not stop the work each put their draft back once and each say why in a row of their own", () => {
  const final = chatStory(
    given({}, PLANNING),
    ...selfReady(),
    ...askedWhileRunning(),
    ...sent(true, OTHER, OTHER_ID, OTHER_DRAFT),
    refused(OTHER, NEEDS_CHOICE, true),
    effects.expect("ReturnDraft", { draft: OTHER_DRAFT }),
    chose("stop"),
    chose("stop", LATER, LATER_ID),
    effects.ignore("TakeDraft", "Send"),
    refused(CHOSEN, STOP_FAILED, true, true),
    refused(LATER, STOP_FAILED, true, true),
    effects.expect("ReturnDraft", { draft: DRAFT }),
    effects.expect("ReturnDraft", { draft: OTHER_DRAFT }),
    effects.expectNo("ReturnDraft"),
    effects.ignore("ScheduleFlush"),
    message({ type: "FlushDue" })
  )

  expect(itemsOf(final.sessions[SESSION]!).flatMap((item) => (item.type === "notice" ? [item.text] : []))).toEqual([
    stopFailedText(STOP_REASON),
    stopFailedText(STOP_REASON),
  ])
  expect(final.outgoing).toEqual({})
})
