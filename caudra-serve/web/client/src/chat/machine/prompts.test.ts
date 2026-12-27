import { expect, test } from "bun:test"
import type { ContentBlock } from "@agentclientprotocol/sdk"

import { CANCEL_FEATURE, CANCEL_STALE_TEXT, OPTION_APPLIED, OPTION_UNAVAILABLE, PLAN_CHOICE_FEATURE } from "@/acp/controls"
import { MODE_PLAN, type StartMode } from "@/acp/wire"
import { TRY_AGAIN, TRY_AGAIN_ATTEMPTS, tryAgainDelay } from "@/chat/machine/loads"
import { notSentText } from "@/chat/machine/prompts"
import type { Draft } from "@/composer/draft"
import { NO_CONTROLS } from "@/store/controls"
import {
  chatStory,
  chunk,
  DIR,
  DROPPED_CLOSE,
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
  transcript,
  type ChatStep,
} from "@/chat/machine/fixtures"
import { itemsOf } from "@/chat/reducer"
import { CLIENT } from "@/test/spaces"

const OLD_RUN = 1
const NEW_RUN = 2
const STEER = "Use the other branch."
const FIRST = "Fix the build."
const SECOND = "Now the tests."
const NEW_SESSION = "s-new"
const START = "start-1"
const CHOSEN_MODEL = "local/qwen"
const BUSY = "busy starting other sessions"
const QUEUED = "queued"
const QUEUED_ID = "m-queued"
const END_TURN = "end_turn"
const REPLY = "The build passes."
const CANCELLING = { sessionControls: { [SESSION]: { ...NO_CONTROLS, features: [CANCEL_FEATURE], runId: OLD_RUN } } }
const OPTION_REQUEST = "option-1"
const OPTION_ID = "model"
const OPTION_VALUE = "fast"
const REFUSED = "That model is not available here."
const UNSAVED = "budget.xlsx changed on disk since it was opened"
const changedOption = message({ type: "ChangedOption", request: OPTION_REQUEST, sessionId: SESSION, configId: OPTION_ID, value: OPTION_VALUE })

function content(text: string): ContentBlock[] {
  return [{ type: "text", text }]
}

function draftOf(text: string): Draft {
  return { text, attachments: [] }
}

function sent(promptId: string, text: string): ChatStep {
  return message({ type: "SentPrompt", sessionId: SESSION, promptId, messageId: `m-${promptId}`, text, content: content(text) })
}

const busy = effects.resolve("NewSession", ({ channel }) => ({ type: "NewSessionFailed", request: START, channel, error: { code: TRY_AGAIN, message: BUSY } }))

/** A new session the server refused as busy every time it was asked for. */
function gaveUp(): ChatStep[] {
  return [
    message({ type: "StartedNewSession", request: START, cwd: DIR, node: SELF, placement: "tab" }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    ...Array.from({ length: TRY_AGAIN_ATTEMPTS - 1 }, (_, index) => [busy, effects.resolve("StartTimer", ({ then }) => then, { ms: tryAgainDelay(index + 1) })]).flat(),
    busy,
    effects.expectExact([{ type: "Done", request: START }]),
  ]
}

function turnOf(promptId: string | null): ChatStep {
  return model((current) => expect(current.sessions[SESSION]!.turn?.promptId ?? null).toBe(promptId))
}

test("a stop crossed by a boundary into a newer run names the old run, loads once, and says the run had ended", () => {
  const final = chatStory(
    given({}, CANCELLING),
    ...selfReady(),
    message({ type: "ClickedStop", sessionId: SESSION }),
    effects.expectExact([{ type: "CancelRun", key: SELF, channel: 1, sessionId: SESSION, runId: OLD_RUN }]),
    message({ type: "BoundaryCrossed", key: SELF, channel: 1, sessionId: SESSION, runId: NEW_RUN }),
    effects.expect("SeeRun", { sessionId: SESSION, runId: NEW_RUN }),
    effects.ignore("RefreshProjects"),
    message({ type: "CancelAnswered", key: SELF, channel: 1, sessionId: SESSION, outcome: { status: "stale", currentRunId: NEW_RUN } }),
    effects.expect("Held", { sessionId: SESSION, count: 1 }),
    effects.expect("Held", { sessionId: SESSION, count: 2 }),
    loads(SESSION),
    effects.expectNo("Load"),
    effects.ignore(...LOAD_SIDE_EFFECTS)
  )

  expect(itemsOf(final.sessions[SESSION]!).flatMap((item) => ("text" in item ? [item.text] : []))).toEqual([CANCEL_STALE_TEXT])
})

test("a stop on a host without fenced cancel cancels the turn", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "ClickedStop", sessionId: SESSION }),
    effects.expectExact([{ type: "CancelTurn", key: SELF, channel: 1, sessionId: SESSION }])
  )
})

test("a cancel that fails because its socket dropped shows no error", () => {
  chatStory(
    given({}, CANCELLING),
    ...selfReady(),
    message({ type: "ClickedStop", sessionId: SESSION }),
    effects.ignore("CancelRun"),
    message({ type: "SocketClosed", key: SELF, channel: 1, code: DROPPED_CLOSE }),
    effects.ignore(),
    message({ type: "CancelFailed", key: SELF, channel: 1, sessionId: SESSION, error: { message: "closed" } }),
    effects.none(),
    model((current) => expect(current.chatError).toBeNull())
  )
})

test("a turn's late end for an earlier prompt leaves the newer turn running", () => {
  chatStory(
    given(),
    ...selfReady(),
    sent("p1", FIRST),
    effects.expect("Send", { promptId: "p1", steer: false }),
    message({ type: "PromptAnswered", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1", steer: false, queued: false, stopReason: "end_turn" }),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    turnOf(null),
    sent("p2", SECOND),
    effects.expect("Send", { promptId: "p2", steer: false }),
    message({ type: "TurnEnded", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1", stopReason: "end_turn", error: null }),
    effects.expectExact([{ type: "EndRun", sessionId: SESSION }]),
    message({ type: "FlushDue" }),
    turnOf("p2")
  )
})

test("a prompt during a turn steers it, showing nothing until the server echoes it", () => {
  let items = 0
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: "p0" }),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    model((current) => {
      items = itemsOf(current.sessions[SESSION]!).length
    }),
    sent("p1", STEER),
    effects.expectExact([
      { type: "Send", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1", messageId: "m-p1", content: content(STEER), steer: true, draft: draftOf(STEER) },
    ]),
    model((current) => {
      expect(itemsOf(current.sessions[SESSION]!)).toHaveLength(items)
      expect(current.sent["m-p1"]).toBe(true)
      expect(current.queued).toBeNull()
    }),
    turnOf("p0")
  )
})

test("a new session the instance cannot start yet is asked for again in its space, then shows", () => {
  chatStory(
    given(),
    message({ type: "StartedNewSession", request: START, cwd: DIR, node: SELF, placement: "tab", space: CLIENT }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    effects.resolve("NewSession", ({ channel }) => ({ type: "NewSessionFailed", request: START, channel, error: { code: TRY_AGAIN, message: "busy" } })),
    effects.resolve("StartTimer", ({ then }) => then, { id: `start:${START}`, ms: tryAgainDelay(1) }),
    effects.resolve("NewSession", () => ({ type: "NewSessionAnswered", request: START, sessionId: NEW_SESSION, configOptions: [], meta: undefined }), { cwd: DIR, space: CLIENT }),
    effects.expectExact([
      { type: "ReceiveSessionMeta", sessionId: NEW_SESSION, meta: undefined },
      { type: "ShowSession", sessionId: NEW_SESSION, placement: "tab" },
      { type: "RefreshProjects", cwd: DIR, node: SELF },
      { type: "Done", request: START, session: NEW_SESSION },
    ]),
    model((current) => {
      expect(current.activeSessionId).toBe(NEW_SESSION)
      expect(current.sessions[NEW_SESSION]!.readiness).toBe("ready")
      expect(current.starts).toEqual({})
    })
  )
})

test("a new session waiting to be asked for again is asked on the next socket when this one drops", () => {
  chatStory(
    given(),
    message({ type: "StartedNewSession", request: START, cwd: DIR, node: SELF, placement: "tab" }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    effects.resolve("NewSession", ({ channel }) => ({ type: "NewSessionFailed", request: START, channel, error: { code: TRY_AGAIN, message: "busy" } })),
    effects.expect("StartTimer", { id: `start:${START}` }),
    message({ type: "SocketClosed", key: SELF, channel: 1, code: DROPPED_CLOSE }),
    effects.expect("CancelTimer", { id: `start:${START}` }),
    effects.ignore("AbortDirectories"),
    effects.resolve("StartTimer", ({ then }) => then, { id: `retry:${SELF}` }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    effects.expectExact([{ type: "NewSession", key: SELF, channel: 2, request: START, cwd: DIR }])
  )
})

test("an option changed on a session that is not ready is done at once as unavailable", () => {
  chatStory(
    given(),
    changedOption,
    effects.expectExact([{ type: "Done", request: OPTION_REQUEST, option: OPTION_UNAVAILABLE }])
  )
})

test("an option the session applies is done as applied", () => {
  chatStory(
    given(),
    ...selfReady(),
    changedOption,
    effects.resolve("SetOption", () => ({ type: "OptionAnswered", request: OPTION_REQUEST, sessionId: SESSION, configOptions: [], meta: undefined }), {
      configId: OPTION_ID,
      value: OPTION_VALUE,
    }),
    effects.expect("Done", { request: OPTION_REQUEST, option: OPTION_APPLIED }),
    effects.ignore()
  )
})

test("an option the session refuses is done as refused in its words, and still shows as the chat error", () => {
  chatStory(
    given(),
    ...selfReady(),
    changedOption,
    effects.resolve("SetOption", () => ({ type: "OptionFailed", request: OPTION_REQUEST, error: { message: REFUSED } })),
    effects.expectExact([{ type: "Done", request: OPTION_REQUEST, option: { status: "refused", reason: REFUSED } }]),
    model((current) => expect(current.chatError).toBe(REFUSED))
  )
})

test.each<[string, { model?: string; mode?: StartMode }]>([
  ["the server's defaults", {}],
  ["the chosen model", { model: CHOSEN_MODEL }],
  ["the chosen mode", { mode: MODE_PLAN }],
])("a new session opens on %s", (_, chosen) => {
  chatStory(
    given(),
    message({ type: "StartedNewSession", request: START, cwd: DIR, node: SELF, placement: "tab", ...chosen }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    effects.expectExact([{ type: "NewSession", key: SELF, channel: 1, request: START, cwd: DIR, ...chosen }])
  )
})

test("a new session the server is too busy to start opens once it can, waiting longer each time", () => {
  chatStory(
    given(),
    message({ type: "StartedNewSession", request: START, cwd: DIR, node: SELF, placement: "tab" }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    ...[1, 2].flatMap((attempt) => [busy, effects.resolve("StartTimer", ({ then }) => then, { ms: tryAgainDelay(attempt) })]),
    effects.resolve("NewSession", () => ({ type: "NewSessionAnswered", request: START, sessionId: NEW_SESSION, configOptions: [], meta: undefined })),
    effects.expect("Done", { request: START }),
    effects.ignore("ReceiveSessionMeta", "ShowSession", "RefreshProjects"),
    model((current) => {
      expect(current).toMatchObject({ activeSessionId: NEW_SESSION, chatError: null })
      expect(current.sessions[NEW_SESSION]!.readiness).toBe("ready")
    })
  )
})

test("a new session refused every time gives up after its last attempt and says why", () => {
  chatStory(
    given(),
    ...gaveUp(),
    model((current) => expect(current).toMatchObject({ activeSessionId: null, chatError: BUSY, sessions: {}, starts: {} }))
  )
})

test("a new session that could not start stops saying why once a session opens", () => {
  chatStory(
    given(),
    ...gaveUp(),
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null }, placement: "retarget" }),
    effects.expect("ShowSession"),
    model((current) => expect(current.chatError).toBeNull()),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => {
      expect(current.sessions[SESSION]!.readiness).toBe("ready")
      expect(current.chatError).toBeNull()
    })
  )
})

test("the originating tab shows sent images before the server replays the prompt", () => {
  const image = { type: "image" as const, mimeType: "image/png", data: "aGVsbG8=" }
  const sentContent: ContentBlock[] = [...content(FIRST), image]
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "SentPrompt", sessionId: SESSION, promptId: "p1", messageId: "m-p1", text: FIRST, content: sentContent }),
    effects.expectExact([{ type: "Send", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1", messageId: "m-p1", content: sentContent, steer: false, draft: draftOf(FIRST) }]),
    model((current) =>
      expect(itemsOf(current.sessions[SESSION]!)[0]).toMatchObject({
        type: "message",
        role: "user",
        text: FIRST,
        media: [{ kind: "image", title: "Attached image", source: { type: "base64", media_type: image.mimeType, data: image.data } }],
      })
    )
  )
})

test("a prompt queued as the turn ends shows the session busy while its own turn runs", () => {
  chatStory(
    given(),
    ...selfReady(),
    sent("p1", FIRST),
    effects.expect("Send", { promptId: "p1" }),
    message({ type: "QueuedPrompt", sessionId: SESSION, messageId: QUEUED_ID, content: content(QUEUED), delivery: "queue" }),
    effects.expectExact([
      { type: "Send", key: SELF, channel: 1, sessionId: SESSION, promptId: QUEUED_ID, messageId: QUEUED_ID, content: content(QUEUED), steer: false, draft: draftOf(QUEUED), delivery: "queue" },
    ]),
    message({ type: "PromptAnswered", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1", steer: false, queued: false, stopReason: END_TURN }),
    message({ type: "FlushDue" }),
    turnOf(null),
    message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: QUEUED_ID }),
    says(SESSION, chunk("user_message_chunk", QUEUED)),
    message({ type: "FlushDue" }),
    model((current) => expect(transcript(current)).toContainEqual(["user", QUEUED])),
    turnOf(QUEUED_ID),
    message({ type: "TurnEnded", key: SELF, channel: 1, sessionId: SESSION, promptId: QUEUED_ID, stopReason: END_TURN, error: null }),
    effects.expect("EndRun", { sessionId: SESSION }),
    message({ type: "FlushDue" }),
    turnOf(null),
    effects.ignore("ScheduleFlush")
  )
})

test.each([
  ["after its prompt is answered starts a turn of its own", true],
  ["while only its reply has streamed steers the turn", false],
])("a prompt sent %s", (_, answered) => {
  const answer = message({ type: "PromptAnswered", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1", steer: false, queued: false, stopReason: END_TURN })
  chatStory(
    given(),
    ...selfReady(),
    sent("p1", FIRST),
    effects.expect("Send", { promptId: "p1", steer: false }),
    says(SESSION, chunk("agent_message_chunk", REPLY)),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    model((current) => expect(transcript(current)).toContainEqual(["agent", REPLY])),
    turnOf("p1"),
    ...(answered ? [answer, effects.ignore("ScheduleFlush"), message({ type: "FlushDue" }), turnOf(null)] : []),
    sent("p2", SECOND),
    effects.expect("Send", { promptId: "p2", steer: !answered })
  )
})

test("a prompt sent while a turn runs steers it and shows once the server echoes it", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: "p0" }),
    message({ type: "FlushDue" }),
    sent("p1", STEER),
    effects.expect("Send", { promptId: "p1", steer: true }),
    model((current) => expect(transcript(current)).not.toContainEqual(["user", STEER])),
    says(SESSION, chunk("user_message_chunk", STEER)),
    message({ type: "FlushDue" }),
    model((current) => expect(transcript(current)).toContainEqual(["user", STEER])),
    effects.ignore("ScheduleFlush")
  )
})

test.each([
  ["a prompt takes back the prompt and the turn it showed", "prompt"],
  ["a steer leaves the running turn as it was", "steer"],
  ["a queued prompt leaves the running turn as it was", "queued"],
] as const)("%s when a save it waited for fails, puts its draft back in the composer, keeps nothing to send, and says why", (_, kind) => {
  const running = kind !== "prompt"
  const [promptId, messageId, text] = kind === "queued" ? [QUEUED_ID, QUEUED_ID, QUEUED] : ["p1", "m-p1", kind === "steer" ? STEER : FIRST]
  const final = chatStory(
    given({}, { sessionControls: { [SESSION]: { ...NO_CONTROLS, features: [PLAN_CHOICE_FEATURE] } } }),
    ...selfReady(),
    ...(running ? [message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: "p0" }), message({ type: "FlushDue" }), effects.ignore("ScheduleFlush")] : []),
    kind === "queued" ? message({ type: "QueuedPrompt", sessionId: SESSION, messageId, content: content(text), delivery: "queue" }) : sent(promptId, text),
    effects.expect("Send", { promptId, steer: kind === "steer" }),
    model((current) => expect(Object.keys(current.outgoing)).toEqual([promptId])),
    message({ type: "PromptPreparationFailed", key: SELF, channel: 1, sessionId: SESSION, promptId, messageId, steer: kind === "steer", queued: kind === "queued", draft: draftOf(text), reason: UNSAVED }),
    effects.expectExact([{ type: "ReturnDraft", sessionId: SESSION, draft: draftOf(text) }, { type: "ScheduleFlush" }]),
    message({ type: "FlushDue" })
  )

  expect(itemsOf(final.sessions[SESSION]!).map((item) => (item.type === "notice" ? [item.text, item.ended] : item.type))).toEqual([[notSentText(UNSAVED), "error"]])
  expect(final.sessions[SESSION]!.turn?.promptId ?? null).toBe(running ? "p0" : null)
  expect(final.outbox).toEqual([])
  expect(final.outgoing).toEqual({})
  expect(final.chatError).toBeNull()
})

test.each([
  ["whose sign-in a provider refused names the account", { signInRefused: { account: { provider: "anthropic", name: "work", renewable: true } } }],
  ["that a limit refused names the limit", { limitRefused: { refusal: "paused", by: { space: { id: "spc_release", name: "Release" } } } }],
] as const)("a turn %s on its error, in the tab that sent the prompt and in every other", (_name, refused) => {
  const ends = [
    message({ type: "PromptFailed", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1", steer: false, queued: false, error: { message: REFUSED, ...refused } }),
    message({ type: "TurnEnded", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1", stopReason: null, error: REFUSED, ...refused }),
  ]
  for (const ended of ends) {
    chatStory(
      given(),
      ...selfReady(),
      message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1" }),
      ended,
      effects.ignore("ScheduleFlush", "EndRun"),
      model((current) => expect(itemsOf(current.sessions[SESSION]!).at(-1)).toMatchObject({ type: "notice", text: REFUSED, ended: "error", ...refused }))
    )
  }
})
