import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { newConversation } from "@/chat/children/reconcile"
import { listedChild } from "@/chat/children/session"
import { toolKey } from "@/chat/draft"
import { emptySession } from "@/chat/reducer"
import type { Ask, ChatSession, Subagent, ToolItem } from "@/chat/types"
import type { SessionStatus } from "@/events/stream"
import { taskListResultSchema } from "@/sessions/meta"
import { NO_CONTROLS } from "@/store/controls"
import { runAt } from "@/test/transcript"

import { activityOf, type ActivityState } from "./activity"
import type { Task, TaskList } from "./model"

const SESSION = "parent"
const ROSTER_LABEL = "Review the change"
const CHAT_LABEL = "Fixing the test"
const STATUS_NAME = "fixer"
const ASKER = "child-asking"
const ASKER_LABEL = "Ask about the flake"
const CHILD = "child-a"
const CALL_STARTED = 5_000
const TOLD_STARTED = 7_000
const FOREGROUND_COMMAND = "sleep 9\necho done"
const CALL_TITLE = "Run the slow build"

const list = taskListResultSchema.parse(JSON.parse(readFileSync(new URL("../../../src/sessions/fixtures/acp/task-list-result.json", import.meta.url), "utf8")))
const agentTask = list.tasks[0]
const TASK = agentTask.task_id

function listing(tasks: Task[], roster: TaskList["workflows"][number]["roster"] = []): TaskList {
  return { tasks, workflows: list.workflows.map((run) => ({ ...run, roster })) }
}

function row(id: string, label: string, more: Partial<Subagent> = {}): Subagent {
  return { ...listedChild({ ...agentTask, background: false }), id, label, ...more }
}

function status(more: Partial<SessionStatus> = {}): SessionStatus {
  return { session: SESSION, state: null, subagents: [], more: 0, holder: null, ...more }
}

function state(session: Partial<ChatSession>, told?: SessionStatus): ActivityState {
  return { sessionControls: {}, statuses: told === undefined ? {} : { [SESSION]: told }, sessions: { [SESSION]: { ...emptySession(SESSION, null), ...session } } }
}

function shellTask(taskId: string, callId: string, more: Partial<Task> = {}): Task {
  return { ...agentTask, kind: "shell", task_id: taskId, call_id: callId, label: `run ${taskId}`, owner: { kind: "main" }, shell: { command: `make ${taskId}` }, ...more }
}

function shellCall(callId: string): ToolItem {
  const call = { title: CALL_TITLE, toolName: "shell", kind: "execute" as const, ...runAt("in_progress"), startedAt: CALL_STARTED, content: [], rawInput: { command: FOREGROUND_COMMAND }, rawOutput: null, subagentId: null }
  return { type: "tool", key: toolKey(callId), id: callId, early: null, call }
}

function question(requestId: number, subagentId: string | null): Ask {
  return { kind: "question", requestId, nativeId: `question-${requestId}`, message: "Which test?", questions: [], source: null, subagentId }
}

const runtime = listing([agentTask], [{ task_id: TASK, label: ROSTER_LABEL, state: "running" }])
const roster = listing([], [{ task_id: TASK, label: ROSTER_LABEL, state: "running" }])
const chat = [row(TASK, CHAT_LABEL)]
const none: Subagent[] = []
const told = status({ subagents: [{ id: TASK, name: STATUS_NAME, started_at_ms: 0 }] })

describe("the subagents a session runs", () => {
  test.each([
    { name: "the task runtime names it first", listed: runtime, subagents: chat, label: agentTask.label },
    { name: "a workflow roster names it before the chat", listed: roster, subagents: chat, label: ROSTER_LABEL },
    { name: "the chat names it before the event stream", listed: null, subagents: chat, label: CHAT_LABEL },
    { name: "the event stream names one nothing else holds", listed: null, subagents: none, label: STATUS_NAME },
  ])("$name", ({ listed, subagents, label }) => {
    const { agents } = activityOf(state({ subagents }, told), SESSION, listed)
    expect(agents.rows.map((agent) => agent.label)).toEqual([label])
    expect(agents.count).toBe(1)
  })

  test.each([
    { name: "the task runtime says it runs in the background", listed: runtime, subagents: chat, said: undefined, background: true },
    { name: "the chat heard it move to the background though the list says it held its turn", listed: listing([{ ...agentTask, background: false }]), subagents: [row(TASK, CHAT_LABEL, { background: true })], said: undefined, background: true },
    { name: "the task runtime says it holds its turn", listed: listing([{ ...agentTask, background: false }]), subagents: chat, said: undefined, background: false },
    { name: "the event stream says it holds its turn", listed: null, subagents: none, said: false, background: false },
    { name: "a chat row alone proves neither", listed: null, subagents: chat, said: undefined, background: null },
  ])("$name", ({ listed, subagents, said, background }) => {
    const mode = status({ subagents: [{ id: TASK, name: STATUS_NAME, started_at_ms: 0, ...(said !== undefined && { background: said }) }] })
    expect(activityOf(state({ subagents: [...subagents] }, mode), SESSION, listed).agents.rows.map((agent) => agent.background)).toEqual([background])
  })

  test("a task the runtime says ended is not running, however the chat holds it", () => {
    const ended = listing([{ ...agentTask, state: "completed" }])
    expect(activityOf(state({ subagents: chat }), SESSION, ended).agents).toEqual({ count: 0, rows: [] })
  })

  test("a task and the live child it runs as are one row, opened at the child", () => {
    const child = row(agentTask.invocation_id, CHAT_LABEL)
    const both = status({ subagents: [{ id: agentTask.invocation_id, name: STATUS_NAME, started_at_ms: 0 }] })
    const { agents } = activityOf(state({ subagents: [child] }, both), SESSION, listing([agentTask]))
    expect(agents.rows.map(({ taskId, open }) => ({ taskId, open }))).toEqual([{ taskId: TASK, open: agentTask.invocation_id }])
  })

  test("the event stream's count holds the ones it leaves unlisted, beside the rows this page can name", () => {
    const subagents = [row("first", CHAT_LABEL), row("second", CHAT_LABEL)]
    const truncated = status({ subagents: [{ id: "first", name: STATUS_NAME, started_at_ms: 0 }], more: 3 })
    const { agents } = activityOf(state({ subagents }, truncated), SESSION)
    expect(agents.count).toBe(4)
    expect(agents.rows).toHaveLength(2)
  })

  test.each([
    { name: "a session the event stream never told counts what this page holds", told: undefined, count: 1, live: false },
    { name: "an offline holder's counts stand but are not live", told: status({ offline: true }), count: 0, live: false },
    { name: "a told session is live", told: status(), count: 0, live: true },
  ])("$name", ({ told: said, count, live }) => {
    const activity = activityOf(state({ subagents: chat }, said), SESSION)
    expect(activity.agents.count).toBe(count)
    expect(activity.live).toBe(live)
  })
})

describe("the shells a session runs", () => {
  test("each shell shows once, by the call the stream names or the task the runtime lists", () => {
    const listed = listing([shellTask("shell-1", "call-1"), shellTask("shell-2", "call-2"), shellTask("shell-3", "call-3", { state: "completed" })])
    const said = status({ shells: 3, running_shells: [{ call_id: "call-1", task: "shell-1" }, { call_id: "call-4", subagent: TASK }] })
    const { shells } = activityOf(state({}, said), SESSION, listed)
    expect(shells.count).toBe(3)
    expect(shells.rows.map(({ callId, subagentId, taskId }) => ({ callId, subagentId, taskId }))).toEqual([
      { callId: "call-1", subagentId: null, taskId: "shell-1" },
      { callId: "call-4", subagentId: TASK, taskId: null },
      { callId: "call-2", subagentId: null, taskId: "shell-2" },
    ])
  })

  test("a foreground shell is told by its call, a background one by its task and the stream", () => {
    const said = status({ shells: 2, running_shells: [{ call_id: "call-fg" }, { call_id: "call-bg", task: "shell-bg", started_at_ms: TOLD_STARTED }] })
    const session = { entities: { [toolKey("call-fg")]: shellCall("call-fg") } }
    const { shells } = activityOf(state(session, said), SESSION, listing([shellTask("shell-bg", "call-bg", { state: "cancelling" })]))
    expect(shells.rows).toEqual([
      { callId: "call-fg", subagentId: null, taskId: null, label: CALL_TITLE, command: FOREGROUND_COMMAND, startedAt: CALL_STARTED, background: false, state: "running", owner: null },
      { callId: "call-bg", subagentId: null, taskId: "shell-bg", label: "run shell-bg", command: "make shell-bg", startedAt: TOLD_STARTED, background: true, state: "cancelling", owner: null },
    ])
  })

  const inChild = [
    { name: "the child's own conversation", session: { childConversations: { [CHILD]: { ...newConversation(CHILD, null, null, false), shown: { ...emptySession(CHILD, null), entities: { [toolKey("call-x")]: shellCall("call-x") } } } } } },
    { name: "the calls its parent was told it made", session: { entities: { [toolKey("call-x")]: shellCall("call-x") }, children: { [CHILD]: [toolKey("call-x")] } } },
  ]
  test.each(inChild)("a shell a subagent runs names the subagent and is read from $name", ({ session }) => {
    const said = status({ shells: 1, running_shells: [{ call_id: "call-x", subagent: CHILD }] })
    const { shells } = activityOf(state({ ...session, subagents: [row(CHILD, CHAT_LABEL)] }, said), SESSION)
    expect(shells.rows.map(({ owner, command, startedAt }) => ({ owner, command, startedAt }))).toEqual([{ owner: CHAT_LABEL, command: FOREGROUND_COMMAND, startedAt: CALL_STARTED }])
  })

  test("a background shell a subagent started is owned by the subagent the runtime lists as its parent", () => {
    const owner = { ...agentTask, owner: { kind: "main" } }
    const nested = shellTask("shell-n", "call-n", { owner: { kind: "child", invocation_id: owner.invocation_id } })
    const { shells } = activityOf(state({}), SESSION, listing([owner, nested]))
    expect(shells.rows.map(({ subagentId, owner: label, background }) => ({ subagentId, label, background }))).toEqual([{ subagentId: TASK, label: agentTask.label, background: true }])
  })

  test.each([
    { name: "a shell moved to the background shows once while the stream still names its call alone", told: [{ call_id: "call-1" }], rows: [{ taskId: "shell-1", background: true }] },
    { name: "a subagent's call of the same id is another shell", told: [{ call_id: "call-1", subagent: CHILD }], rows: [{ taskId: null, background: false }, { taskId: "shell-1", background: true }] },
  ])("$name", ({ told: running, rows }) => {
    const { shells } = activityOf(state({}, status({ shells: rows.length, running_shells: [...running] })), SESSION, listing([shellTask("shell-1", "call-1")]))
    expect(shells.rows.map(({ taskId, background }) => ({ taskId, background }))).toEqual([...rows])
  })

  test("a shell nothing else names shows what the stream says, and no clock", () => {
    const { shells } = activityOf(state({}, status({ shells: 1, running_shells: [{ call_id: "call-z", started_at_ms: 0 }] })), SESSION)
    expect(shells.rows).toEqual([{ callId: "call-z", subagentId: null, taskId: null, label: null, command: null, startedAt: null, background: false, state: "running", owner: null }])
  })

  test("a stream that only counts its shells names none of them", () => {
    expect(activityOf(state({}, status({ shells: 3 })), SESSION).shells).toEqual({ count: 3, rows: [] })
  })
})

describe("the subagents a session waits on", () => {
  test("each child with an open ask shows once, and the session's own asks none", () => {
    const permission: Ask = { kind: "permission", requestId: 3, toolCall: { toolCallId: "main-call" }, options: [] }
    const asks = [question(1, ASKER), question(2, ASKER), question(4, null), permission]
    const { waiting } = activityOf(state({ subagents: [row(ASKER, ASKER_LABEL)], asks }), SESSION)
    expect(waiting).toEqual([{ subagentId: ASKER, label: ASKER_LABEL }])
  })
})

describe("the automations a session runs", () => {
  test("armed ones and unseen failed firings show, before any listing too", () => {
    const watched = { ...state({}), sessionControls: { [SESSION]: { ...NO_CONTROLS, automations: { armed: null, failed: ["fire-1", "fire-2"], seen: 1 } } } }
    expect(activityOf(watched, SESSION).automations).toEqual({ armed: null, unseenFailures: 1 })
  })
})
