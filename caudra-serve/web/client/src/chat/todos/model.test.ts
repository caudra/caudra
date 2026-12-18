import { describe, expect, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import type { ToolPreview } from "@/acp/structured"
import { childReads, reduceChildren } from "@/chat/children/session"
import { toolKey } from "@/chat/draft"
import { emptySession, reduce } from "@/chat/reducer"
import focusVectors from "@/chat/todos/focus-vectors.json"
import { firstShown, focusIndex, focusOf, hasTodos, MAX_VISIBLE_TODOS, NO_TODOS, progressText, TODO_TOOL, todosBefore, todosOf, todoTarget, todoTip, type TodoStatus } from "@/chat/todos/model"
import type { ChatEvent, ChatSession, ToolItem } from "@/chat/types"
import type { TranscriptPage } from "@/orchestration/model"

const PARENT = "parent"
const CHILD = "find-the-callers"
const LABEL = "Find the callers"
const NOW = 1_000
const FIRST_CALL = "todos-1"
const SECOND_CALL = "todos-2"
const OTHER = "map-the-callees"

type Item = { content: string; status: "pending" | "in_progress" | "completed" | "cancelled"; priority: "high" | "medium" | "low" }
const item = (content: string, status: Item["status"]): Item => ({ content, status, priority: "medium" })

const FIRST: Item[] = [item("Read the parser", "in_progress"), item("Fix the bug", "pending")]
const SECOND: Item[] = [item("Read the parser", "completed"), item("Fix the bug", "in_progress"), item("Port the old flag", "cancelled")]
const DRAFTED: Item[] = [item("Read the parser", "completed"), item("Fix the bug", "completed")]
const PLAN: ChatSession["plan"] = [{ content: "Plan step", priority: "low", status: "pending" }]
const NOTHING_NEW: ToolPreview = { preview: null, size: null, body: null, roster: null, todos: null, patch: null, delegations: [], complete: false }

type ToolUpdate = Extract<SessionUpdate, { sessionUpdate: "tool_call" | "tool_call_update" }>

function says(update: SessionUpdate): ChatEvent {
  return { type: "update", update }
}

function wire(id: string, status: ToolUpdate["status"] | null, meta: Record<string, unknown>, sessionUpdate: ToolUpdate["sessionUpdate"] = "tool_call_update"): ChatEvent {
  return says({ sessionUpdate, toolCallId: id, title: TODO_TOOL, ...(status === null ? {} : { status }), _meta: { caudra: { toolName: TODO_TOOL, ...meta } } } as ToolUpdate)
}

const prompt = (id: string): ChatEvent => says({ sessionUpdate: "user_message_chunk", messageId: id, content: { type: "text", text: "Plan it." } })
const written = (id: string, todos: Item[]): ChatEvent => wire(id, "completed", { output: { TodoList: todos } }, "tool_call")
const drafting = (id: string): ChatEvent => wire(id, "pending", { stage: "drafting" }, "tool_call")
const draftFrame = (id: string, todos: Item[]): ChatEvent => wire(id, null, { preview: { ...NOTHING_NEW, todos } })
const plan = (entries: ChatSession["plan"]): ChatEvent => says({ sessionUpdate: "plan", entries })

/** The session after `events`, as the machine applies them: live ones to a ready session, a load's to one that is not. */
function session(events: ChatEvent[], now: number | null = NOW, base = emptySession(PARENT, null)): ChatSession {
  return reduceChildren(reduce(base, events, now), events, now, now !== null)
}

function spawned(childSessionId: string): ChatEvent {
  return { type: "subagent", report: { sessionId: PARENT, subagentId: CHILD, label: LABEL, state: "working", childSessionId, parentToolCallId: "delegate" } }
}

const inChild = (event: ChatEvent): ChatEvent => ({ type: "child", subagentId: CHILD, event })

describe("the list a conversation shows", () => {
  test("is the latest todo_write's output, cancelled items kept, over an older list and the plan", () => {
    const shown = session([prompt("u1"), written(FIRST_CALL, FIRST), plan(PLAN), prompt("u2"), written(SECOND_CALL, SECOND)])

    expect(todosOf(shown, null)).toEqual(SECOND)
  })

  test("reads the same after a reload replays the calls", () => {
    expect(todosOf(session([prompt("u1"), written(FIRST_CALL, FIRST)], null), null)).toEqual(FIRST)
  })

  test("follows a list the model is still writing through frames that leave it as it was", () => {
    const shown = session([written(FIRST_CALL, FIRST), drafting(SECOND_CALL), draftFrame(SECOND_CALL, DRAFTED), wire(SECOND_CALL, null, { preview: NOTHING_NEW })])

    expect(todosOf(shown, null)).toEqual(DRAFTED)
  })

  test.each([
    ["fails", wire(SECOND_CALL, "failed", {})],
    ["is cancelled", wire(SECOND_CALL, "failed", { outcome: "cancelled" })],
    ["is left behind", wire(SECOND_CALL, "failed", { outcome: "cancelled", provenance: "abandoned", abandoned: { reason: "stream_reset", finished: false } })],
    ["succeeds without writing one", wire(SECOND_CALL, "completed", {})],
  ])("drops a drafted list whose call %s, for the list before it", (_, ended) => {
    const drafted = session([written(FIRST_CALL, FIRST), drafting(SECOND_CALL), draftFrame(SECOND_CALL, DRAFTED)])
    const after = session([written(FIRST_CALL, FIRST), drafting(SECOND_CALL), draftFrame(SECOND_CALL, DRAFTED), ended])

    expect(todosOf(drafted, null)).toEqual(DRAFTED)
    expect(todosOf(after, null)).toEqual(FIRST)
  })

  test("falls back to the plan of an agent that never calls todo_write, which takes no row", () => {
    const shown = session([prompt("u1"), plan(PLAN)])

    expect(todosOf(shown, null)).toBe(PLAN)
    expect(shown.turns.byId[shown.turns.order[0]].items).toEqual([])
  })

  test("is empty, the same empty list every time, without a list or a session", () => {
    expect(todosOf(session([prompt("u1")]), null)).toBe(NO_TODOS)
    expect(todosOf(undefined, null)).toBe(NO_TODOS)
  })

  test("stays the same array while text streams after it", () => {
    const before = session([prompt("u1"), written(FIRST_CALL, FIRST)])
    const after = reduce(before, [says({ sessionUpdate: "agent_message_chunk", messageId: "a1", content: { type: "text", text: "Working." } })], NOW)

    expect(todosOf(after, null)).toBe(todosOf(before, null))
  })

  const BATCH_CALL = "batch-1"
  const batchEntry = (status: "Success" | "Error") => ({ tool: TODO_TOOL, effect: "isolated", summary: "", status, output: { TodoList: SECOND } }) as const
  const batchStarted = says({ sessionUpdate: "tool_call", toolCallId: BATCH_CALL, title: "Batching 1 tool", status: "in_progress", _meta: { caudra: { toolName: "batch" } } })
  const batchProgress = (status: "Success" | "Error", index = 0): ChatEvent => ({
    type: "structured",
    notification: { sessionId: PARENT, runId: 1, event: { type: "batch_progress", id: BATCH_CALL, index, entry: batchEntry(status) } },
  })
  const batchSaved = (status: "Success" | "Error"): ChatEvent =>
    says({ sessionUpdate: "tool_call", toolCallId: BATCH_CALL, title: "Batching 1 tool", status: "completed", _meta: { caudra: { toolName: "batch", output: { Batch: { entries: [batchEntry(status)], text: "" } } } } })

  test("out-of-order batch progress keeps the last successful list across missing entries", () => {
    const live = session([prompt("u1"), written(FIRST_CALL, FIRST), batchStarted, batchProgress("Error", 2)])
    expect(todosOf(live, null)).toEqual(FIRST)
    const updated = reduce(live, [batchProgress("Success", 0)], NOW)
    expect(todosOf(updated, null)).toEqual(SECOND)
  })

  test.each([
    ["Success", SECOND],
    ["Error", FIRST],
  ] as const)("follows a todo_write a batch ran after a direct one, live and after a reload, once the child's status is %s", (status, expected) => {
    const live = session([prompt("u1"), written(FIRST_CALL, FIRST), batchStarted, batchProgress(status)])
    const reloaded = session([prompt("u1"), written(FIRST_CALL, FIRST), batchSaved(status)], null)

    expect(todosOf(live, null)).toEqual(expected)
    expect(todosOf(reloaded, null)).toEqual(expected)
  })
})

describe("a child's list", () => {
  test("comes from the conversation of a child with a session of its own, apart from the parent's", () => {
    const shown = session([written(FIRST_CALL, FIRST), spawned(`${PARENT}/${CHILD}`), inChild(written(SECOND_CALL, SECOND))])

    expect(todosOf(shown, CHILD)).toEqual(SECOND)
    expect(todosOf(shown, null)).toEqual(FIRST)
  })

  const savedCall: SessionUpdate = { sessionUpdate: "tool_call", toolCallId: SECOND_CALL, title: TODO_TOOL, status: "completed", _meta: { caudra: { toolName: TODO_TOOL, messageIndex: 0, output: { TodoList: SECOND } } } }
  const savedText: SessionUpdate = { sessionUpdate: "agent_message_chunk", messageId: "a1", content: { type: "text", text: "Working." } }

  /** The parent after a reload whose child's last saved page, from `start`, holds `updates`, and the page's read, if `answered`. */
  function reloaded(start: number, updates: SessionUpdate[], answered = true): ChatSession {
    const loaded = { ...session([spawned(`${PARENT}/${CHILD}`)], null), readiness: "ready" as const }
    const { session: reading, reads } = childReads(loaded)
    if (!answered) return reading
    const page: TranscriptPage = {
      taskId: CHILD,
      invocationId: "invocation-1",
      updates,
      nextCursor: null,
      prevCursor: start === 0 ? null : Math.max(0, start - 1),
      total: start + 1,
      snapshotId: "snapshot-1",
      snapshotChanged: false,
      stableIds: true,
      start,
      end: start + 1,
      saved: [],
      settled: [],
      finished: false,
      dropped: false,
    }
    return session([{ type: "child-page", subagentId: CHILD, read: reads[0].read, page }], NOW, reading)
  }

  test("comes from a child's saved pages after a reload", () => {
    expect(todosOf(reloaded(0, [savedCall]), CHILD)).toEqual(SECOND)
  })

  test.each([
    ["no held page has one and earlier pages are not held", reloaded(50, [savedText]), 50],
    ["a held page has one", reloaded(50, [savedCall]), null],
    ["the held pages start at the first message", reloaded(0, [savedText]), null],
    ["a read is out", reloaded(50, [savedText], false), null],
  ])("is read back for where %s", (_, shown, before) => {
    expect(todosBefore(shown, CHILD)).toBe(before)
  })

  test("decides whether the conversation in view has a list, the child's apart from its parent's", () => {
    const shown = session([written(FIRST_CALL, FIRST), spawned(`${PARENT}/${CHILD}`), inChild(written(SECOND_CALL, SECOND))])

    expect(hasTodos(shown, null)).toBe(true)
    expect(hasTodos(shown, CHILD)).toBe(true)
    expect(hasTodos(shown, OTHER)).toBe(false)
    expect(hasTodos(session([prompt("u1")]), null)).toBe(false)
  })
})

describe("the list's words", () => {
  test("count done items only", () => {
    expect(progressText(SECOND)).toBe("1/3")
  })

  test("name the step in progress on hover, else how many are done, and the task a child's list belongs to", () => {
    expect(todoTip(SECOND, null)).toBe("Fix the bug")
    expect(todoTip(DRAFTED, LABEL)).toBe(`Task: ${LABEL}\n2 of 2 todo items done`)
  })

  test("give a todo_write row its progress", () => {
    const call = (session([written(FIRST_CALL, SECOND)]).entities[toolKey(FIRST_CALL)] as ToolItem).call

    expect(todoTarget(call)).toBe("todos · 1/3")
    expect(todoTarget({ ...call, structured: {} })).toBe("todos")
  })
})

describe("the rows the panel shows", () => {
  const many = (working: number, total = 20): Item[] =>
    Array.from({ length: total }, (_, index) => item(`Step ${index}`, index < working ? "completed" : index === working ? "in_progress" : "pending"))
  const half = Math.floor(MAX_VISIBLE_TODOS / 2)

  test.each([
    ["the step in progress", many(5), 5],
    ["the first pending step when none is in progress", [item("A", "completed"), item("B", "cancelled"), item("C", "pending")], 2],
    ["the first row when every step is done", DRAFTED, 0],
  ])("focus on %s", (_, items, focus) => {
    expect(focusIndex(items)).toBe(focus)
  })

  test.each([
    ["near the top, from the first row", 2, 0],
    ["in the middle, with the step mid-panel", 10, 10 - half],
    ["near the end, no further than the last full panel", 19, 20 - MAX_VISIBLE_TODOS],
  ])("start %s", (_, working, first) => {
    expect(firstShown(many(working))).toBe(first)
  })

  test("start at the top of a list shorter than the panel", () => {
    expect(firstShown(many(3, MAX_VISIBLE_TODOS - 1))).toBe(0)
  })
})

describe("the focus a session's status names", () => {
  test.each(focusVectors.cases.map((vector) => [vector.name, vector] as const))("on %s", (_, vector) => {
    const items = vector.statuses.map((status) => ({ content: "", status: status as TodoStatus }))

    expect(focusOf(items)).toBe(vector.focus)
    expect(firstShown(items, focusVectors.window)).toBe(vector.first)
  })
})
