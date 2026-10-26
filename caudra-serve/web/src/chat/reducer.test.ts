import { expect, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import { emptySession, reduce } from "@/chat/reducer"
import type { ChatEvent, ChatSession, ToolItem } from "@/chat/types"

const SESSION = "s1"
const DIR = "/proj"
const PROMPT = "p1"
const OTHER_PROMPT = "p2"
const STOPPED_TEXT = "Stopped."

function chunk(messageId: string, text: string): ChatEvent {
  const update: SessionUpdate = {
    sessionUpdate: "agent_message_chunk",
    messageId,
    content: { type: "text", text },
  }
  return { type: "update", update }
}

test("chunks of one message join, and another message starts its own", () => {
  const session = reduce(emptySession(SESSION, DIR), [chunk("m1", "Hel"), chunk("m1", "lo"), chunk("m2", "Bye")])

  expect(session.items.map((item) => (item.type === "message" ? item.text : ""))).toEqual(["Hello", "Bye"])
})

test("a turn ends only for its own prompt, and a cancelled one says so", () => {
  const running = reduce(emptySession(SESSION, DIR), [
    { type: "prompt-sent", promptId: PROMPT, text: "hi", steer: false },
  ])

  const stale = reduce(running, [{ type: "turn-ended", promptId: OTHER_PROMPT, stopReason: "end_turn", error: null }])
  const ended = reduce(running, [{ type: "turn-ended", promptId: PROMPT, stopReason: "cancelled", error: null }])

  expect(stale.turn).toEqual({ promptId: PROMPT })
  expect(ended.turn).toBeNull()
  expect(ended.items.at(-1)).toMatchObject({ type: "notice", text: STOPPED_TEXT })
})

function toolCall(toolCallId: string, subagentId: string | null = null): ChatEvent {
  const update: SessionUpdate = {
    sessionUpdate: "tool_call",
    toolCallId,
    title: toolCallId,
    status: "in_progress",
    ...(subagentId === null ? {} : { _meta: { caudra: { subagentId } } }),
  }
  return { type: "update", update }
}

function toolDone(toolCallId: string): ChatEvent {
  return { type: "update", update: { sessionUpdate: "tool_call_update", toolCallId, status: "completed" } }
}

const statuses = (session: ChatSession) =>
  session.items.filter((item): item is ToolItem => item.type === "tool").map((item) => [item.id, item.call.status])

test("a turn's end shows every call it left running as interrupted, but a working subagent's", () => {
  const running = reduce(emptySession(SESSION, DIR), [
    { type: "prompt-sent", promptId: PROMPT, text: "hi", steer: false },
    toolCall("missed-end"),
    toolCall("done"),
    toolDone("done"),
    { type: "subagent", report: { sessionId: SESSION, subagentId: "child", state: "working" } },
    toolCall("child-call", "child"),
  ])

  const ended = reduce(running, [{ type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null }])

  expect(statuses(running)[0]).toEqual(["missed-end", "in_progress"])
  expect(statuses(ended)).toEqual([
    ["missed-end", "interrupted"],
    ["done", "completed"],
    ["child-call", "in_progress"],
  ])
})

test("a subagent's end shows the calls it left running as interrupted, after its turn's end too, but not another's", () => {
  const subagent = (subagentId: string, state: "working" | "completed"): ChatEvent => ({
    type: "subagent",
    report: { sessionId: SESSION, subagentId, state },
  })
  const running = reduce(emptySession(SESSION, DIR), [
    { type: "prompt-sent", promptId: PROMPT, text: "hi", steer: false },
    subagent("child", "working"),
    subagent("sibling", "working"),
    { type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null },
    toolCall("missed-end", "child"),
    toolCall("sibling-call", "sibling"),
  ])

  const finished = reduce(running, [subagent("child", "completed")])

  expect(running.turn).toBeNull()
  expect(statuses(running)[0]).toEqual(["missed-end", "in_progress"])
  expect(statuses(finished)).toEqual([
    ["missed-end", "interrupted"],
    ["sibling-call", "in_progress"],
  ])
})

test("a settings list the host cut short counts the settings left out, and a full list clears it", () => {
  const cut: ChatEvent = {
    type: "update",
    update: { sessionUpdate: "config_option_update", configOptions: [], _meta: { caudra: { omitted: 3 } } },
  }

  const counted = reduce(emptySession(SESSION, DIR), [cut])
  const answered = reduce(counted, [{ type: "config", configOptions: [], omitted: 2 }])
  const cleared = reduce(answered, [{ type: "config", configOptions: [], omitted: null }])

  expect(counted.configOmitted).toBe(3)
  expect(answered.configOmitted).toBe(2)
  expect(cleared.configOmitted).toBeNull()
})

test("a steer joins the running turn without replacing it", () => {
  const session = reduce(emptySession(SESSION, DIR), [
    { type: "turn-started", promptId: PROMPT },
    { type: "prompt-sent", promptId: OTHER_PROMPT, text: "also this", steer: true },
  ])

  expect(session.turn).toEqual({ promptId: PROMPT })
  expect(session.items).toHaveLength(1)
})

test("a reset clears the transcript and live state but keeps the pickers", () => {
  const configOptions = [
    {
      id: "mode",
      name: "Mode",
      type: "select" as const,
      currentValue: "build",
      options: [{ value: "build", name: "Build" }],
    },
  ]
  const session = reduce(emptySession(SESSION, DIR), [
    { type: "config", configOptions, omitted: null },
    chunk("m1", "Hello"),
    { type: "turn-started", promptId: PROMPT },
    { type: "reset" },
  ])

  expect(session.items).toEqual([])
  expect(session.turn).toBeNull()
  expect(session.configOptions).toEqual(configOptions)
})
