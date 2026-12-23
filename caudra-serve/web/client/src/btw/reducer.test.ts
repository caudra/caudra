import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { NO_PREFILL } from "@/chat/prefill"
import { itemsOf } from "@/chat/reducer"
import type { StructuredEvent } from "@/acp/structured"
import type { ToolItem } from "@/chat/types"

import {
  btwEndedSchema,
  btwStartedSchema,
  btwUpdateSchema,
  type BtwEnded,
  type BtwUpdate
} from "@/acp/btw"
import {
  btwResult,
  btwRunning,
  btwTask,
  CATCHUP_QUESTION,
  EMPTY_THREAD,
  reduceBtw,
  summaryRefusal,
  TERMINAL_ASKER,
  type BtwAction,
  type BtwOrigin,
  type BtwResult,
  type BtwThread
} from "@/btw/reducer"
import { NOTHING_TO_SUMMARIZE, SUMMARY_ACTIONS, UNSUGGESTABLE } from "@/btw/words"

const fixture = (name: string): unknown =>
  JSON.parse(readFileSync(new URL(`../../../src/chat/fixtures/acp/${name}`, import.meta.url), "utf8"))
const UPDATES: BtwUpdate[] = btwUpdateSchema.array().parse(fixture("btw-update.json"))
const [ANSWERED, CANCELLED, FAILED, SUGGESTED]: BtwEnded[] = btwEndedSchema
  .array()
  .parse(fixture("btw-ended.json"))
const STARTED = btwStartedSchema.parse(fixture("btw-started.json"))
const ASIDE_ID = ANSWERED.asideId
const KEY = "local"
const QUESTION = "what does the retry loop back off to?"
const NOT_YET =
  "this session has sent no request since it opened here: send a prompt first, then ask"

function run(actions: BtwAction[], thread: BtwThread = EMPTY_THREAD): BtwThread {
  return actions.reduce(reduceBtw, thread)
}

type Heard = Extract<BtwAction, { type: "update" }>

const asked: BtwAction[] = [
  { type: "asked", key: KEY, question: QUESTION },
  { type: "accepted", key: KEY, asideId: ASIDE_ID }
]
const STEPS = btwUpdateSchema.array().parse(fixture("btw-session.json"))
const sessionUpdates = STEPS.flatMap((step) => step.type === "session" ? [step.update] : [])
const THOUGHT = sessionUpdates.find((update) => update.sessionUpdate === "agent_thought_chunk")!
const DONE = sessionUpdates.find((update) => update.sessionUpdate === "tool_call_update" && update.status === "completed")!
const REPLY = sessionUpdates.find((update) => update.sessionUpdate === "agent_message_chunk")!
const textOf = (update: SessionUpdate) => {
  const content = "content" in update && !Array.isArray(update.content) ? update.content : null
  return content?.type === "text" ? content.text : null
}
const caudraOf = (update: SessionUpdate) => (update._meta as { caudra: Record<string, unknown> }).caudra
const updates: BtwAction[] = STEPS.map((update) => ({ type: "update", update }))

describe("side question thread", () => {
  test("streams thinking, a structured tool and text, ignoring duplicate legacy deltas", () => {
    const thread = run([...asked, ...updates])
    for (const update of UPDATES) expect(reduceBtw(thread, { type: "update", update })).toBe(thread)
    expect(itemsOf(thread.exchanges[0].answer)).toMatchObject([
      { type: "message", role: "thought", text: textOf(THOUGHT) },
      { type: "tool", call: { execution: "succeeded", toolName: "file_read", structured: { output: caudraOf(DONE).output, card: caudraOf(DONE).card } } },
      { type: "message", role: "agent", text: textOf(REPLY) }
    ])
    expect(btwRunning(thread)).toBe(true)
  })

  test("ending settles an open call and fills in a missing reply", () => {
    const [exchange] = run([...asked, updates[1], { type: "ended", ended: ANSWERED }]).exchanges
    expect(exchange.answer.turn).toBeNull()
    expect(itemsOf(exchange.answer)).toMatchObject([
      { type: "tool", call: { execution: "unknown" } },
      { type: "message", role: "agent", text: ANSWERED.answer }
    ])
  })

  test("a running answer updates its batch and code calls without replacing settled rows", () => {
    const settled = run([...asked, ...updates, { type: "ended", ended: ANSWERED }])
    const origin = { ...STARTED, asideId: "next" }
    const start = (tool: string): BtwAction => ({ type: "update", update: { ...origin, type: "session", update: {
      sessionUpdate: "tool_call", toolCallId: tool, title: tool, status: "in_progress", _meta: { caudra: { toolName: tool } }
    } } })
    const notice = (event: StructuredEvent): BtwAction => ({ type: "update", update: btwUpdateSchema.parse({
      ...origin, type: "event", notification: { sessionId: origin.sessionId, runId: origin.runId, event }
    }) })
    const entry = { tool: "code", effect: "isolated", summary: "Read files", status: "Running" } as const
    const batch = run([start("batch"), notice({ type: "batch_progress", id: "batch", index: 0, entry }),
      notice({ type: "decision", feature: "shell_effect", anchor: { tool: "batch:0:1" }, mode: "enforce", outcome: "acted", summary: "Read only", details: [] }),
      { type: "update", update: { ...origin, type: "session", update: { sessionUpdate: "tool_call_update", toolCallId: "batch", status: "completed" } } }
    ], settled)
    const call = { server: "files", tool: "read", input: {}, status: "running" } as const
    const after = run([start("code"), notice({ type: "code_progress", id: "code", index: 0, call })], batch)
    const items = itemsOf(after.exchanges[1].answer)
    expect(items).toMatchObject([
      { type: "tool", call: { structured: { output: { Batch: { entries: [entry] } } } }, decisions: [{ subject: "batch:0:1", state: "settled" }] },
      { type: "tool", call: { execution: "running", structured: { output: { Code: { calls: [call] } } } } }
    ])
    expect(items[0]).toBe(itemsOf(batch.exchanges[1].answer)[0])
    expect(after.exchanges[0]).toBe(settled.exchanges[0])
  })

  test("a live answer times its call and the decision about it from when each arrived, and a replay times neither", () => {
    const origin = { ...STARTED, asideId: ASIDE_ID }
    const tool = "read"
    const anchor = { tool }
    const session = (update: SessionUpdate): Heard => ({ type: "update", update: { ...origin, type: "session", update } })
    const notice = (event: StructuredEvent): Heard => ({ type: "update", update: btwUpdateSchema.parse({
      ...origin, type: "event", notification: { sessionId: origin.sessionId, runId: origin.runId, event }
    }) })
    const timed: [Heard, number][] = [
      [session({ sessionUpdate: "tool_call", toolCallId: tool, title: tool, status: "in_progress" }), 100],
      [notice({ type: "decision_pending", feature: "recall", anchor }), 100],
      [notice({ type: "decision_settled", feature: "recall", anchor, chip: "checked" }), 400],
      [session({ sessionUpdate: "tool_call_update", toolCallId: tool, status: "completed" }), 600]
    ]
    const live = timed.reduce((thread, [action, now]) => reduceBtw(thread, { ...action, receivedAt: now }), run(asked))
    expect(itemsOf(live.exchanges[0].answer)).toMatchObject([
      { type: "tool", call: { startedAt: 100 }, decisions: [{ subject: tool, state: "quiet", took: 300 }] }
    ])
    const [replayed] = itemsOf(run([...asked, ...timed.map(([action]) => action)]).exchanges[0].answer) as ToolItem[]
    const decision = replayed.decisions?.[0]
    expect(decision).toMatchObject({ subject: tool, state: "quiet" })
    expect([replayed.call.startedAt, decision?.state === "quiet" ? decision.took : null]).toEqual([undefined, undefined])
  })

  test.each([["answered", ANSWERED], ["cancelled", CANCELLED], ["failed", FAILED]])("each request shows its prefill until its response begins, and a question that %s clears it", (_outcome, ended) => {
    const total = 4_000
    const read = (processed: number, receivedAt: number, of = total): Heard => ({ type: "update", receivedAt, update: btwUpdateSchema.parse({
      ...STARTED, type: "event", notification: { sessionId: STARTED.sessionId, runId: null, event: { type: "prompt_progress", processed, total: of, cache: 0 } }
    }) })
    const prefill = (thread: BtwThread) => thread.exchanges[0].answer.prefill
    const reading = run([read(0, 0), read(1_000, 500)], run(asked))
    expect(prefill(reading)).toMatchObject({ progress: { processed: 1_000, total }, rate: { perSecond: 2_000 } })
    const responding = run([read(0, 600, 0), ...updates], reading)
    expect(prefill(responding).progress).toBeNull()
    const next = run([read(2_000, 1_000)], responding)
    expect(prefill(next)).toMatchObject({ progress: { processed: 2_000, total }, rate: { perSecond: null } })
    expect(prefill(run([{ type: "ended", ended }], next))).toBe(NO_PREFILL)
  })

  test("an answer with nothing streamed shows the answer", () => {
    const [exchange] = run([...asked, { type: "ended", ended: ANSWERED }]).exchanges
    expect(exchange.outcome).toBe("answered")
    expect(itemsOf(exchange.answer)).toMatchObject([{ type: "message", role: "agent", text: ANSWERED.answer }])
  })

  test("an answer after streamed text keeps the text", () => {
    const thread = run([...asked, ...updates, { type: "ended", ended: ANSWERED }])
    expect(itemsOf(thread.exchanges[0].answer).filter((item) => item.type === "message" && item.role === "agent")).toMatchObject([{ text: textOf(REPLY) }])
    expect(btwRunning(thread)).toBe(false)
  })

  test.each([
    ["cancelled", CANCELLED, undefined],
    ["failed", FAILED, FAILED.error]
  ])("a %s question keeps what streamed", (outcome, ended, error) => {
    const [exchange] = run([...asked, ...updates.slice(0, 1), { type: "ended", ended }]).exchanges
    expect(exchange.outcome).toBe(outcome as BtwEnded["outcome"])
    expect(exchange.error).toBe(error)
    expect(itemsOf(exchange.answer)[0]).toMatchObject({ role: "thought" })
  })

  test("a refusal fails the question with the server's words", () => {
    const thread = run([
      { type: "asked", key: KEY, question: QUESTION },
      { type: "refused", key: KEY, error: NOT_YET }
    ])
    expect(thread.exchanges[0]).toMatchObject({ outcome: "failed", error: NOT_YET, asideId: null })
    expect(btwRunning(thread)).toBe(false)
  })

  test("steps that arrive before the answer to the ask join the question", () => {
    const thread = run([
      { type: "asked", key: KEY, question: QUESTION },
      ...updates.slice(0, 1),
      { type: "accepted", key: KEY, asideId: ASIDE_ID }
    ])
    expect(thread.exchanges).toHaveLength(1)
    expect(thread.exchanges[0]).toMatchObject({
      question: QUESTION,
      asideId: ASIDE_ID,
    })
    expect(itemsOf(thread.exchanges[0].answer)).toMatchObject([{ type: "message", role: "thought" }])
  })

  test.each([true, false])("catch-up takes the started header (early notice: %p)", (early) => {
    const pending = run([{ type: "asked", key: KEY, question: "", catchUp: true }])
    expect(pending.exchanges[0].question).toBe(CATCHUP_QUESTION)
    const started: BtwAction = { type: "started", started: { ...STARTED, question: `${CATCHUP_QUESTION}: retry` } }
    const [exchange] = run(early ? [started, asked[1]] : [asked[1], started], pending).exchanges
    expect(exchange.question).toBe(`${CATCHUP_QUESTION}: retry`)
  })

  test("a question asked elsewhere shows with its asker, run and thread", () => {
    const [exchange] = run([
      { type: "started", started: STARTED },
      ...updates,
      { type: "ended", ended: ANSWERED }
    ]).exchanges
    expect(exchange).toMatchObject({
      question: STARTED.question,
      from: STARTED.controller!.label,
      runId: STARTED.runId,
      threadId: STARTED.threadId,
      outcome: "answered"
    })
  })

  test("a question the terminal asked names the terminal", () => {
    const { controller: _, ...started } = STARTED
    const [exchange] = run([{ type: "started", started }]).exchanges
    expect(exchange.from).toBe(TERMINAL_ASKER)
  })

  test("a question heard only after it started shows without its text", () => {
    const [exchange] = run([...updates, { type: "ended", ended: ANSWERED }]).exchanges
    expect(exchange).toMatchObject({ question: null, asideId: ASIDE_ID, outcome: "answered" })
  })

  test("this tab's question heard starting before its answer stays its own", () => {
    const thread = run([
      { type: "asked", key: KEY, question: QUESTION },
      { type: "started", started: STARTED },
      { type: "accepted", key: KEY, asideId: ASIDE_ID, runId: STARTED.runId }
    ])
    expect(thread.exchanges).toHaveLength(1)
    expect(thread.exchanges[0]).toMatchObject({ key: KEY, threadId: STARTED.threadId })
    expect(thread.exchanges[0].from).toBeUndefined()
  })

  test("a new thread clears the questions and starts the next one afresh", () => {
    const cleared = run([...asked, { type: "ended", ended: ANSWERED }, { type: "new-thread" }])
    expect(cleared).toEqual({ exchanges: [], fresh: true })
    expect(run([{ type: "asked", key: KEY, question: QUESTION }], cleared).fresh).toBe(false)
  })
})

describe("a summary of the thread", () => {
  const FORM_ID = 7
  const OTHER_FORM_ID = 8
  const TASK = "task-1"
  const OTHER_TASK = "task-2"
  const requestOf = (summary: BtwOrigin) => (summary === "question" ? FORM_ID : undefined)
  const summarized = (summary: BtwOrigin, ended: BtwEnded, early = false): BtwThread => {
    const askedFor: BtwAction = { type: "asked", key: KEY, question: "", summary, requestId: requestOf(summary) }
    const end: BtwAction = { type: "ended", ended }
    return run(early ? [askedFor, end, asked[1]] : [askedFor, asked[1], end])
  }
  const answered = (taskId?: string, clarifying?: boolean): BtwThread =>
    run([{ type: "asked", key: KEY, question: QUESTION, taskId, clarifying }, asked[1], { type: "ended", ended: ANSWERED }])
  const foreignRun = (thread: BtwThread, taskId?: string, clarifying?: boolean): BtwThread =>
    run([{ type: "ended", ended: { ...ANSWERED, asideId: "foreign", taskId, clarifying } }], thread)

  test.each<[string, BtwOrigin, BtwEnded, boolean, BtwResult | null]>([
    ["an answered chat summary offers its text", "chat", ANSWERED, false, { origin: "chat", text: ANSWERED.answer! }],
    ["a plan revision that ended before its ask was accepted offers its text", "plan", ANSWERED, true, { origin: "plan", text: ANSWERED.answer! }],
    ["a suggestion offers its answers", "question", SUGGESTED, false, { origin: "question", suggestion: SUGGESTED.suggestion! }],
    ["a suggestion that ended before its ask was accepted offers its answers", "question", SUGGESTED, true, { origin: "question", suggestion: SUGGESTED.suggestion! }],
    ["a suggestion that did not fit the form offers none", "question", ANSWERED, false, { origin: "question", suggestion: null }],
    ["a blank chat summary offers nothing", "chat", { ...ANSWERED, answer: " \n" }, false, null],
    ["a cancelled chat summary offers nothing", "chat", CANCELLED, false, null],
    ["a failed suggestion offers nothing", "question", FAILED, false, null],
  ])("%s", (_name, summary, ended, early, result) => {
    const thread = summarized(summary, ended, early)
    expect(thread.exchanges).toHaveLength(1)
    expect(thread.exchanges[0].question).toBe(SUMMARY_ACTIONS[summary])
    expect(btwResult(thread, summary, requestOf(summary))).toEqual(result)
  })

  test("another tab's summary, a later question, or one used offers nothing", () => {
    const elsewhere = run([{ type: "started", started: STARTED }, { type: "ended", ended: ANSWERED }])
    const later = run([{ type: "asked", key: "next", question: QUESTION }], summarized("chat", ANSWERED))
    const used = reduceBtw(summarized("chat", ANSWERED), { type: "used" })
    expect([elsewhere, later, used].map((thread) => btwResult(thread, "chat", undefined))).toEqual([null, null, null])
  })

  test.each<[string, BtwOrigin, BtwOrigin, number | undefined]>([
    ["a chat summary in a panel opened from the plan", "chat", "plan", undefined],
    ["a plan revision in a panel opened from the chat", "plan", "chat", undefined],
    ["a chat summary in a panel opened from a form", "chat", "question", FORM_ID],
    ["a suggestion in a panel opened from the chat", "question", "chat", undefined],
    ["a suggestion in a panel opened from another form", "question", "question", OTHER_FORM_ID],
  ])("%s offers nothing", (_name, summary, origin, requestId) => {
    const ended = summary === "question" ? SUGGESTED : ANSWERED
    expect(btwResult(summarized(summary, ended), origin, requestId)).toBeNull()
    expect(btwResult(summarized(summary, ended, true), origin, requestId)).toBeNull()
  })

  test.each<[string, string | undefined, BtwThread]>([
    ["an empty thread", undefined, EMPTY_THREAD],
    ["a thread that asked here about a task", TASK, answered(TASK)],
    ["a thread that only clarified a task's form", undefined, answered(TASK, true)],
    ["a conversation thread another tab's task run follows", undefined, foreignRun(answered(), OTHER_TASK)],
    ["a task thread another tab's task run follows", TASK, foreignRun(answered(TASK), OTHER_TASK)],
    ["a task thread a clarification follows", TASK, run([{ type: "asked", key: "clarify", question: QUESTION, clarifying: true }], answered(TASK))],
  ])("%s follows task %p", (_name, task, thread) => {
    expect(btwTask(thread)).toBe(task)
  })

  test.each<[string, string | null, BtwThread, BtwOrigin, boolean, string | undefined]>([
    ["an empty thread for the chat", NOTHING_TO_SUMMARIZE, EMPTY_THREAD, "chat", false, undefined],
    ["an answered thread for the plan", null, answered(), "plan", false, undefined],
    ["a failed thread for the chat", NOTHING_TO_SUMMARIZE, run([...asked, { type: "ended", ended: FAILED }]), "chat", false, undefined],
    ["an answered task for the chat about it", null, answered(TASK), "chat", false, TASK],
    ["an answered task for the chat about the conversation", NOTHING_TO_SUMMARIZE, answered(TASK), "chat", false, undefined],
    ["only a clarification answered for the chat", NOTHING_TO_SUMMARIZE, answered(undefined, true), "chat", false, undefined],
    ["only another tab's clarification answered for the plan", NOTHING_TO_SUMMARIZE, foreignRun(EMPTY_THREAD, undefined, true), "plan", false, undefined],
    ["only another task's run answered for the chat", NOTHING_TO_SUMMARIZE, foreignRun(EMPTY_THREAD, OTHER_TASK), "chat", false, undefined],
    ["another tab's answer about the conversation for the chat", null, foreignRun(EMPTY_THREAD), "chat", false, undefined],
    ["an empty thread for a form it can fill", null, EMPTY_THREAD, "question", true, undefined],
    ["a form it cannot fill", UNSUGGESTABLE, answered(), "question", false, undefined],
  ])("%s is refused with %p", (_name, refusal, thread, origin, suggested, taskId) => {
    expect(summaryRefusal(thread, origin, suggested, taskId)).toBe(refusal)
  })
})
