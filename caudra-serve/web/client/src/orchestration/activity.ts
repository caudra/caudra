import { unseenFailures } from "@/acp/controls"
import { askerOf } from "@/chat/children/standing"
import type { ChatSession } from "@/chat/types"
import type { SessionStatus } from "@/events/stream"
import { controlsOf, type ControlsState } from "@/store/controls"

import { ACTIVE_STATES, taskAgent, type TaskList } from "./model"

const AGENT_KIND = "agent"
const SHELL_KIND = "shell"
const CANCELLING = "cancelling"
const RUNNING = "running"
const ACTIVE_RUN = "active"
const WORKING_ROSTER = new Set(["pending", "running"])
const MS_PER_SECOND = 1000

/** A subagent still at work, as a row of the running list shows it. */
export interface RunningAgent {
  taskId: string
  /** The key of the conversation that shows it. */
  open: string
  label: string
  /** As a status pill names it: queued, pending, running or cancelling. */
  state: string
  /** When it started, in epoch ms, where known. */
  startedAt: number | null
  /** The latest line of what it does, where known. */
  activity: string | null
}

/** A shell command still running: by the call that started it, in a child's
 * conversation when `subagentId` is set, and as a background task when `taskId` is. */
export interface RunningShell {
  callId: string | null
  subagentId: string | null
  taskId: string | null
  /** The task's label, where it runs as one. */
  label: string | null
}

/** A subagent an open question, form or permission waits on. */
export interface WaitingChild {
  subagentId: string
  label: string
}

/** How many there are, and the rows this page can name of them; fewer rows than `count` leaves some unnamed. */
export interface Counted<Row> {
  count: number
  rows: Row[]
}

/** What a session runs and waits on beyond its own turn. */
export interface Activity {
  agents: Counted<RunningAgent>
  shells: Counted<RunningShell>
  waiting: WaitingChild[]
  /** Armed automations as the last listing said, null before one, and the failed firings not yet shown. */
  automations: { armed: number | null; unseenFailures: number }
  /** The event stream tells the counts; false where it holds no word of the session or its holder's link
   * ended, so they are what this page holds. */
  live: boolean
}

export type ActivityState = Pick<ControlsState, "sessionControls"> & {
  statuses: Record<string, SessionStatus>
  sessions: Record<string, ChatSession>
}

type Claims = Map<string, RunningAgent | null>

function claim(claims: Claims, taskId: string, row: RunningAgent | null) {
  if (!claims.has(taskId)) claims.set(taskId, row)
}

function rosterEntry(entry: unknown): { taskId: string; label: string; state: string } | null {
  if (entry === null || typeof entry !== "object" || Array.isArray(entry)) return null
  const { task_id: taskId, label, state } = entry as Record<string, unknown>
  if (typeof taskId !== "string" || typeof state !== "string") return null
  return { taskId, label: typeof label === "string" ? label : taskId, state }
}

/** Each subagent at work, once, by the first source that names it: the task
 * runtime, then a workflow run's roster, then the chat, then the event
 * stream. A source that names one as no longer working claims it too, and
 * a listed task claims the row of its live child. */
function runningAgents(session: ChatSession | undefined, listed: TaskList | null, status: SessionStatus | undefined): RunningAgent[] {
  const claims: Claims = new Map()
  const rows = session?.subagents ?? []
  const doingOf = (taskId: string) => rows.find((row) => row.id === taskId)?.activity ?? null
  for (const task of listed?.tasks ?? []) {
    if (task.kind !== AGENT_KIND) continue
    const live = taskAgent(task, rows)
    const working = ACTIVE_STATES.has(task.state) || task.state === CANCELLING
    const open = live?.id ?? task.task_id
    claim(claims, task.task_id, working ? { taskId: task.task_id, open, label: task.label, state: task.state, startedAt: task.created_at * MS_PER_SECOND, activity: live?.activity ?? null } : null)
    if (open !== task.task_id) claim(claims, open, null)
  }
  for (const run of listed?.workflows ?? []) {
    for (const entry of run.roster.map(rosterEntry)) {
      if (entry === null) continue
      const working = run.status === ACTIVE_RUN && WORKING_ROSTER.has(entry.state)
      claim(claims, entry.taskId, working ? { ...entry, open: entry.taskId, startedAt: null, activity: doingOf(entry.taskId) } : null)
    }
  }
  for (const row of rows) {
    const working = row.state === "working"
    claim(claims, row.id, working ? { taskId: row.id, open: row.id, label: row.label, state: row.stopping ? CANCELLING : RUNNING, startedAt: row.startedAt ?? null, activity: row.activity } : null)
  }
  for (const told of status?.subagents ?? []) {
    claim(claims, told.id, { taskId: told.id, open: told.id, label: told.name, state: RUNNING, startedAt: told.started_at_ms, activity: null })
  }
  const running = [...claims.values()].filter((row) => row !== null)
  return running.sort((a, b) => (a.startedAt ?? Infinity) - (b.startedAt ?? Infinity))
}

/** Every running shell once: those the event stream names, then the
 * background shell tasks it does not, as a command moved into one is named
 * by the call that started it. */
function runningShells(listed: TaskList | null, status: SessionStatus | undefined): RunningShell[] {
  const tasks = (listed?.tasks ?? []).filter((task) => task.kind === SHELL_KIND && (ACTIVE_STATES.has(task.state) || task.state === CANCELLING))
  const told = (status?.running_shells ?? []).map((shell): RunningShell => ({
    callId: shell.call_id,
    subagentId: shell.subagent ?? null,
    taskId: shell.task ?? null,
    label: tasks.find((task) => task.task_id === shell.task || task.call_id === shell.call_id)?.label ?? null,
  }))
  const unnamed = tasks.filter((task) => !told.some((shell) => shell.taskId === task.task_id || shell.callId === task.call_id))
  return [...told, ...unnamed.map((task) => ({ callId: task.call_id, subagentId: null, taskId: task.task_id, label: task.label }))]
}

/** The subagents open asks wait on, each once, in the order they asked. The session's own asks are none of them. */
function waitingChildren(session: ChatSession | undefined): WaitingChild[] {
  if (session === undefined) return []
  const waiting: WaitingChild[] = []
  for (const ask of session.asks) {
    const subagentId = askerOf(session, ask)
    if (subagentId === null || waiting.some((child) => child.subagentId === subagentId)) continue
    waiting.push({ subagentId, label: session.subagents.find((row) => row.id === subagentId)?.label || subagentId })
  }
  return waiting
}

/** What the session `sessionId` runs and waits on: its counts from the event
 * stream where it tells them, its rows from what this page holds and the
 * session's task list `listed`, where read. */
export function activityOf(state: ActivityState, sessionId: string, listed: TaskList | null = null): Activity {
  const status = Object.hasOwn(state.statuses, sessionId) ? state.statuses[sessionId] : undefined
  const session = state.sessions[sessionId]
  const agents = runningAgents(session, listed, status)
  const shells = runningShells(listed, status)
  const automations = controlsOf(state, sessionId).automations
  return {
    agents: { count: status === undefined ? agents.length : status.subagents.length + status.more, rows: agents },
    shells: { count: status?.shells ?? shells.length, rows: shells },
    waiting: waitingChildren(session),
    automations: { armed: automations.armed, unseenFailures: unseenFailures(automations) },
    live: status !== undefined && status.offline !== true,
  }
}
