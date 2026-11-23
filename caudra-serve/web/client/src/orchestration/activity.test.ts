import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { listedChild } from "@/chat/children/session"
import { emptySession } from "@/chat/reducer"
import type { Ask, ChatSession, Subagent } from "@/chat/types"
import type { SessionStatus } from "@/events/stream"
import { taskListResultSchema } from "@/sessions/meta"
import { NO_CONTROLS } from "@/store/controls"

import { activityOf, type ActivityState } from "./activity"
import type { Task, TaskList } from "./model"

const SESSION = "parent"
const ROSTER_LABEL = "Review the change"
const CHAT_LABEL = "Fixing the test"
const STATUS_NAME = "fixer"
const ASKER = "child-asking"
const ASKER_LABEL = "Ask about the flake"

const list = taskListResultSchema.parse(JSON.parse(readFileSync(new URL("../../../src/sessions/fixtures/acp/task-list-result.json", import.meta.url), "utf8")))
const agentTask = list.tasks[0]
const TASK = agentTask.task_id

function listing(tasks: Task[], roster: TaskList["workflows"][number]["roster"] = []): TaskList {
  return { tasks, workflows: list.workflows.map((run) => ({ ...run, roster })) }
}

function row(id: string, label: string, more: Partial<Subagent> = {}): Subagent {
  return { ...listedChild(agentTask), id, label, ...more }
}

function status(more: Partial<SessionStatus> = {}): SessionStatus {
  return { session: SESSION, state: null, subagents: [], more: 0, holder: null, ...more }
}

function state(session: Partial<ChatSession>, told?: SessionStatus): ActivityState {
  return { sessionControls: {}, statuses: told === undefined ? {} : { [SESSION]: told }, sessions: { [SESSION]: { ...emptySession(SESSION, null), ...session } } }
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
    const shell = (taskId: string, callId: string, state = "running"): Task => ({ ...agentTask, kind: "shell", task_id: taskId, call_id: callId, label: `run ${taskId}`, state })
    const listed = listing([shell("shell-1", "call-1"), shell("shell-2", "call-2"), shell("shell-3", "call-3", "completed")])
    const said = status({ shells: 3, running_shells: [{ call_id: "call-1", task: "shell-1" }, { call_id: "call-4", subagent: TASK }] })
    const { shells } = activityOf(state({}, said), SESSION, listed)
    expect(shells.count).toBe(3)
    expect(shells.rows).toEqual([
      { callId: "call-1", subagentId: null, taskId: "shell-1", label: "run shell-1" },
      { callId: "call-4", subagentId: TASK, taskId: null, label: null },
      { callId: "call-2", subagentId: null, taskId: "shell-2", label: "run shell-2" },
    ])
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
