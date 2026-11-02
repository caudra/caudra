import { expect, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import { emptySession, reduce } from "@/chat/reducer"
import type { Ask, ChatEvent, ChatSession, ToolItem } from "@/chat/types"
import mediaPrompt from "@/media/fixtures/prompt.json"

const SESSION = "s1"
const DIR = "/proj"
const PROMPT = "p1"
const OTHER_PROMPT = "p2"
const STOPPED_TEXT = "Stopped."
const HOLDER_PID = 7
const REPLACEMENT_PID = 8
const PAUSED = "Remote control is paused in this process"
const REQUEST = 1000

test("a refused answer reopens the pending card and shows why until its native answer arrives", () => {
  const ask: Ask = { kind: "permission", requestId: REQUEST, toolCall: { toolCallId: "tool" }, options: [], replaced: false }
  const answered = reduce(emptySession(SESSION, DIR), [{ type: "ask", ask }, { type: "ask-settled", requestId: REQUEST }])

  const refused = reduce(answered, [{ type: "ask-refused", requestId: REQUEST, message: PAUSED }])

  expect(answered.asks).toEqual([])
  expect(refused.asks).toEqual([ask])
  expect(refused.items[refused.positions[`ask:${REQUEST}`]]).toMatchObject({ settled: false })
  expect(refused.items.at(-1)).toMatchObject({ type: "notice", text: PAUSED })
  const settled = reduce(refused, [{ type: "ask-settled", requestId: REQUEST }])
  expect(settled.asks).toEqual([])
  expect(settled.items[settled.positions[`ask:${REQUEST}`]]).toMatchObject({ settled: true })
})

test("prompt image and document metadata survives replay without changing row identity", () => {
  const events = mediaPrompt.map(update => ({ type: "update" as const, update: update as SessionUpdate }))
  const first = reduce(emptySession(SESSION, DIR), events)
  const replayed = reduce(first, [{ type: "reset" }, ...events])
  expect(replayed.items).toEqual(first.items)
  expect(replayed.items).toHaveLength(1)
  expect(replayed.items[0]).toMatchObject({
    key: "user:media-prompt", text: "Inspect these attachments.[image]",
    media: [
      { kind: "image", source: { type: "media", sha256: "a".repeat(64), bytes: 2048, width: 640, height: 480 } },
      { kind: "pdf", title: "report.pdf", pages: 2, source: { type: "media", sha256: "b".repeat(64), bytes: 4096 } },
    ],
  })
})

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

test("a sender echo replaces the optimistic prompt and appends its remaining blocks", () => {
  const messageId = "local-message"
  const first = "Hello"
  const rest = " again"
  const optimistic = reduce(emptySession(SESSION, DIR), [
    { type: "turn-started", promptId: PROMPT },
    { type: "prompt-sent", promptId: OTHER_PROMPT, messageId, text: first + rest, steer: true },
  ])
  const echoed = reduce(optimistic, [{
    type: "update",
    update: { sessionUpdate: "user_message_chunk", messageId, content: { type: "text", text: first } },
  }])
  const complete = reduce(echoed, [{
    type: "update",
    update: { sessionUpdate: "user_message_chunk", messageId, content: { type: "text", text: rest } },
  }])

  expect(texts(optimistic)).toEqual([["user", first + rest]])
  expect(texts(echoed)).toEqual([["user", first]])
  expect(texts(complete)).toEqual([["user", first + rest]])
  expect(complete.items[0]?.key).toBe(`user:${messageId}`)
  expect(complete.turn).toEqual({ promptId: PROMPT })
})

test("a consumed queue prompt with an unknown message id inserts one message", () => {
  const messageId = "queued-message"
  const first = "Queued"
  const rest = " prompt"
  const session = reduce(emptySession(SESSION, DIR), [
    { type: "update", update: { sessionUpdate: "user_message_chunk", messageId, content: { type: "text", text: first } } },
    { type: "update", update: { sessionUpdate: "user_message_chunk", messageId, content: { type: "text", text: rest } } },
  ])

  expect(texts(session)).toEqual([["user", first + rest]])
  expect(session.items[0]?.key).toBe(`user:${messageId}`)
})

function thought(messageId: string, text: string): ChatEvent {
  return { type: "update", update: { sessionUpdate: "agent_thought_chunk", messageId, content: { type: "text", text } } }
}

const texts = (session: ChatSession) =>
  session.items.map((item) => (item.type === "message" ? [item.role, item.text] : [item.type, item.key]))

test("a followed message storage now holds shows its stored text once, in the place it streamed to", () => {
  const streamed = reduce(emptySession(SESSION, DIR), [
    chunk("earlier", "Done before."),
    thought("m1:thought:0", "Thinking"),
    chunk("m1", "Hel"),
    toolCall("call"),
    chunk("m1", "lo"),
  ])

  const stored = reduce(streamed, [
    { type: "retire", messageIds: ["m1"] },
    thought("m1:thought:0", "Thinking it over"),
    chunk("m1", "Hello there"),
    toolCall("call"),
  ])

  expect(texts(stored)).toEqual([
    ["agent", "Done before."],
    ["thought", "Thinking it over"],
    ["agent", "Hello there"],
    ["tool", "tool:call"],
  ])
})

test.each([
  [HOLDER_PID, true],
  [REPLACEMENT_PID, false],
  [null, false],
] as const)("ownership metadata for pid %s retains take-over only for the same known holder", (pid, takeOver) => {
  const held = reduce(emptySession(SESSION, DIR), [
    { type: "held", holder: { pid: HOLDER_PID, takeOver: true } },
  ])

  expect(reduce(held, [{ type: "held", holder: { pid } }]).heldBy).toEqual({ pid, takeOver })
})

test("a session its holder let go of says so until it shows held or ready again", () => {
  const holder = { pid: 7 }
  const released = reduce(emptySession(SESSION, DIR), [{ type: "held", holder }, { type: "released" }])

  expect(released.released).toBe(true)
  expect(reduce(released, [{ type: "reset" }]).released).toBe(true)
  expect(reduce(released, [{ type: "held", holder }]).released).toBe(false)
  expect(reduce(released, [{ type: "ready" }]).released).toBe(false)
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
