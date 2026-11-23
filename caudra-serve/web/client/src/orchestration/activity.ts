import { unseenFailures } from "@/acp/controls"
import { askerOf } from "@/chat/children/standing"
import { toolKey } from "@/chat/draft"
import { commandOf } from "@/chat/tools/model"
import type { ChatSession, ToolCallState } from "@/chat/types"
import type { SessionStatus } from "@/events/stream"
import { controlsOf, type ControlsState } from "@/store/controls"

import { ACTIVE_STATES, parentInvocation, taskAgent, type Task, type TaskList } from "./model"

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
  /** Whether it runs in the background, null where nothing this page holds says. */
  background: boolean | null
}

/** A shell command still running: by the call that started it, in a child's
 * conversation when `subagentId` is set, and as a background task when `taskId` is. */
export interface RunningShell {
  callId: string
  subagentId: string | null
  taskId: string | null
  /** The task's label where it runs as one, else its call's title. */
  label: string | null
  /** The command it runs, where its task or call says. */
  command: string | null
  /** When it started, in epoch ms, where known. */
  startedAt: number | null
  /** It runs as a background job, out of the turn that started it. */
  background: boolean
  /** As a status pill names it: running or cancelling. */
  state: string
  /** The label of the subagent whose conversation runs it. */
  owner: string | null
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

/** Whether a subagent runs in the background by what `said` of it: so where
 * any says it does, not where one says it holds its turn, else unknown. A
 * chat row that never moved says nothing, as a child can start in the background. */
function modeOf(said: readonly (boolean | undefined)[]): boolean | null {
  if (said.includes(true)) return true
  return said.includes(false) ? false : null
}

/** Each subagent at work, once, by the first source that names it: the task
 * runtime, then a workflow run's roster, then the chat, then the event
 * stream. A source that names one as no longer working claims it too, and
 * a listed task claims the row of its live child. */
function runningAgents(session: ChatSession | undefined, listed: TaskList | null, status: SessionStatus | undefined): RunningAgent[] {
  const claims: Claims = new Map()
  const rows = session?.subagents ?? []
  const rowOf = (id: string) => rows.find((row) => row.id === id)
  const toldOf = (id: string) => status?.subagents.find((told) => told.id === id)
  for (const task of listed?.tasks ?? []) {
    if (task.kind !== AGENT_KIND) continue
    const live = taskAgent(task, rows)
    const working = ACTIVE_STATES.has(task.state) || task.state === CANCELLING
    const open = live?.id ?? task.task_id
    const background = modeOf([task.background, live?.background, toldOf(open)?.background, toldOf(task.task_id)?.background])
    claim(claims, task.task_id, working ? { taskId: task.task_id, open, label: task.label, state: task.state, startedAt: task.created_at * MS_PER_SECOND, activity: live?.activity ?? null, background } : null)
    if (open !== task.task_id) claim(claims, open, null)
  }
  for (const run of listed?.workflows ?? []) {
    for (const entry of run.roster.map(rosterEntry)) {
      if (entry === null) continue
      const working = run.status === ACTIVE_RUN && WORKING_ROSTER.has(entry.state)
      const row = rowOf(entry.taskId)
      const background = modeOf([row?.background, toldOf(entry.taskId)?.background])
      claim(claims, entry.taskId, working ? { ...entry, open: entry.taskId, startedAt: null, activity: row?.activity ?? null, background } : null)
    }
  }
  for (const row of rows) {
    const working = row.state === "working"
    const background = modeOf([row.background, toldOf(row.id)?.background])
    claim(claims, row.id, working ? { taskId: row.id, open: row.id, label: row.label, state: row.stopping ? CANCELLING : RUNNING, startedAt: row.startedAt ?? null, activity: row.activity, background } : null)
  }
  for (const told of status?.subagents ?? []) {
    claim(claims, told.id, { taskId: told.id, open: told.id, label: told.name, state: RUNNING, startedAt: told.started_at_ms, activity: null, background: told.background ?? null })
  }
  const running = [...claims.values()].filter((row) => row !== null)
  return running.sort((a, b) => (a.startedAt ?? Infinity) - (b.startedAt ?? Infinity))
}

/** The call `callId` in the conversation that ran it: the session's own, else
 * the child `subagentId`'s, or the calls its parent was told it made. */
export function shellCall(session: ChatSession | undefined, callId: string, subagentId: string | null): ToolCallState | null {
  if (session === undefined) return null
  const key = toolKey(callId)
  const projected = subagentId !== null && session.children[subagentId]?.includes(key)
  const item = subagentId === null || projected ? session.entities[key] : session.childConversations[subagentId]?.shown.entities[key]
  return item?.type === "tool" ? item.call : null
}

function taskCommand(task: Task | undefined): string | null {
  const shell = task?.shell
  if (shell === null || typeof shell !== "object" || Array.isArray(shell)) return null
  return typeof shell.command === "string" ? shell.command : null
}

/** Every running shell once: those the event stream names, then the
 * background shell tasks it does not, as a command moved into one is named
 * by the call that started it in the same conversation. Each is told by its
 * task and the call in the conversation that runs it. */
function runningShells(session: ChatSession | undefined, listed: TaskList | null, status: SessionStatus | undefined): RunningShell[] {
  const all = listed?.tasks ?? []
  const tasks = all.filter((task) => task.kind === SHELL_KIND && (ACTIVE_STATES.has(task.state) || task.state === CANCELLING))
  const rows = session?.subagents ?? []
  const ownerOf = (task: Task): Task | undefined => {
    const invocation = parentInvocation(task)
    return invocation === null ? undefined : all.find((agent) => agent.invocation_id === invocation)
  }
  const ownerId = (task: Task): string | null => {
    const owner = ownerOf(task)
    return owner === undefined ? null : (taskAgent(owner, rows)?.id ?? owner.task_id)
  }
  const ownerLabel = (subagentId: string | null): string | null => {
    if (subagentId === null) return null
    const agent = all.find((task) => task.kind === AGENT_KIND && (task.task_id === subagentId || task.invocation_id === subagentId))
    return rows.find((row) => row.id === subagentId)?.label ?? agent?.label ?? status?.subagents.find((told) => told.id === subagentId)?.name ?? null
  }
  const shell = (callId: string, subagentId: string | null, taskId: string | null, task: Task | undefined, toldStart = 0): RunningShell => {
    const call = shellCall(session, callId, subagentId)
    return {
      callId,
      subagentId,
      taskId,
      label: task?.label ?? call?.title ?? null,
      command: taskCommand(task) ?? (call === null ? null : commandOf(call.rawInput)),
      startedAt: toldStart > 0 ? toldStart : (call?.startedAt ?? (task === undefined ? null : task.created_at * MS_PER_SECOND)),
      background: taskId !== null,
      state: task?.state === CANCELLING || call?.execution === CANCELLING ? CANCELLING : RUNNING,
      owner: ownerLabel(subagentId),
    }
  }
  const told = (status?.running_shells ?? []).map((said) => {
    const subagentId = said.subagent ?? null
    const task = tasks.find((task) => task.task_id === said.task || (task.call_id === said.call_id && ownerId(task) === subagentId))
    return shell(said.call_id, subagentId, said.task ?? task?.task_id ?? null, task, said.started_at_ms)
  })
  const unnamed = tasks.filter((task) => !told.some((said) => said.taskId === task.task_id || (said.callId === task.call_id && said.subagentId === ownerId(task))))
  return [...told, ...unnamed.map((task) => shell(task.call_id, ownerId(task), task.task_id, task))]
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
  const shells = runningShells(session, listed, status)
  const automations = controlsOf(state, sessionId).automations
  return {
    agents: { count: status === undefined ? agents.length : status.subagents.length + status.more, rows: agents },
    shells: { count: status?.shells ?? shells.length, rows: shells },
    waiting: waitingChildren(session),
    automations: { armed: automations.armed, unseenFailures: unseenFailures(automations) },
    live: status !== undefined && status.offline !== true,
  }
}
