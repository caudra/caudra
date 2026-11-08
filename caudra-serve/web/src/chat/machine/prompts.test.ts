import { expect, test } from "bun:test"
import type { ContentBlock } from "@agentclientprotocol/sdk"

import { CANCEL_FEATURE, CANCEL_STALE_TEXT } from "@/acp/controls"
import { TRY_AGAIN, tryAgainDelay } from "@/chat/machine/loads"
import { NO_CONTROLS } from "@/store/controls"
import {
  chatStory,
  DIR,
  DROPPED_CLOSE,
  effects,
  given,
  LOAD_SIDE_EFFECTS,
  loads,
  message,
  model,
  opens,
  SELF,
  selfReady,
  SESSION,
  type ChatStep,
} from "@/chat/machine/fixtures"

const OLD_RUN = 1
const NEW_RUN = 2
const STEER = "Use the other branch."
const FIRST = "Fix the build."
const SECOND = "Now the tests."
const NEW_SESSION = "s-new"
const START = "start-1"
const CANCELLING = { sessionControls: { [SESSION]: { ...NO_CONTROLS, features: [CANCEL_FEATURE], runId: OLD_RUN } } }

function content(text: string): ContentBlock[] {
  return [{ type: "text", text }]
}

function sent(promptId: string, text: string): ChatStep {
  return message({ type: "SentPrompt", sessionId: SESSION, promptId, messageId: `m-${promptId}`, text, content: content(text) })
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
    loads(SESSION),
    effects.expectNo("Load"),
    effects.ignore(...LOAD_SIDE_EFFECTS)
  )

  expect(final.sessions[SESSION]!.items.flatMap((item) => ("text" in item ? [item.text] : []))).toEqual([CANCEL_STALE_TEXT])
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
    effects.expectExact([{ type: "EndRun", sessionId: SESSION }, { type: "ScheduleFlush" }]),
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
      items = current.sessions[SESSION]!.items.length
    }),
    sent("p1", STEER),
    effects.expectExact([
      { type: "Send", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1", messageId: "m-p1", content: content(STEER), steer: true },
    ]),
    model((current) => {
      expect(current.sessions[SESSION]!.items).toHaveLength(items)
      expect(current.sent["m-p1"]).toBe(true)
      expect(current.queued).toBeNull()
    }),
    turnOf("p0")
  )
})

test("a new session the instance cannot start yet is asked for again, then shows", () => {
  chatStory(
    given(),
    message({ type: "StartedNewSession", request: START, cwd: DIR, node: SELF }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    effects.resolve("NewSession", ({ channel }) => ({ type: "NewSessionFailed", request: START, channel, error: { code: TRY_AGAIN, message: "busy" } })),
    effects.resolve("StartTimer", ({ then }) => then, { id: `start:${START}`, ms: tryAgainDelay(1) }),
    effects.resolve("NewSession", () => ({ type: "NewSessionAnswered", request: START, sessionId: NEW_SESSION, configOptions: [], meta: undefined }), { cwd: DIR }),
    effects.expectExact([
      { type: "ReceiveSessionMeta", sessionId: NEW_SESSION, meta: undefined },
      { type: "WriteRoute", sessionId: NEW_SESSION },
      { type: "RefreshProjects", cwd: DIR, node: SELF },
      { type: "Done", request: START },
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
    message({ type: "StartedNewSession", request: START, cwd: DIR, node: SELF }),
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

test("an option changed on a session that is not ready is done at once", () => {
  chatStory(
    given(),
    message({ type: "ChangedOption", request: "option-1", sessionId: SESSION, configId: "model", value: "fast" }),
    effects.expectExact([{ type: "Done", request: "option-1" }])
  )
})
