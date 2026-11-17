import { describe, expect, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import type { StructuredEvent } from "@/acp/structured"
import { chatStory, effects, given, message, model, says, SELF, selfReady, SESSION, type ChatStep } from "@/chat/machine/fixtures"
import type { ChatModel } from "@/chat/machine/model"
import { isStreaming } from "@/chat/streaming"

const RUN = 1
const PROMPT = "p1"
const NEXT_PROMPT = "p2"
const MESSAGE = "m1"
const NEXT_MESSAGE = "m2"
const CHILD = "child-1"
const CHILD_SESSION = `${SESSION}/${CHILD}`
const TOOK_MS = 9_700
const USAGE = { input_tokens: 1, output_tokens: 1, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 }
const THOUGHT_RUN = ":thought:"

const flushed: ChatStep[] = [message({ type: "FlushDue" }), effects.ignore("ScheduleFlush", "ReadChildPage")]

const thoughtKey = (part = 0, messageId = MESSAGE) => `thought:${messageId}${THOUGHT_RUN}${part}`
const replyKey = (messageId = MESSAGE) => `agent:${messageId}`

function heard(update: SessionUpdate, sessionId = SESSION): ChatStep[] {
  return [says(sessionId, update), ...flushed]
}

function told(event: StructuredEvent, sessionId = SESSION): ChatStep[] {
  return [(run) => message({ type: "ReceivedStructured", key: SELF, channel: run.model.links[SELF]!.channel!, notification: { sessionId, runId: RUN, eventId: "e", event } })(run), ...flushed]
}

const thinks = (text: string, part = 0, sessionId = SESSION, messageId = MESSAGE) =>
  heard({ sessionUpdate: "agent_thought_chunk", messageId: `${messageId}${THOUGHT_RUN}${part}`, content: { type: "text", text } }, sessionId)
const replies = (text: string, sessionId = SESSION, messageId = MESSAGE) => heard({ sessionUpdate: "agent_message_chunk", messageId, content: { type: "text", text } }, sessionId)
const calls = (id: string, sessionId = SESSION) => heard({ sessionUpdate: "tool_call", toolCallId: id, title: "Read the fixture", status: "in_progress" }, sessionId)
const thoughtEnds = (sessionId = SESSION, messageId = MESSAGE) => told({ type: "thinkingDuration", messageId, durationMs: TOOK_MS }, sessionId)
const requestEnds = (sessionId = SESSION) => told({ type: "turnUsage", usage: USAGE, costUsd: null, model: "m", provider: "p" }, sessionId)

function turnStarts(promptId = PROMPT): ChatStep[] {
  return [(run) => message({ type: "TurnStarted", key: SELF, channel: run.model.links[SELF]!.channel!, sessionId: SESSION, promptId })(run), ...flushed]
}

function turnEnds(promptId = PROMPT): ChatStep[] {
  return [(run) => message({ type: "TurnEnded", key: SELF, channel: run.model.links[SELF]!.channel!, sessionId: SESSION, promptId, stopReason: "end_turn", error: null })(run), effects.ignore("EndRun"), ...flushed]
}

function prompted(text: string, messageId: string): ChatStep[] {
  return heard({ sessionUpdate: "user_message_chunk", messageId, content: { type: "text", text } })
}

function childReports(state: "working" | "completed"): ChatStep[] {
  const spawned = state === "working" ? { label: "Find the callers", childSessionId: CHILD_SESSION } : {}
  return [(run) => message({ type: "ReceivedSubagent", key: SELF, channel: run.model.links[SELF]!.channel!, report: { sessionId: SESSION, subagentId: CHILD, state, ...spawned } })(run), ...flushed]
}

/** Of `keys`, the session's timeline draws exactly `shown` as still being written: it runs while the session's turn does. */
function live(keys: string[], ...shown: string[]): ChatStep {
  return model((current: ChatModel) => {
    const session = current.sessions[SESSION]!
    expect(keys.filter((key) => session.turn !== null && isStreaming(session, key))).toEqual(shown)
  })
}

/** The same for the child's own conversation, which runs while the child works. */
function childLive(keys: string[], ...shown: string[]): ChatStep {
  return model((current: ChatModel) => {
    const session = current.sessions[SESSION]!
    const working = session.subagents.find((row) => row.id === CHILD)?.state === "working"
    const transcript = session.childConversations[CHILD]!.shown
    expect(keys.filter((key) => working && isStreaming(transcript, key))).toEqual(shown)
  })
}

describe("a thought is drawn as still being written", () => {
  const ONE = [thoughtKey()]

  test("while its turn runs and nothing the model wrote follows it", () => {
    chatStory(given(), ...selfReady(), ...turnStarts(), ...thinks("Reading the fixture"), live(ONE, thoughtKey()), ...thinks(" first."), live(ONE, thoughtKey()))
  })

  test("past what the model did not write: a request's usage, a notice", () => {
    chatStory(
      given(),
      ...selfReady(),
      ...turnStarts(),
      ...calls("first"),
      ...requestEnds(),
      ...thinks("The fixture said hello", 0, SESSION, NEXT_MESSAGE),
      ...told({ type: "task_guidance_queued", task_id: "t1", id: 1, text: "Look again", interrupt: false, superseded: null }),
      live([thoughtKey(0, NEXT_MESSAGE)], thoughtKey(0, NEXT_MESSAGE))
    )
  })

  test("until the server says how long it took, even with nothing after it yet", () => {
    chatStory(given(), ...selfReady(), ...turnStarts(), ...thinks("Reading the fixture"), ...thoughtEnds(), live(ONE))
  })

  test("until a reply follows it, which is then written in its place", () => {
    const keys = [thoughtKey(), replyKey()]
    chatStory(given(), ...selfReady(), ...turnStarts(), ...thinks("Reading the fixture"), ...replies("Reading"), live(keys, replyKey()))
  })

  test("until a call follows it", () => {
    chatStory(given(), ...selfReady(), ...turnStarts(), ...thinks("Reading the fixture"), ...calls("read"), live(ONE))
  })

  test("until its turn ends", () => {
    chatStory(given(), ...selfReady(), ...turnStarts(), ...thinks("Reading the fixture"), live(ONE, thoughtKey()), ...turnEnds(), live(ONE))
  })

  test("each part of a reasoning on its own: the first ends as the next starts", () => {
    const keys = [thoughtKey(0), thoughtKey(1)]
    chatStory(
      given(),
      ...selfReady(),
      ...turnStarts(),
      ...thinks("**Reading**\n\nThe fixture.", 0),
      live(keys, thoughtKey(0)),
      ...thoughtEnds(),
      live(keys),
      ...thinks("**Searching**\n\nIts callers.", 1),
      live(keys, thoughtKey(1)),
      model((current) => expect(current.sessions[SESSION]!.entities[thoughtKey(0)]).toMatchObject({ durationMs: TOOK_MS })),
      ...thoughtEnds(),
      live(keys)
    )
  })

  test("never for a thought an earlier turn ended on, once another prompt starts a turn", () => {
    chatStory(
      given(),
      ...selfReady(),
      ...prompted("Read the fixture", "u1"),
      ...thinks("Reading the fixture"),
      ...turnStarts(NEXT_PROMPT),
      ...prompted("Now search it", "u2"),
      live(ONE)
    )
  })

  test("in a child's conversation while the child works", () => {
    chatStory(
      given(),
      ...selfReady(),
      ...childReports("working"),
      ...thinks("Finding the callers", 0, CHILD_SESSION),
      childLive(ONE, thoughtKey()),
      ...requestEnds(CHILD_SESSION),
      childLive(ONE, thoughtKey()),
      ...replies("Found two.", CHILD_SESSION),
      childLive([thoughtKey(), replyKey()], replyKey()),
      ...childReports("completed"),
      childLive([thoughtKey(), replyKey()])
    )
  })
})
