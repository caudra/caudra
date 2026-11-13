import { expect, test } from "bun:test"
import type { ContentBlock } from "@agentclientprotocol/sdk"

import { PLAN_CHOICE_CODE, PLAN_CHOICE_FEATURE, PLAN_CHOICE_KIND, type PlanChoice } from "@/acp/controls"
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
      { type: "Send", key: SELF, channel: 1, sessionId: SESSION, promptId: CHOSEN, messageId: CHOSEN_ID, content: SENT, steer, planChoice: choice },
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
