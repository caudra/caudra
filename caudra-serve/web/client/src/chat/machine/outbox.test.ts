import { expect, test } from "bun:test"
import type { ContentBlock } from "@agentclientprotocol/sdk"

import { PROMPT_RETRY_FEATURE } from "@/acp/meta"
import { waitingIn } from "@/chat/outbox"
import {
  chatStory,
  drops,
  effects,
  given,
  LOAD_SIDE_EFFECTS,
  loads,
  message,
  model,
  opens,
  says,
  SELF,
  selfReady,
  SESSION,
  staysPut,
  transcript,
  type ChatStep,
} from "@/chat/machine/fixtures"

const FIRST = "Fix the build."
const SECOND = "Now the tests."
const END_TURN = "end_turn"
const DRAFT = { text: FIRST, attachments: [] }
const UNSAVED = "budget.xlsx changed on disk since it was opened"

function content(text: string): ContentBlock[] {
  return [{ type: "text", text }]
}

function sent(promptId: string, text: string): ChatStep {
  return message({ type: "SentPrompt", sessionId: SESSION, promptId, messageId: `m-${promptId}`, text, content: content(text), draft: { text, attachments: [] } })
}

function sendOf(promptId: string, text: string, channel: number) {
  return { type: "Send" as const, key: SELF, channel, sessionId: SESSION, promptId, messageId: `m-${promptId}`, content: content(text), steer: false, draft: { text, attachments: [] } }
}

/** The runtime's word that a save prompt `p1` waited for on `channel` failed. */
function unsaved(channel: number): ChatStep {
  return message({ type: "PromptPreparationFailed", key: SELF, channel, sessionId: SESSION, promptId: "p1", messageId: "m-p1", steer: false, queued: false, draft: DRAFT, reason: UNSAVED })
}

/** The socket dropped and waits out its reconnect. */
function lost(): ChatStep[] {
  return [drops(), effects.ignore("AbortDirectories")]
}

/** The reconnect opens the next socket, and the session loads on it. */
function reloads(...replay: ChatStep[]): ChatStep[] {
  return [
    effects.resolve("StartTimer", ({ then }) => then, { id: `retry:${SELF}` }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    staysPut(SESSION),
    ...replay,
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
  ]
}

function waiting(...messageIds: string[]): ChatStep {
  return model((current) => expect(waitingIn(current.outbox, SESSION).map((entry) => entry.messageId)).toEqual(messageIds))
}

test("a prompt sent while the socket is down waits, then goes out once on the next socket", () => {
  chatStory(
    given(),
    ...selfReady(),
    ...lost(),
    sent("p1", FIRST),
    effects.expectNo("Send"),
    waiting("m-p1"),
    model((current) => expect(transcript(current)).not.toContainEqual(["user", FIRST])),
    ...reloads(),
    effects.expectExact([sendOf("p1", FIRST, 2)]),
    waiting(),
    model((current) => expect(transcript(current)).toContainEqual(["user", FIRST])),
    message({ type: "TurnStarted", key: SELF, channel: 2, sessionId: SESSION, promptId: "p1" }),
    model((current) => expect(current.outbox).toEqual([])),
    effects.ignore("ScheduleFlush")
  )
})

test("a prompt out when its socket drops goes again under the same message id to a session that runs it once", () => {
  chatStory(
    given({}, { serverFeatures: [PROMPT_RETRY_FEATURE] }),
    ...selfReady(),
    sent("p1", FIRST),
    effects.expectExact([sendOf("p1", FIRST, 1)]),
    ...lost(),
    message({ type: "PromptFailed", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1", steer: false, queued: false, error: { message: "closed" } }),
    waiting("m-p1"),
    ...reloads(),
    effects.expectExact([sendOf("p1", FIRST, 2)])
  )
})

test("a prompt out when its socket drops waits for the person where the session could run it twice, and those after it with it", () => {
  chatStory(
    given(),
    ...selfReady(),
    sent("p1", FIRST),
    effects.expectExact([sendOf("p1", FIRST, 1)]),
    ...lost(),
    sent("p2", SECOND),
    ...reloads(),
    effects.expectNo("Send"),
    model((current) => expect(current.outbox.map((entry) => [entry.messageId, entry.uncertain ?? false])).toEqual([["m-p1", true], ["m-p2", false]])),
    message({ type: "ResentHeld", messageId: "m-p1" }),
    effects.expectExact([sendOf("p1", FIRST, 2)]),
    model((current) => expect(current.outbox[0]!.uncertain).toBeUndefined())
  )
})

test("prompts another entry held wait after this one's own, each once, and go out on their own", () => {
  const held = (promptId: string, text: string) => ({
    sessionId: SESSION,
    promptId,
    messageId: `m-${promptId}`,
    text,
    content: content(text),
    draft: { text, attachments: [] },
    createdAt: 0,
    sentOn: null,
  })
  chatStory(
    given(),
    ...selfReady(),
    ...lost(),
    sent("p1", FIRST),
    message({ type: "AdoptedHeld", prompts: [held("p1", FIRST), held("p2", SECOND)] }),
    waiting("m-p1", "m-p2"),
    ...reloads(),
    effects.expectExact([sendOf("p1", FIRST, 2)]),
    waiting("m-p2")
  )
})

test("Cancel drops a prompt that may have gone out", () => {
  chatStory(
    given(),
    ...selfReady(),
    sent("p1", FIRST),
    effects.expect("Send", { promptId: "p1" }),
    ...lost(),
    ...reloads(),
    message({ type: "CancelledHeld", messageId: "m-p1" }),
    effects.none(),
    model((current) => expect(current.outbox).toEqual([]))
  )
})

test("a prompt its channel closed before it was written goes out on its own on the next one", () => {
  chatStory(
    given(),
    ...selfReady(),
    sent("p1", FIRST),
    effects.expect("Send", { promptId: "p1" }),
    ...lost(),
    message({ type: "PromptUnsent", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1" }),
    model((current) => expect(current.outbox[0]!.uncertain).toBeUndefined()),
    ...reloads(),
    effects.expectExact([sendOf("p1", FIRST, 2)])
  )
})

test("a prompt the replay shows the server took is not sent again", () => {
  chatStory(
    given(),
    ...selfReady(),
    sent("p1", FIRST),
    effects.expect("Send", { promptId: "p1" }),
    ...lost(),
    ...reloads(says(SESSION, { sessionUpdate: "user_message_chunk", content: { type: "text", text: FIRST }, messageId: "m-p1" }), effects.ignore("Held")),
    effects.expectNo("Send"),
    model((current) => {
      expect(current.outbox).toEqual([])
      expect(transcript(current).filter((item) => Array.isArray(item) && item[1] === FIRST)).toHaveLength(1)
    })
  )
})

test("held prompts go out in order, each once the turn before it ends", () => {
  chatStory(
    given(),
    ...selfReady(),
    ...lost(),
    sent("p1", FIRST),
    sent("p2", SECOND),
    effects.expectNo("Send"),
    waiting("m-p1", "m-p2"),
    ...reloads(),
    effects.expectExact([sendOf("p1", FIRST, 2)]),
    message({ type: "TurnStarted", key: SELF, channel: 2, sessionId: SESSION, promptId: "p1" }),
    effects.ignore("ScheduleFlush"),
    message({ type: "FlushDue" }),
    effects.none(),
    waiting("m-p2"),
    message({ type: "TurnEnded", key: SELF, channel: 2, sessionId: SESSION, promptId: "p1", stopReason: END_TURN, error: null }),
    effects.expectExact([{ type: "EndRun", sessionId: SESSION }, sendOf("p2", SECOND, 2)]),
    message({ type: "PromptAnswered", key: SELF, channel: 2, sessionId: SESSION, promptId: "p2", steer: false, queued: false, stopReason: END_TURN }),
    model((current) => expect(current.outbox).toEqual([])),
    effects.ignore("ScheduleFlush")
  )
})

test("a held prompt that a run of the server's own came before keeps the next one back until its own turn ends", () => {
  const own = { key: SELF, channel: 2, sessionId: SESSION, promptId: "resumed" }
  const first = { ...own, promptId: "p1" }
  chatStory(
    given(),
    ...selfReady(),
    ...lost(),
    sent("p1", FIRST),
    sent("p2", SECOND),
    ...reloads(),
    effects.expectExact([sendOf("p1", FIRST, 2)]),
    message({ type: "TurnStarted", ...own }),
    message({ type: "TurnEnded", ...own, stopReason: END_TURN, error: null }),
    message({ type: "TurnStarted", ...first }),
    effects.expectNo("Send"),
    waiting("m-p2"),
    message({ type: "PromptAnswered", ...first, steer: false, queued: false, stopReason: END_TURN }),
    effects.expect("Send", { promptId: "p2" }),
    effects.ignore("EndRun", "ScheduleFlush")
  )
})

test("a prompt the server refuses over a live socket is not kept", () => {
  chatStory(
    given(),
    ...selfReady(),
    sent("p1", FIRST),
    effects.expect("Send", { promptId: "p1" }),
    message({ type: "PromptFailed", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1", steer: false, queued: false, error: { message: "refused", code: -32603 } }),
    model((current) => expect(current.outbox).toEqual([]))
  )
})

test("Edit takes a waiting prompt back to the composer and Cancel drops it", () => {
  chatStory(
    given(),
    ...selfReady(),
    ...lost(),
    sent("p1", FIRST),
    sent("p2", SECOND),
    effects.ignore("StartTimer"),
    message({ type: "EditedHeld", messageId: "m-p1" }),
    effects.expectExact([{ type: "ReturnDraft", sessionId: SESSION, draft: DRAFT }]),
    message({ type: "CancelledHeld", messageId: "m-p2" }),
    effects.none(),
    model((current) => expect(current.outbox).toEqual([]))
  )
})

test("a prompt already out cannot be taken back", () => {
  chatStory(
    given(),
    ...selfReady(),
    sent("p1", FIRST),
    effects.expect("Send", { promptId: "p1" }),
    message({ type: "EditedHeld", messageId: "m-p1" }),
    message({ type: "CancelledHeld", messageId: "m-p1" }),
    effects.none(),
    model((current) => expect(current.outbox.map((entry) => entry.messageId)).toEqual(["m-p1"]))
  )
})

test("a prompt held while the socket was down whose saves fail as it goes out on the next socket is not kept, and its draft goes back", () => {
  chatStory(
    given(),
    ...selfReady(),
    ...lost(),
    sent("p1", FIRST),
    ...reloads(),
    effects.expectExact([sendOf("p1", FIRST, 2)]),
    unsaved(2),
    effects.expectExact([{ type: "ReturnDraft", sessionId: SESSION, draft: DRAFT }, { type: "ScheduleFlush" }]),
    model((current) => expect(current.outbox).toEqual([]))
  )
})

test.each<[string, string[], ChatStep[], ChatStep[], (number | null)[]]>([
  ["waits for the person, so the failure takes it back", [], [], [effects.expect("ReturnDraft", { draft: DRAFT }), effects.ignore("ScheduleFlush")], []],
  ["was taken back by the person, so the failure changes nothing more", [], [message({ type: "EditedHeld", messageId: "m-p1" }), effects.expect("ReturnDraft", { draft: DRAFT })], [effects.none()], []],
  ["went out again on the next socket, so the failure leaves that send alone", [PROMPT_RETRY_FEATURE], [effects.expectExact([sendOf("p1", FIRST, 2)])], [effects.none()], [2]],
])("a prompt whose saves failed after its socket dropped %s", (_, serverFeatures, meanwhile, then, sentOn) => {
  const final = chatStory(
    given({}, { serverFeatures }),
    ...selfReady(),
    sent("p1", FIRST),
    effects.expectExact([sendOf("p1", FIRST, 1)]),
    ...lost(),
    ...reloads(),
    ...meanwhile,
    unsaved(1),
    ...then
  )

  expect(final.outbox.map((entry) => entry.sentOn)).toEqual(sentOn)
})

test("a deleted session takes its waiting prompts with it", () => {
  chatStory(
    given(),
    ...selfReady(),
    ...lost(),
    sent("p1", FIRST),
    message({ type: "DeletedSession", sessionId: SESSION }),
    effects.ignore("CloseChat", "StartTimer"),
    model((current) => expect(current.outbox).toEqual([]))
  )
})
