import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import { emptySession, itemsOf, reduce } from "@/chat/reducer"
import type { DecisionEvent } from "@/chat/decisions"
import type { Ask, ChatEvent, ChatSession, ToolItem } from "@/chat/types"
import mediaPrompt from "@/media/fixtures/prompt.json"

const SESSION = "s1"
const DIR = "/proj"
const PROMPT = "p1"
const OTHER_PROMPT = "p2"
const STOPPED_TEXT = "Stopped."
const PAUSED = "Remote control is paused in this process"
const REQUEST = 1000

test("a completed sender-only prompt is accepted, and its first later echo replaces rather than repeats it", () => {
  const text = "A local prompt without an echo"
  const messageId = "msg_01m7n544gbeywrkpdz4j4s6c3b"
  const key = `user:${messageId}`
  const running = reduce(emptySession(SESSION, DIR), [{ type: "prompt-sent", promptId: PROMPT, messageId, text }])
  const answered = reduce(running, [{ type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null }])
  expect(answered.entities[key]).toMatchObject({ local: "accepted", text })
  const echoed = reduce(answered, [{ type: "update", update: { sessionUpdate: "user_message_chunk", messageId, content: { type: "text", text } } }])
  expect(echoed.entities[key]).toMatchObject({ local: "echoed", text })
  const refused = reduce(running, [{ type: "turn-ended", promptId: PROMPT, stopReason: null, error: PAUSED }])
  expect(refused.entities[key]).toMatchObject({ local: "pending", text })
})

test("a peer's report or outcome names the commission it is about, and a plain prompt names none", () => {
  const commission = "com_01m74j70wseejvse8rx38arjz7"
  const reported = "msg_01m7n544gbeywrkpdz4j4s6c3c"
  const plain = "msg_01m7n544gbeywrkpdz4j4s6c3d"
  const chunk = (messageId: string, meta?: Record<string, unknown>): ChatEvent => ({
    type: "update",
    update: { sessionUpdate: "user_message_chunk", messageId, content: { type: "text", text: "Halfway there" }, ...(meta ? { _meta: meta } : {}) },
  })

  const session = reduce(emptySession(SESSION, DIR), [chunk(reported, { caudra: { peerCommission: commission } }), chunk(plain)])

  expect(session.entities[`user:${reported}`]).toMatchObject({ role: "user", commission })
  expect(session.entities[`user:${plain}`]).not.toHaveProperty("commission")
})

test("a refused answer reopens the pending card and shows why until its native answer arrives", () => {
  const ask: Ask = { kind: "permission", requestId: REQUEST, toolCall: { toolCallId: "tool" }, options: [], replaced: false }
  const answered = reduce(emptySession(SESSION, DIR), [{ type: "ask", ask }, { type: "ask-settled", requestId: REQUEST }])

  const refused = reduce(answered, [{ type: "ask-refused", requestId: REQUEST, kind: "paused", message: PAUSED }])

  expect(answered.asks).toEqual([])
  expect(refused.asks).toEqual([ask])
  expect(refused.entities[`ask:${REQUEST}`]).toMatchObject({ settled: false })
  expect(itemsOf(refused).at(-1)).toMatchObject({ type: "notice", text: PAUSED })
  const settled = reduce(refused, [{ type: "ask-settled", requestId: REQUEST }])
  expect(settled.asks).toEqual([])
  expect(settled.entities[`ask:${REQUEST}`]).toMatchObject({ settled: true })
})

test("a turn's end closes the asks it waited on, and a question put off waits on past it", () => {
  const blocking: Ask = { kind: "permission", requestId: REQUEST, toolCall: { toolCallId: "tool" }, options: [] }
  const deferred: Ask = {
    kind: "question",
    requestId: REQUEST + 1,
    nativeId: "q",
    message: "",
    questions: [],
    source: null,
    subagentId: null,
    delivery: { kind: "deferred", task_id: "question", docked: false },
  }

  const ended = reduce(emptySession(SESSION, DIR), [
    { type: "turn-started", promptId: PROMPT },
    { type: "ask", ask: blocking },
    { type: "ask", ask: deferred },
    { type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null },
  ])

  expect(ended.asks).toEqual([deferred])
  expect(ended.entities[`ask:${REQUEST}`]).toMatchObject({ settled: true })
  expect(ended.entities[`ask:${REQUEST + 1}`]).toMatchObject({ settled: false })
})

test("prompt image and document metadata survives replay without changing row identity", () => {
  const events = mediaPrompt.map(update => ({ type: "update" as const, update: update as SessionUpdate }))
  const first = reduce(emptySession(SESSION, DIR), events)
  const replayed = reduce(first, [{ type: "reset" }, ...events])
  expect(itemsOf(replayed)).toEqual(itemsOf(first))
  expect(itemsOf(replayed)).toHaveLength(1)
  expect(itemsOf(replayed)[0]).toMatchObject({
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

test("live observations deduplicate by event ID, not by text; the raw injection adds no row", () => {
  const text = "Peer report\nThe task is ready."
  const envelope = { sessionId: SESSION, runId: 7, eventId: "first" }
  const event = { type: "notice", kind: "injected", tone: "info", text, observation: true } as const
  const first = { type: "structured", notification: { ...envelope, event } } as const
  const chat = reduce(emptySession(SESSION, DIR), [
    { type: "turn-started", promptId: PROMPT },
    { type: "structured", notification: { ...envelope, event: { type: "injected", text } } },
    first, first,
    { type: "structured", notification: { ...envelope, eventId: "second", event } },
  ])
  const row = { type: "notice", text, tone: "info", observation: true } as const
  expect(itemsOf(chat)).toEqual([{ ...row, key: "notice:first" }, { ...row, key: "notice:second" }])
})

test("history interleaves notices with messages and updates a slot without moving it", () => {
  const event = { type: "notice", kind: "goal_stalled", tone: "warning", text: "Waiting", slot: "stall" } as const
  const first = { sessionId: SESSION, runId: null, eventId: "first", event }
  const next = { ...first, eventId: "next", event: { ...event, text: "Still waiting" } }
  const chat = reduce(emptySession(SESSION, DIR), [
    chunk("before", "Before"), { type: "structured", notification: first },
    chunk("after", "After"), { type: "structured", notification: next },
  ])
  expect(itemsOf(chat).map((row) => row.key)).toEqual(["agent:before", "notice:stall", "agent:after"])
  expect(chat.entities["notice:stall"]).toMatchObject({ type: "notice", tone: "warning", text: next.event.text })
  expect(chat.entities["notice:stall"]).not.toHaveProperty("ended")
})

test("chunks of one message join, and another message starts its own", () => {
  const session = reduce(emptySession(SESSION, DIR), [chunk("m1", "Hel"), chunk("m1", "lo"), chunk("m2", "Bye")])

  expect(itemsOf(session).map((item) => (item.type === "message" ? item.text : ""))).toEqual(["Hello", "Bye"])
})

test("a turn ends only for its own prompt, and a cancelled one says so", () => {
  const running = reduce(emptySession(SESSION, DIR), [
    { type: "prompt-sent", promptId: PROMPT, text: "hi" },
  ])

  const stale = reduce(running, [{ type: "turn-ended", promptId: OTHER_PROMPT, stopReason: "end_turn", error: null }])
  const ended = reduce(running, [{ type: "turn-ended", promptId: PROMPT, stopReason: "cancelled", error: null }])

  expect(stale.turn).toEqual({ promptId: PROMPT })
  expect(ended.turn).toBeNull()
  expect(itemsOf(ended).at(-1)).toMatchObject({ type: "notice", text: STOPPED_TEXT })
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

const executions = (session: ChatSession) =>
  Object.values(session.entities).filter((item): item is ToolItem => item.type === "tool").map((item) => [item.id, item.call.execution])

const decision = (event: DecisionEvent): ChatEvent => ({ type: "structured", notification: { sessionId: SESSION, runId: 1, event } })
const recall = { feature: "recall", anchor: { history: 0 } }
const note = { type: "decision", ...recall, mode: "enforce", outcome: "acted", summary: "Found notes", details: [] } as const satisfies DecisionEvent

test("a turn wait stays on the last hostable row across thoughts, phase changes and later replies", () => {
  const started = reduce(emptySession(SESSION, DIR), [chunk("m", "reply"), { type: "update", update: { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "thinking" } } }, decision({ type: "decision_pending", ...recall })], 10)
  const retry = reduce(started, [chunk("later", "next reply"), decision({ type: "decision_pending", ...recall, phase: "retrying", chip: "retrying" })], 20)
  expect(retry.entities["agent:m"].decisions).toMatchObject([{ state: "pending", since: 10, chip: "retrying", phase: "retrying" }])
  const quiet = reduce(retry, [decision({ type: "decision_settled", ...recall, chip: "nothing recalled", cause: "below threshold", details: ["near miss"] })], 55)
  expect(quiet.entities["agent:m"].decisions).toMatchObject([{ state: "quiet", took: 45, cause: "below threshold", details: ["near miss"] }])
  expect(quiet.entities["agent:later"].decisions).toBeUndefined()
})

test("a skip records a quiet decision at most once, and an old server's notes coexist after a wait", () => {
  const skip = decision({ type: "decision_settled", ...recall, chip: "skipped" })
  const wait = decision({ type: "decision_pending", ...recall })
  const dropped = reduce(emptySession(SESSION, DIR), [chunk("m", "reply"), skip, skip, wait, decision({ type: "decision_settled", ...recall })], 5)
  expect(dropped.entities["agent:m"].decisions?.map(d => d.state)).toEqual(["quiet"])
  const ended = reduce(reduce(dropped, [wait], 10), [decision(note), decision(note), skip], 30)
  expect(ended.entities["agent:m"].decisions).toMatchObject([
    { state: "quiet", chip: "skipped" }, { state: "settled", chip: "recall", tone: "acted", took: 20 }, { state: "settled", label: "recall" },
  ])
  expect(ended.entities["agent:m"].decisions?.[2]).not.toHaveProperty("took")
})

test("orphan notes never create tool cards; a batch keeps sibling subjects and completion drops only call waits", () => {
  const child = { tool: BATCH_CHILD }
  const wait = decision({ type: "decision_pending", ...recall, anchor: child })
  const absent = reduce(emptySession(SESSION, DIR), [wait, decision({ type: "decision_settled", ...recall, anchor: child, chip: "quiet" }), decision({ ...note, anchor: child }), decision(note)])
  expect(itemsOf(absent).map(i => i.type)).toEqual(["decision", "decision"])
  const sibling = `${BATCH}:1`
  const batch = reduce(absent, [batchStarted, wait, decision({ ...note, anchor: { tool: sibling } }), decision({ type: "decision_pending", ...recall }), toolDone(BATCH)], 0)
  expect(itemsOf(batch).map(i => i.type)).toEqual(["decision", "decision", "tool"])
  expect(batch.entities[`tool:${BATCH}`].decisions).toMatchObject([{ subject: sibling, state: "settled" }, { subject: "turn", state: "pending", since: 0 }])
})

const BATCH = "batch-call"
const BATCH_CHILD = `${BATCH}:0`
const PRINTED = "compiling caudra\n"
const PRINTED_LINES = 40
const COLON_CALL = "server:7"

const batchStarted: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call", toolCallId: BATCH, title: "Batching 1 tool", status: "in_progress", _meta: { caudra: { toolName: "batch" } } } }

test("a decision on a snippet's child stays on its outer batch from wait to settlement", () => {
  const tool = `${BATCH_CHILD}:1`
  const anchor = { tool }
  const pending = reduce(emptySession(SESSION, DIR), [batchStarted, decision({ type: "decision_pending", ...recall, anchor })], 10)
  expect(itemsOf(pending)).toMatchObject([{ type: "tool", decisions: [{ subject: tool, state: "pending" }] }])
  const settled = reduce(pending, [decision({ type: "decision_settled", ...recall, anchor, chip: "checked" })], 20)
  expect(itemsOf(settled)).toMatchObject([{ type: "tool", decisions: [{ subject: tool, state: "quiet", took: 10 }] }])
})
const printed = (toolCallId: string): ChatEvent => ({ type: "structured", notification: { sessionId: SESSION, runId: 1, event: { type: "shellOutput", toolCallId, tail: PRINTED, bytes: PRINTED.length, lines: PRINTED_LINES } } })
const plainOutput = (toolCallId: string): ChatEvent => ({ type: "update", update: { sessionUpdate: "tool_call_update", toolCallId, content: [{ type: "content", content: { type: "text", text: PRINTED } }] } })
const childSettled: ChatEvent = {
  type: "structured",
  notification: { sessionId: SESSION, runId: 1, event: { type: "batch_progress", id: BATCH, index: 0, entry: { tool: "shell", effect: "mutating", summary: "cargo build", status: "Success" } } },
}

test("what a batch's child prints shows on the batch until the child settles, and never as a row of its own", () => {
  const running = reduce(emptySession(SESSION, DIR), [batchStarted, printed(BATCH_CHILD), plainOutput(BATCH_CHILD)])
  expect(Object.keys(running.entities)).toEqual([`tool:${BATCH}`])
  expect((running.entities[`tool:${BATCH}`] as ToolItem).call).toMatchObject({ childTails: { [BATCH_CHILD]: PRINTED }, childLines: { [BATCH_CHILD]: PRINTED_LINES } })
  const settled = reduce(running, [childSettled])
  const { childTails, childLines } = (settled.entities[`tool:${BATCH}`] as ToolItem).call
  expect([childTails, childLines]).toEqual([{}, {}])
})

test("what a call run by a batch's snippet prints shows on the batch, and never as a row of its own", () => {
  const deep = `${BATCH_CHILD}:1`
  const running = reduce(emptySession(SESSION, DIR), [batchStarted, printed(deep), plainOutput(deep)])
  expect(Object.keys(running.entities)).toEqual([`tool:${BATCH}`])
  expect((running.entities[`tool:${BATCH}`] as ToolItem).call.childTails).toEqual({ [deep]: PRINTED })
})

test("a call a batch's snippet makes shows on the batch while the snippet runs, and a settled one never runs again", () => {
  const progress = (event: object): ChatEvent => ({ type: "structured", notification: { sessionId: SESSION, runId: 1, event: event as never } })
  const snippet = { tool: "code", effect: "isolated", summary: "Run the tests", status: "Running" } as const
  const hosted = { server: "caudra", tool: "shell", title: "cargo test", input: {}, hosted: { tool: "shell", effect: "mutating" } } as const
  const running = reduce(emptySession(SESSION, DIR), [
    batchStarted,
    progress({ type: "batch_progress", id: BATCH, index: 0, entry: snippet }),
    progress({ type: "code_progress", id: BATCH_CHILD, index: 0, call: { ...hosted, status: "success" } }),
    progress({ type: "code_progress", id: BATCH_CHILD, index: 0, call: { ...hosted, status: "running" } }),
  ])
  expect(Object.keys(running.entities)).toEqual([`tool:${BATCH}`])
  expect((running.entities[`tool:${BATCH}`] as ToolItem).call.structured?.output).toMatchObject({
    Batch: { entries: [{ ...snippet, output: { Code: { calls: [{ title: hosted.title, status: "success" }] } } }] },
  })
})

test("an update for a call whose id only holds a colon still draws that call", () => {
  const session = reduce(emptySession(SESSION, DIR), [batchStarted, printed(COLON_CALL)])
  expect((session.entities[`tool:${COLON_CALL}`] as ToolItem).call.tail).toBe(PRINTED)
})

test("a turn's end leaves every call it left running with no known end, but a working subagent's", () => {
  const running = reduce(emptySession(SESSION, DIR), [
    { type: "prompt-sent", promptId: PROMPT, text: "hi" },
    toolCall("missed-end"),
    toolCall("done"),
    toolDone("done"),
    { type: "subagent", report: { sessionId: SESSION, subagentId: "child", state: "working" } },
    toolCall("child:child-call", "child"),
  ])

  const ended = reduce(running, [{ type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null }])

  expect(executions(running)[0]).toEqual(["missed-end", "running"])
  expect(executions(ended)).toEqual([
    ["missed-end", "unknown"],
    ["done", "succeeded"],
    ["child:child-call", "running"],
  ])
  expect(running.openCalls).toEqual(["tool:missed-end", "tool:child:child-call"])
  expect(ended.openCalls).toEqual(["tool:child:child-call"])
})

test("a subagent's end leaves the calls it left running with no known end, after its turn's end too, but not another's", () => {
  const subagent = (subagentId: string, state: "working" | "completed"): ChatEvent => ({
    type: "subagent",
    report: { sessionId: SESSION, subagentId, state },
  })
  const running = reduce(emptySession(SESSION, DIR), [
    { type: "prompt-sent", promptId: PROMPT, text: "hi" },
    subagent("child", "working"),
    subagent("sibling", "working"),
    { type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null },
    toolCall("child:missed-end", "child"),
    toolCall("sibling:sibling-call", "sibling"),
  ])

  const finished = reduce(running, [subagent("child", "completed")])

  expect(running.turn).toBeNull()
  expect(executions(running)[0]).toEqual(["child:missed-end", "running"])
  expect(executions(finished)).toEqual([
    ["child:missed-end", "unknown"],
    ["sibling:sibling-call", "running"],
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

test("a sender echo replaces the optimistic prompt and appends its remaining blocks", () => {
  const messageId = "local-message"
  const first = "Hello"
  const rest = " again"
  const optimistic = reduce(emptySession(SESSION, DIR), [
    { type: "prompt-sent", promptId: PROMPT, messageId, text: first + rest },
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
  expect(itemsOf(complete)[0]?.key).toBe(`user:${messageId}`)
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
  expect(itemsOf(session)[0]?.key).toBe(`user:${messageId}`)
})

const texts = (session: ChatSession) =>
  itemsOf(session).map((item) => (item.type === "message" ? [item.role, item.text] : [item.type, item.key]))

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

  expect(itemsOf(session)).toEqual([])
  expect(session.turn).toBeNull()
  expect(session.configOptions).toEqual(configOptions)
})

const CALL = "call"
const STARTED_AT = 1_000
const SETTLED_AT = 4_000
const MODEL = "claude-opus"
const THINKING = "high"

function said(status: "pending" | "in_progress" | "completed" | "failed" | null, caudra: Record<string, unknown> = {}, announces = false): ChatEvent {
  return {
    type: "update",
    update: {
      sessionUpdate: announces ? "tool_call" : "tool_call_update",
      toolCallId: CALL,
      ...(announces ? { title: CALL } : {}),
      ...(status === null ? {} : { status }),
      _meta: { caudra },
    } as SessionUpdate,
  }
}

const callOf = (session: ChatSession) => (session.entities[`tool:${CALL}`] as ToolItem).call

test.each<[string, ChatEvent[], string, string | undefined]>([
  ["a call still being written is drafting", [said("pending", { stage: "drafting" }, true)], "drafting", undefined],
  ["a call whose arguments are complete is queued", [said("pending", { stage: "drafting" }, true), said(null, { stage: null })], "queued", undefined],
  ["a call waiting for permission is awaiting approval", [said("pending", {}, true), said(null, { stage: "awaitingApproval" })], "awaitingApproval", undefined],
  ["a call that starts has no stage left", [said("pending", { stage: "awaitingApproval" }, true), said("in_progress")], "running", undefined],
  ["a call that ends well succeeded", [said("in_progress", {}, true), said("completed")], "succeeded", undefined],
  ["a call that fails failed, and says why", [said("in_progress", {}, true), said("failed", { outcome: "timeout" })], "failed", "timeout"],
  ["a call the person refused failed as denied", [said("pending", {}, true), said("failed", { outcome: "denied" })], "failed", "denied"],
  ["a call the turn ended under was cancelled, not failed", [said("in_progress", {}, true), said("failed", { outcome: "cancelled" })], "cancelled", undefined],
  ["an outcome this page does not know is some other failure", [said("in_progress", {}, true), said("failed", { outcome: "exploded" })], "failed", "other"],
  ["a status never goes back", [said("in_progress", {}, true), said("completed"), said("in_progress")], "succeeded", undefined],
])("%s", (_, events, execution, outcome) => {
  const call = callOf(reduce(emptySession(SESSION, DIR), events, STARTED_AT))

  expect(call.execution).toBe(execution as typeof call.execution)
  expect(call.outcome).toBe(outcome as typeof call.outcome)
  expect(call.provenance).toBe("ordinary")
})

test("a call keeps when this page saw it start and how long the server says it took", () => {
  const started = reduce(emptySession(SESSION, DIR), [said("pending", {}, true), said("in_progress")], STARTED_AT)
  const settled = reduce(started, [said("completed", { durationMs: 2_500 })], SETTLED_AT)
  const replayed = reduce(emptySession(SESSION, DIR), [said("pending", {}, true), said("in_progress"), said("completed", { durationMs: 2_500 })])

  expect(callOf(started)).toMatchObject({ execution: "running", startedAt: STARTED_AT })
  expect(callOf(settled)).toMatchObject({ execution: "succeeded", startedAt: STARTED_AT, durationMs: 2_500 })
  expect(callOf(replayed).startedAt).toBeUndefined()
  expect(callOf(replayed).durationMs).toBe(2_500)
})

const SETTLED_META = JSON.parse(readFileSync(new URL("../../../src/chat/fixtures/structured/settled.json", import.meta.url), "utf8"))._meta.caudra
const STREAMED_ANNOTATION = "3 of 9 files"
const streamed: ChatEvent = { type: "structured", notification: { sessionId: SESSION, runId: null, event: { type: "tool_annotation", id: CALL, annotation: STREAMED_ANNOTATION } } }

test.each<[string, ChatEvent[], { annotation: string | null | undefined; resultTokens: number | undefined }]>([
  ["a finished call keeps the estimate it states", [said("in_progress", {}, true), said("completed", SETTLED_META)], { annotation: undefined, resultTokens: SETTLED_META.resultTokens }],
  ["a null annotation clears what the call streamed", [said("in_progress", {}, true), streamed, said("completed", { ...SETTLED_META, annotation: null })], { annotation: null, resultTokens: SETTLED_META.resultTokens }],
  ["an update without the key keeps what the call streamed", [said("in_progress", {}, true), streamed, said("completed")], { annotation: STREAMED_ANNOTATION, resultTokens: undefined }],
  ["a call saved by an older build states no estimate", [said("pending", {}, true), said("completed", { annotation: null })], { annotation: null, resultTokens: undefined }],
  ["a run started over drops the last run's estimate", [said("in_progress", {}, true), said("completed", SETTLED_META), said("pending", { stage: "drafting", outcome: null })], { annotation: undefined, resultTokens: undefined }],
])("%s", (_, events, expected) => {
  const { annotation, resultTokens } = callOf(reduce(emptySession(SESSION, DIR), events, STARTED_AT)).structured ?? {}
  expect({ annotation, resultTokens }).toEqual(expected)
})

test("a stop marks the open calls as cancelling until the server says how each ended, and a refused stop takes the mark back", () => {
  const running = reduce(emptySession(SESSION, DIR), [{ type: "prompt-sent", promptId: PROMPT, text: "hi" }, said("in_progress", {}, true), toolCall("done"), toolDone("done")])
  const stopping = reduce(running, [{ type: "stop-requested" }])
  const stillStopping = reduce(stopping, [said("in_progress", { preview: null })])
  const refused = reduce(stopping, [{ type: "stop-refused" }])
  const cancelled = reduce(stopping, [said("failed", { outcome: "cancelled" })])
  const unanswered = reduce(stopping, [{ type: "turn-ended", promptId: PROMPT, stopReason: "cancelled", error: null }])

  expect(executions(stopping)).toEqual([[CALL, "cancelling"], ["done", "succeeded"]])
  expect(callOf(stillStopping).execution).toBe("cancelling")
  expect(callOf(refused).execution).toBe("running")
  expect(callOf(cancelled).execution).toBe("cancelled")
  expect(callOf(unanswered).execution).toBe("unknown")
  expect(unanswered.openCalls).toEqual([])
})

test("a message says which model wrote it and how hard it thought, where its first chunk does", () => {
  const attributed: SessionUpdate = { sessionUpdate: "agent_message_chunk", messageId: "m1", content: { type: "text", text: "Hel" }, _meta: { caudra: { model: MODEL, thinking: THINKING } } }
  const session = reduce(emptySession(SESSION, DIR), [{ type: "update", update: attributed }, chunk("m1", "lo"), chunk("m2", "Bye")])

  expect(session.entities["agent:m1"]).toMatchObject({ text: "Hello", model: MODEL, thinking: THINKING })
  expect(session.entities["agent:m2"]).not.toHaveProperty("model")
})

function usage(input: number, output: number, costUsd: number | null, reasoning?: number): ChatEvent {
  return {
    type: "structured",
    notification: { sessionId: SESSION, event: { type: "turnUsage", usage: { input_tokens: input, output_tokens: output, reasoning_output_tokens: reasoning, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 }, costUsd, model: MODEL, provider: "anthropic" } },
  } as ChatEvent
}

test("a turn holds its prompt, its work in the order it arrived, how it ended, and what all its model requests used", () => {
  const first = reduce(emptySession(SESSION, DIR), [
    { type: "prompt-sent", promptId: PROMPT, messageId: "u1", text: "hi" },
    chunk("m1", "Looking."),
    said("in_progress", {}, true),
    chunk("m2", "Found it."),
    usage(10, 5, 0.5, 2),
  ], STARTED_AT)
  const reported = reduce(first, [usage(30, 7, 0.75, 4)], STARTED_AT)
  const ended = reduce(reported, [{ type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null }], SETTLED_AT)
  const second = reduce(ended, [{ type: "prompt-sent", promptId: OTHER_PROMPT, messageId: "u2", text: "more" }, usage(1, 1, null), { type: "turn-ended", promptId: OTHER_PROMPT, stopReason: "cancelled", error: null }], SETTLED_AT)
  const [one, two] = second.turns.order.map((id) => second.turns.byId[id])

  expect(first.turns.order).toHaveLength(1)
  expect(one).toMatchObject({ prompt: "user:u1", items: ["agent:m1", `tool:${CALL}`, "agent:m2", `usage:${PROMPT}`], state: "finished", startedAt: STARTED_AT, endedAt: SETTLED_AT })
  expect(one.usage).toMatchObject({ inputTokens: 40, outputTokens: 12, reasoningTokens: 6, costUsd: 1.25, priced: 1, reports: 1 })
  expect(two.usage.reasoningTokens).toBeUndefined()
  expect(two).toMatchObject({ prompt: "user:u2", state: "cancelled" })
  expect(two.usage).toMatchObject({ inputTokens: 1, outputTokens: 1, priced: 0, reports: 1 })
  expect(second.totals).toMatchObject({ inputTokens: 41, outputTokens: 13, costUsd: 1.25, priced: 1, reports: 2 })
  expect(second.turns.owner[`tool:${CALL}`]).toBe(one.id)
})

test("a turn that fails says so, and a replayed turn reads as finished with no times", () => {
  const failed = reduce(emptySession(SESSION, DIR), [{ type: "prompt-sent", promptId: PROMPT, text: "hi" }, { type: "turn-ended", promptId: PROMPT, stopReason: null, error: "The model refused." }], STARTED_AT)
  const refused = reduce(emptySession(SESSION, DIR), [{ type: "prompt-sent", promptId: PROMPT, text: "hi" }, { type: "turn-ended", promptId: PROMPT, stopReason: "refusal", error: null }], STARTED_AT)
  const replayed = reduce(emptySession(SESSION, DIR), [
    { type: "reset" },
    { type: "update", update: { sessionUpdate: "user_message_chunk", messageId: "u1", content: { type: "text", text: "hi" } } },
    chunk("m1", "Hello"),
  ], STARTED_AT)

  expect(failed.turns.byId[failed.turns.order[0]].state).toBe("failed")
  expect(refused.turns.byId[refused.turns.order[0]].state).toBe("failed")
  expect(replayed.turns.byId[replayed.turns.order[0]]).toMatchObject({ prompt: "user:u1", items: ["agent:m1"], state: "finished", startedAt: null, endedAt: null })
})

test("text streaming into a message replaces that item alone and leaves the turn as it was", () => {
  const before = reduce(emptySession(SESSION, DIR), [{ type: "prompt-sent", promptId: PROMPT, messageId: "u1", text: "hi" }, chunk("m1", "Hel"), said("in_progress", {}, true)])
  const after = reduce(before, [chunk("m1", "lo")])
  const turn = before.turns.order[0]

  expect(after.entities["agent:m1"]).not.toBe(before.entities["agent:m1"])
  expect(after.entities[`tool:${CALL}`]).toBe(before.entities[`tool:${CALL}`])
  expect(after.entities["user:u1"]).toBe(before.entities["user:u1"])
  expect(after.turns.byId[turn]).toBe(before.turns.byId[turn])
  expect(after.turns.order).toBe(before.turns.order)
  expect(after.revision).toBeGreaterThan(before.revision)
})

test("a call first seen as a draft with no status is drafting, then queued, approved, run, and settled as the server says", () => {
  const steps: [ChatEvent, string][] = [
    [said(null, { structuredOnly: true, stage: "drafting" }, true), "drafting"],
    [said(null, { structuredOnly: true, stage: "drafting", preview: null }), "drafting"],
    [said(null, { structuredOnly: true, stage: null }), "queued"],
    [said(null, { structuredOnly: true, stage: "awaitingApproval" }), "awaitingApproval"],
    [said(null, { structuredOnly: true, stage: null }), "queued"],
    [said("in_progress", { stage: null }), "running"],
    [said("completed", { stage: null, durationMs: 0 }), "succeeded"],
  ]
  let session = emptySession(SESSION, DIR)
  for (const [event, execution] of steps) {
    session = reduce(session, [event], STARTED_AT)
    expect(callOf(session).execution).toBe(execution as ReturnType<typeof callOf>["execution"])
  }
  expect(callOf(session).durationMs).toBe(0)
})

test("an approval asked of a call already running shows over its status until it is answered", () => {
  const asked = reduce(emptySession(SESSION, DIR), [said("in_progress", {}, true), said(null, { stage: "awaitingApproval" })], STARTED_AT)
  const answered = reduce(asked, [said(null, { stage: null })], SETTLED_AT)

  expect(callOf(asked).execution).toBe("awaitingApproval")
  expect(callOf(answered)).toMatchObject({ execution: "running", startedAt: STARTED_AT })
})

test("a draft cancelled by a retry starts over in place when the model writes it again under the same id", () => {
  const cancelled = said("failed", { structuredOnly: true, outcome: "cancelled", stage: null })
  const drafted = reduce(emptySession(SESSION, DIR), [{ type: "prompt-sent", promptId: PROMPT, text: "hi" }, said(null, { stage: "drafting" }, true), chunk("m1", "After.")], STARTED_AT)
  const reset = reduce(drafted, [cancelled], STARTED_AT)
  const rewritten = reduce(reset, [said(null, { stage: "drafting" }, true)], SETTLED_AT)
  const ran = reduce(rewritten, [said(null, { stage: null }), said("in_progress"), said("completed", { durationMs: 12 })], SETTLED_AT)
  const cancelledAgain = reduce(reset, [cancelled], SETTLED_AT)

  expect(callOf(reset)).toMatchObject({ execution: "cancelled", wire: { status: "failed", outcome: "cancelled" } })
  expect(cancelledAgain.entities[`tool:${CALL}`]).toEqual(reset.entities[`tool:${CALL}`])
  expect(cancelledAgain.openCalls).toEqual([])
  expect(callOf(rewritten)).toMatchObject({ execution: "drafting", wire: { status: "pending", stage: "drafting" } })
  expect(callOf(rewritten).wire).not.toHaveProperty("outcome")
  expect(rewritten.openCalls).toEqual([`tool:${CALL}`])
  expect(itemsOf(rewritten).map((item) => item.key)).toEqual(itemsOf(drafted).map((item) => item.key))
  expect(callOf(ran)).toMatchObject({ execution: "succeeded", durationMs: 12, startedAt: SETTLED_AT })
  expect(ran.openCalls).toEqual([])
})

test("a reply inherits its writer from the thinking that came first under the same message, and from nothing else", () => {
  const thinks: SessionUpdate = { sessionUpdate: "agent_thought_chunk", messageId: "m1", content: { type: "text", text: "Hmm." }, _meta: { caudra: { model: MODEL, thinking: null } } }
  const session = reduce(emptySession(SESSION, DIR), [{ type: "update", update: thinks }, chunk("m1", "Yes."), chunk("m2", "And more.")])

  expect(session.entities["thought:m1"]).toMatchObject({ model: MODEL, thinking: null })
  expect(session.entities["agent:m1"]).toMatchObject({ model: MODEL, thinking: null })
  expect(session.entities["agent:m2"]).not.toHaveProperty("model")
})

const REPLY = "m1"
const THOUGHT_RUN = ":thought:"
const PART_DURATIONS = [1200, 3400]

function thoughtPart(index: number): ChatEvent {
  return { type: "update", update: { sessionUpdate: "agent_thought_chunk", messageId: `${REPLY}${THOUGHT_RUN}${index}`, content: { type: "text", text: `**Part ${index}**\n\nBody.` } } }
}

function thinkingDuration(durationMs: number): ChatEvent {
  return { type: "structured", notification: { sessionId: SESSION, runId: null, event: { type: "thinkingDuration", messageId: REPLY, durationMs } } }
}

function progress(index: number, tokens: number | null | "done"): ChatEvent {
  const thinkingProgress = tokens === "done" ? { done: true } : { estimatedTokens: tokens }
  return { type: "update", update: { sessionUpdate: "agent_thought_chunk", messageId: `${REPLY}${THOUGHT_RUN}${index}`, content: { type: "text", text: "" }, _meta: { caudra: { thinkingProgress } } } }
}

test("thinking estimates belong to one part, never to the turn's usage or its saved summary", () => {
  const session = reduce(emptySession(SESSION, DIR), [{ type: "turn-started", promptId: PROMPT }, progress(0, null)], STARTED_AT)
  const live = reduce(session, [progress(0, 120), progress(0, 230), thoughtPart(0)], SETTLED_AT)
  expect(itemsOf(live)).toMatchObject([{ thinkingProgress: { startedAt: STARTED_AT, estimatedTokens: 230 }, text: "**Part 0**\n\nBody." }])
  expect(live.totals).toEqual(session.totals)
  const next = reduce(live, [thinkingDuration(PART_DURATIONS[0]), progress(0, "done"), progress(1, null)], SETTLED_AT)
  expect(itemsOf(next)[0]).not.toHaveProperty("thinkingProgress")
  expect(itemsOf(next)[1]).toMatchObject({ text: "", thinkingProgress: { startedAt: SETTLED_AT, estimatedTokens: null } })
  const ended = reduce(next, [progress(1, "done"), thinkingDuration(PART_DURATIONS[1])], SETTLED_AT)
  expect(itemsOf(ended)).toMatchObject([{ durationMs: PART_DURATIONS[0] }])
  expect(ended.turns.owner).toEqual(live.turns.owner)
  expect(itemsOf(next)).toHaveLength(2)
})

test.each(["cancelled", "end_turn"] as const)("%s clears unfinished thinking without adding an empty summary", (stopReason) => {
  const live = reduce(emptySession(SESSION, DIR), [{ type: "turn-started", promptId: PROMPT }, progress(0, null), progress(0, 150)], STARTED_AT)
  const ended = reduce(live, [{ type: "turn-ended", promptId: PROMPT, stopReason, error: null }], SETTLED_AT)
  expect(itemsOf(ended).filter((item) => item.type === "message")).toEqual([])
  expect(ended.entities[`thought:${REPLY}${THOUGHT_RUN}0`]).toBeUndefined()
  expect(itemsOf(live)).toHaveLength(1)
})

test("a replay and malformed progress cannot start a live clock", () => {
  const session = reduce(emptySession(SESSION, DIR), [progress(0, null), progress(0, 120)])
  expect(itemsOf(reduce(session, [progress(0, -1), progress(0, 0.5)], STARTED_AT))).toEqual([])
})

/** The server closes each part with its own notice, sent after the part's
 * last chunk and before the next part's first, so a notice is the latest part's. */
test.each([
  ["a single part keeps its duration", PART_DURATIONS.slice(0, 1)],
  ["each of two parts keeps its own duration", PART_DURATIONS],
])("%s", (_name, durations) => {
  const events = durations.flatMap((durationMs, index) => [thoughtPart(index), thinkingDuration(durationMs)])
  const session = reduce(emptySession(SESSION, DIR), [{ type: "turn-started", promptId: PROMPT }, ...events])

  expect(durations.map((_, index) => session.entities[`thought:${REPLY}${THOUGHT_RUN}${index}`])).toMatchObject(durations.map((durationMs) => ({ durationMs })))
})
