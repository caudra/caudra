import { describe, expect, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import { CANCEL_FEATURE } from "@/acp/controls"
import type { StructuredEvent } from "@/acp/structured"
import { chatStory, chunk, effects, given, message, model, reconnects, replays, says, SELF, selfReady, SESSION, staysPut, loads, LOAD_SIDE_EFFECTS, type ChatStep } from "@/chat/machine/fixtures"
import type { ChatModel } from "@/chat/machine/model"
import { update } from "@/chat/machine/update"
import type { Prefill } from "@/chat/prefill"
import type { ChatSession } from "@/chat/types"
import { NO_CONTROLS } from "@/store/controls"

const RUN = 1
const PROMPT = "p1"
const TOTAL = 48_000
const CACHED = 8_000
const CHILD = "child-1"
const CHILD_SESSION = `${SESSION}/${CHILD}`
const CANCELLING = { sessionControls: { [SESSION]: { ...NO_CONTROLS, features: [CANCEL_FEATURE], runId: RUN } } }
const USAGE = { input_tokens: 1, output_tokens: 1, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 }

/** `event` as the server sends it on `sessionId`, heard at `now` where a test sets the clock. */
function told(event: StructuredEvent, sessionId = SESSION, now: number | null = null): ChatStep {
  return (run) => {
    const msg = { type: "ReceivedStructured" as const, key: SELF, channel: run.model.links[SELF]!.channel!, notification: { sessionId, runId: null, eventId: "e", event } }
    const updated = update(run.model, msg, run.world, now)
    run.model = updated.model
    run.pending.push(...updated.effects)
  }
}

function progress(processed: number, sessionId = SESSION, now: number | null = null, cache = 0): ChatStep {
  return told({ type: "prompt_progress", processed, total: TOTAL, cache }, sessionId, now)
}

const flushed: ChatStep[] = [message({ type: "FlushDue" }), effects.ignore("ScheduleFlush")]

function prefillOf(current: ChatModel): Prefill {
  return current.sessions[SESSION]!.prefill
}

function childPrefillOf(current: ChatModel): Prefill | undefined {
  return current.sessions[SESSION]!.childPrefill[CHILD]
}

function shows(processed: number | null): ChatStep {
  return model((current) => expect(prefillOf(current).progress?.processed ?? null).toBe(processed))
}

function turnStarts(): ChatStep[] {
  return [...selfReady(), message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: PROMPT })]
}

/** A turn whose request is a quarter read, a sixth of it from cache. */
function prefilling(): ChatStep[] {
  return [...turnStarts(), progress(TOTAL / 4, SESSION, null, CACHED), ...flushed, shows(TOTAL / 4)]
}

const turnEnds = (stopReason: string, error: string | null = null, promptId = PROMPT): ChatStep[] => [
  message({ type: "TurnEnded", key: SELF, channel: 1, sessionId: SESSION, promptId, stopReason, error }),
  effects.ignore("EndRun", "ScheduleFlush"),
]

const heardUpdate = (sessionUpdate: SessionUpdate): ChatStep[] => [says(SESSION, sessionUpdate), ...flushed]

describe("a session's prefill", () => {
  test("a progress frame shows the counts and the cached share", () => {
    const current = chatStory(given(), ...prefilling())

    expect(prefillOf(current).progress).toEqual({ processed: TOTAL / 4, total: TOTAL, cache: CACHED })
  })

  test("a frame changes the session's prefill and nothing else", () => {
    let before: ChatSession | undefined
    const after = chatStory(given(), ...prefilling(), model((current) => (before = current.sessions[SESSION])), progress(TOTAL / 2), ...flushed).sessions[SESSION]!
    const changed = (Object.keys(after) as (keyof ChatSession)[]).filter((key) => after[key] !== before![key])

    expect(changed).toEqual(["prefill"])
  })

  test("a frame's arrival time is what the rate is measured from", () => {
    const current = chatStory(given(), ...turnStarts(), progress(0, SESSION, 1_000), progress(TOTAL / 4, SESSION, 2_000), ...flushed)

    expect(prefillOf(current).rate.perSecond).toBe(TOTAL / 4)
  })

  test.each<[string, ChatStep[]]>([
    ["the provider read the whole prompt", [progress(TOTAL), ...flushed]],
    ["the reply's first text arrives", heardUpdate({ sessionUpdate: "agent_message_chunk", messageId: "m1", content: { type: "text", text: "Hi" } })],
    ["the first thinking arrives", heardUpdate({ sessionUpdate: "agent_thought_chunk", messageId: "m1", content: { type: "text", text: "Hmm" } })],
    ["the model starts writing a call", heardUpdate({ sessionUpdate: "tool_call", toolCallId: "c1", title: "c1" })],
    ["the server says a call is pending", [told({ type: "tool_pending", id: "c1", name: "shell" }), ...flushed]],
    ["the request completes", [told({ type: "turnUsage", usage: USAGE, costUsd: null, model: "m", provider: "p" }), ...flushed]],
    ["the stream resets for a retry", [told({ type: "retry", attempt: 1, message: "overloaded", delay_ms: 1_500 }), ...flushed]],
    ["compaction starts", [told({ type: "compacting" }), ...flushed]],
    ["compaction ends", [told({ type: "compaction_done" }), ...flushed]],
    ["the turn ends", turnEnds("end_turn")],
    ["the turn fails", turnEnds("end_turn", "The provider refused the request.")],
  ])("is gone once %s", (_name, steps) => {
    expect(prefillOf(chatStory(given(), ...prefilling(), ...steps)).progress).toBeNull()
  })

  test("stays when an earlier turn's end arrives late", () => {
    chatStory(given(), ...prefilling(), ...turnEnds("end_turn", null, "p0"), ...flushed, shows(TOTAL / 4))
  })

  test("is gone at once when the person presses stop, through a late frame, and after the stopped turn ends", () => {
    chatStory(
      given({}, CANCELLING),
      ...prefilling(),
      message({ type: "ClickedStop", sessionId: SESSION }),
      effects.ignore("CancelRun"),
      shows(null),
      progress(TOTAL / 2),
      ...flushed,
      shows(null),
      ...turnEnds("cancelled"),
      shows(null)
    )
  })

  test("stays hidden through a request that ends while the stop is pending", () => {
    chatStory(
      given({}, CANCELLING),
      ...prefilling(),
      message({ type: "ClickedStop", sessionId: SESSION }),
      effects.ignore("CancelRun"),
      told({ type: "turnUsage", usage: USAGE, costUsd: null, model: "m", provider: "p" }),
      progress(TOTAL / 2),
      ...flushed,
      shows(null)
    )
  })

  test.each<[string, ChatStep]>([
    ["the server stopped nothing", message({ type: "CancelAnswered", key: SELF, channel: 1, sessionId: SESSION, outcome: { status: "idle" } })],
    ["the stop fails", message({ type: "CancelFailed", key: SELF, channel: 1, sessionId: SESSION, error: { message: "closed" } })],
  ])("draws again from the next frame once %s", (_name, refused) => {
    chatStory(given({}, CANCELLING), ...prefilling(), message({ type: "ClickedStop", sessionId: SESSION }), effects.ignore("CancelRun"), refused, ...flushed, shows(null), progress(TOTAL / 2), ...flushed, shows(TOTAL / 2))
  })

  test("is gone after the session loads again", () => {
    chatStory(given(), ...prefilling(), ...reconnects(), staysPut(SESSION), effects.ignore("RefreshProjects"), loads(SESSION), effects.ignore(...LOAD_SIDE_EFFECTS), shows(null))
  })

  test("draws the request in flight after a load whose replay holds an answered reply", () => {
    chatStory(
      given(),
      ...prefilling(),
      ...reconnects(),
      staysPut(SESSION),
      effects.ignore("RefreshProjects"),
      ...replays(),
      loads(SESSION),
      effects.ignore(...LOAD_SIDE_EFFECTS),
      progress(TOTAL / 2),
      ...flushed,
      shows(TOTAL / 2)
    )
  })

  test("a refused stop after the reply began keeps a late frame hidden", () => {
    chatStory(
      given({}, CANCELLING),
      ...prefilling(),
      says(SESSION, chunk("agent_message_chunk", "Hi")),
      message({ type: "ClickedStop", sessionId: SESSION }),
      effects.ignore("CancelRun"),
      message({ type: "CancelFailed", key: SELF, channel: 1, sessionId: SESSION, error: { message: "closed" } }),
      progress(TOTAL / 2),
      ...flushed,
      shows(null)
    )
  })

  test("a late frame after the reply began shows nothing, and the next request's frames show again", () => {
    chatStory(
      given(),
      ...prefilling(),
      says(SESSION, chunk("agent_message_chunk", "Hi")),
      progress(TOTAL / 2),
      ...flushed,
      shows(null),
      told({ type: "turnUsage", usage: USAGE, costUsd: null, model: "m", provider: "p" }),
      progress(TOTAL / 3),
      ...flushed,
      shows(TOTAL / 3)
    )
  })

  test("a frame after the turn ended shows, as the goal check's request does, and its empty frame ends it", () => {
    chatStory(given(), ...prefilling(), ...turnEnds("end_turn"), progress(TOTAL / 2), ...flushed, shows(TOTAL / 2), told({ type: "prompt_progress", processed: 0, total: 0, cache: 0 }), ...flushed, shows(null))
  })

  test.each<[string, ChatStep[]]>([
    ["the person sends the next prompt", [message({ type: "SentPrompt", sessionId: SESSION, promptId: "p2", messageId: "m2", text: "next", content: [{ type: "text", text: "next" }] }), effects.ignore("Send", "ScheduleFlush")]],
    ["another tab's turn starts", [message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: "p2" }), ...flushed]],
  ])("a goal check's bar is gone once %s", (_name, steps) => {
    chatStory(given(), ...prefilling(), ...turnEnds("end_turn"), progress(TOTAL / 2), ...flushed, shows(TOTAL / 2), ...steps, shows(null))
  })
})

describe("a child's prefill", () => {
  const childReady: ChatStep[] = [...prefilling(), progress(TOTAL / 2, CHILD_SESSION), ...flushed]

  test("goes to the child's own key and leaves the parent's alone", () => {
    const current = chatStory(given(), ...childReady)

    expect(childPrefillOf(current)?.progress?.processed).toBe(TOTAL / 2)
    expect(prefillOf(current).progress?.processed).toBe(TOTAL / 4)
  })

  test("a frame changes the session's childPrefill and nothing else", () => {
    let before: ChatSession | undefined
    const after = chatStory(given(), ...childReady, model((current) => (before = current.sessions[SESSION])), progress(TOTAL / 2 + 1, CHILD_SESSION), ...flushed).sessions[SESSION]!
    const changed = (Object.keys(after) as (keyof ChatSession)[]).filter((key) => after[key] !== before![key])

    expect(changed).toEqual(["childPrefill"])
  })

  test.each<[string, ChatStep[]]>([
    ["its reply's first text arrives", [says(CHILD_SESSION, { sessionUpdate: "agent_message_chunk", messageId: "cm1", content: { type: "text", text: "Hi" } }), ...flushed]],
    ["the server says its call is pending", [told({ type: "tool_pending", id: "cc1", name: "shell" }, CHILD_SESSION), ...flushed]],
    ["its stream resets", [told({ type: "stream_reset", messageId: "cm1" }, CHILD_SESSION), ...flushed]],
    ["it ends", [message({ type: "ReceivedSubagent", key: SELF, channel: 1, report: { sessionId: SESSION, subagentId: CHILD, state: "completed" } }), ...flushed]],
    ["the person stops it", [message({ type: "StoppingChild", sessionId: SESSION, subagentId: CHILD, stopping: true }), ...flushed]],
  ])("is gone once %s", (_name, steps) => {
    const current = chatStory(given(), ...childReady, ...steps, effects.ignore("ListTasks", "ReadChildPage"))

    expect(childPrefillOf(current)?.progress ?? null).toBeNull()
    expect(prefillOf(current).progress?.processed).toBe(TOTAL / 4)
  })

  const stopsChild = (stopping: boolean): ChatStep[] => [message({ type: "StoppingChild", sessionId: SESSION, subagentId: CHILD, stopping }), ...flushed]
  const childShows = (processed: number | null): ChatStep => model((current) => expect(childPrefillOf(current)?.progress?.processed ?? null).toBe(processed))

  test("ignores a late frame once the person stops it", () => {
    chatStory(given(), ...childReady, ...stopsChild(true), progress(TOTAL / 2 + 1, CHILD_SESSION), ...flushed, childShows(null))
  })

  test("draws again from the next frame once its stop is refused", () => {
    chatStory(given(), ...childReady, ...stopsChild(true), ...stopsChild(false), childShows(null), progress(TOTAL / 2 + 1, CHILD_SESSION), ...flushed, childShows(TOTAL / 2 + 1))
  })

  test("stays hidden through a request that ends while its stop is pending", () => {
    const ends = told({ type: "turnUsage", usage: USAGE, costUsd: null, model: "m", provider: "p" }, CHILD_SESSION)
    chatStory(given(), ...childReady, ...stopsChild(true), ends, progress(TOTAL / 2 + 1, CHILD_SESSION), ...flushed, childShows(null))
  })

  test("takes no late frame once it ended", () => {
    const current = chatStory(
      given(),
      ...childReady,
      message({ type: "ReceivedSubagent", key: SELF, channel: 1, report: { sessionId: SESSION, subagentId: CHILD, state: "completed" } }),
      ...flushed,
      progress(TOTAL / 2 + 1, CHILD_SESSION),
      ...flushed,
      effects.ignore("ListTasks", "ReadChildPage")
    )

    expect(Object.hasOwn(current.sessions[SESSION]!.childPrefill, CHILD)).toBe(false)
  })

  test("a refused stop after its reply began keeps a late frame hidden", () => {
    const replied = [says(CHILD_SESSION, { sessionUpdate: "agent_message_chunk", messageId: "cm1", content: { type: "text", text: "Hi" } }), ...flushed]
    chatStory(given(), ...childReady, ...replied, ...stopsChild(true), ...stopsChild(false), progress(TOTAL / 2 + 1, CHILD_SESSION), ...flushed, childShows(null))
  })

  test.each<[string, ChatStep[]]>([
    ["it ends", [message({ type: "ReceivedSubagent", key: SELF, channel: 1, report: { sessionId: SESSION, subagentId: CHILD, state: "completed" } }), ...flushed]],
    ["the session loads again", [...reconnects(), staysPut(SESSION), effects.ignore("RefreshProjects"), loads(SESSION), effects.ignore(...LOAD_SIDE_EFFECTS)]],
  ])("drops its key once %s", (_name, steps) => {
    const current = chatStory(given(), ...childReady, ...steps, effects.ignore("ListTasks", "ReadChildPage"))

    expect(Object.hasOwn(current.sessions[SESSION]!.childPrefill, CHILD)).toBe(false)
  })
})
