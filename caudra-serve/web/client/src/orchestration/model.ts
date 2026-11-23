import type { z } from "zod"

import type { Subagent } from "@/chat/types"
import { currentTaskId, PREFIX_SEPARATOR, prefixedLegacyId } from "@/lib/typeid"
import type {
  taskBackgroundResultSchema,
  taskGuideResultSchema,
  taskListResultSchema,
  taskTranscriptResultSchema,
  taskTranscriptSavedSchema
} from "@/sessions/meta"

export type TaskList = z.infer<typeof taskListResultSchema>
export type Task = TaskList["tasks"][number]
export type Workflow = TaskList["workflows"][number]
export type Guidance = z.infer<typeof taskGuideResultSchema>
export type BackgroundAnswer = z.infer<typeof taskBackgroundResultSchema>
export type TranscriptPage = z.infer<typeof taskTranscriptResultSchema>
export type TranscriptSaved = z.infer<typeof taskTranscriptSavedSchema>["event"]
export type TranscriptPosition = number | "end"
export const LIST_FEATURE = "task/list"
export const GUIDE_FEATURE = "task/guide"
export const TRANSCRIPT_FEATURE = "task/transcript"
export const TRANSCRIPT_TAIL_FEATURE = "task/transcript/tail"
export const BACKGROUND_FEATURE = "task/background"
export const IN_BACKGROUND_FACT = "in background"
export const FOREGROUND = "Foreground"
export const BACKGROUND = "Background"
export const FOREGROUND_TIP = "Foreground: the turn waits for it"
export const TRANSCRIPT_PAGE_MESSAGES = 50
export const MAX_GUIDANCE_BYTES = 128 * 1024
export const GUIDE_FIELD = "Guide subagent"
export const GUIDANCE_SENT = "Guidance queued for the next step."
export const SEND_GUIDANCE = "Send guidance"
export const REPLACE = "Replace…"
export const REPLACE_CURRENT = "Replace current turn"
export const REPLACE_TIP = "Asks first, then stops the subagent's current turn and starts a new one with this"
export const GUIDANCE_TAKEN = "The subagent took your guidance."
export const GUIDE_PLACEHOLDER = "What should this subagent do next?"
export const GUIDE_HINT = "Send guidance queues your message for the next step. Replace stops the current turn and starts a new one with your message."
export const CONFIRM_REPLACE = "Stop this subagent's current turn and replace it? This cannot undo work already done."
export const KEEP_TURN = "Keep current turn"
export const REPLACEMENT_ACCEPTED = "Replacement accepted."
export const SENDING_GUIDANCE = "Sending…"
export const TASKS_LABEL = "Tasks"
export const BACK_TO_TASKS = "Back to all tasks"
export const REFRESH_TASKS = "Refresh tasks"
export const LOADING_TASKS = "Loading tasks…"
export const NO_TASKS = "No tasks yet. Subagents and background commands appear here when this session starts them."
export const READ_ONLY_TASKS = "This session is read-only. You can inspect its tasks but not guide or stop them."
export const ACTIVE_STATES = new Set(["queued", "running"])
const WORKFLOW_SELECTION = "workflow:"
const INVOCATION_PREFIX = "inv"
const RUN_PREFIX = "run"
const RUN_SEPARATOR = "@"
const SETTLED_STATES: Partial<Record<Subagent["state"], string>> = {
  completed: "completed",
  failed: "failed",
  stopped: "cancelled"
}

/** One run of a task, which a read names to show that run however many followed it. */
export interface TaskRun {
  taskId: string
  invocationId: string
}

/** The key a past run's conversation is kept under, apart from the live child's. */
export function runKey(run: TaskRun): string {
  return `${run.taskId}${RUN_SEPARATOR}${run.invocationId}`
}

export interface TaskNode {
  task: Task
  children: TaskNode[]
  missingParent: boolean
}

/** The invocation of the child that started `task`, where a child started it. */
export function parentInvocation(task: Task): string | null {
  const owner = task.owner
  return owner &&
    typeof owner === "object" &&
    !Array.isArray(owner) &&
    owner.kind === "child" &&
    typeof owner.invocation_id === "string"
    ? owner.invocation_id
    : null
}

export function lineage(tasks: readonly Task[]): TaskNode[] {
  const nodes = new Map(
    tasks.map((task) => [
      task.invocation_id,
      { task, children: [], missingParent: false } as TaskNode
    ])
  )
  const roots: TaskNode[] = []
  for (const node of nodes.values()) {
    const parent = parentInvocation(node.task)
    const visited = new Set([node.task.invocation_id])
    let ancestor = parent
    while (ancestor && !visited.has(ancestor)) {
      visited.add(ancestor)
      const task = nodes.get(ancestor)?.task
      ancestor = task ? parentInvocation(task) : null
    }
    if (parent && nodes.has(parent) && !ancestor) nodes.get(parent)!.children.push(node)
    else {
      node.missingParent = parent !== null
      roots.push(node)
    }
  }
  return roots
}

/** The lineage's tasks in order, each parent before its children, with how deep each sits. */
export function flattened(nodes: TaskNode[]): { node: TaskNode; depth: number }[] {
  const pending = nodes.map((node) => ({ node, depth: 0 })).reverse()
  const rows: { node: TaskNode; depth: number }[] = []
  while (pending.length) {
    const row = pending.pop()!
    rows.push(row)
    for (const node of [...row.node.children].reverse())
      pending.push({ node, depth: row.depth + 1 })
  }
  return rows
}

/** What the Tasks panel's address selects to show `workflow`. */
export function workflowSelection(workflow: Pick<Workflow, "run_id">): string {
  return `${WORKFLOW_SELECTION}${workflow.run_id}`
}

/** Whether the Tasks panel's address `selection` names `task`, or a link
 * from before ids had prefixes does: a bare task slug or base58 invocation. */
export function selectsTask(task: Pick<Task, "task_id" | "invocation_id">, selection: string): boolean {
  return (
    task.task_id === selection ||
    task.invocation_id === selection ||
    task.task_id === currentTaskId(selection) ||
    task.invocation_id === prefixedLegacyId(INVOCATION_PREFIX, selection)
  )
}

/** Whether `selection` names `workflow`, or a link from before run ids had prefixes does. */
export function selectsWorkflow(workflow: Pick<Workflow, "run_id">, selection: string): boolean {
  if (!selection.startsWith(WORKFLOW_SELECTION)) return false
  const run = selection.slice(WORKFLOW_SELECTION.length)
  return workflow.run_id === run || workflow.run_id === `${RUN_PREFIX}${PREFIX_SEPARATOR}${run}`
}

/** The run of `tasks` the Tasks panel's address `selection` names: the run
 * an invocation names, else the newest run of the task it names. */
export function selectedTask(tasks: readonly Task[], selection: string): Task | undefined {
  return tasks.filter((task) => selectsTask(task, selection)).reduce<Task | undefined>((held, task) => (held === undefined || task.created_at > held.created_at ? task : held), undefined)
}

export function taskAgent(task: Pick<Task, "task_id" | "invocation_id">, agents: readonly Subagent[]): Subagent | undefined {
  return agents.find((agent) => agent.id === task.task_id || agent.id === task.invocation_id)
}

export function isTerminal(task: Task): boolean {
  return !ACTIVE_STATES.has(task.state) && task.state !== "cancelling"
}

/** `task` with the state its live child `agent` shows while the list still says it runs: settled once the child ends, cancelling once it stops. */
export function taskState(task: Task, agent: Subagent | undefined): Task {
  if (isTerminal(task) || agent === undefined) return task
  const settled = SETTLED_STATES[agent.state]
  if (settled) return { ...task, state: settled, duration_ms: agent.durationMs ?? task.duration_ms }
  return agent.stopping ? { ...task, state: "cancelling" } : task
}

/** Whether a task of the branch `node` heads still runs. */
export function branchRuns(node: TaskNode): boolean {
  return !isTerminal(node.task) || node.children.some(branchRuns)
}

export function guidanceError(text: string): string | null {
  if (!text.trim()) return "Write a message first."
  if (new TextEncoder().encode(text).length > MAX_GUIDANCE_BYTES)
    return "Keep guidance under 128 KiB."
  return null
}

export type GuideState =
  | { kind: "editing"; error?: string }
  | { kind: "confirming" }
  | { kind: "sending" }
  | { kind: "sent"; guidance: Guidance["guidance"] }
export type GuideEvent =
  | { type: "edit" | "cancel" }
  | { type: "submit"; text: string; interrupt: boolean }
  | { type: "confirm" }
  | { type: "failed"; error: string }
  | { type: "sent"; guidance: Guidance["guidance"] }

export function guideTransition(state: GuideState, event: GuideEvent): GuideState {
  if (state.kind === "sending" && event.type !== "sent" && event.type !== "failed") return state
  switch (event.type) {
    case "edit":
    case "cancel":
      return { kind: "editing" }
    case "failed":
      return { kind: "editing", error: event.error }
    case "sent":
      return { kind: "sent", guidance: event.guidance }
    case "confirm":
      return state.kind === "confirming" ? { kind: "sending" } : state
    case "submit": {
      const error = guidanceError(event.text)
      return error
        ? { kind: "editing", error }
        : { kind: event.interrupt ? "confirming" : "sending" }
    }
  }
}

export function agentBudget(workflow: Workflow) {
  const used = workflow.usage.agents_admitted
  const limit = workflow.agent_budget
  return {
    used,
    limit,
    percent: limit > 0 ? Math.min(100, (used / limit) * 100) : 0,
    remaining: Math.max(0, limit - used)
  }
}

/** Where guidance sent from here stands: sent, waiting in the task's list
 * of guidance, or taken once that list held it and no longer does. */
export type Delivery = "sent" | "waiting" | "taken"

/** `delivery` once the task lists `waiting` pieces of guidance. */
export function nextDelivery(delivery: Delivery, waiting: number): Delivery {
  if (delivery === "taken") return delivery
  if (waiting > 0) return "waiting"
  return delivery === "waiting" ? "taken" : delivery
}

export const DELIVERY_TEXT: Record<Delivery, string> = { sent: GUIDANCE_SENT, waiting: GUIDANCE_SENT, taken: GUIDANCE_TAKEN }

/** A task's state as its badge says it. */
export function stateText(state: string): string {
  return state === "cancelling" ? "Cancelling" : state.replaceAll("_", " ")
}

/** What the button that stops `task` says, while a stop is asked or not. */
export function stopTaskText(task: Pick<Task, "kind" | "state">, busy: boolean): string {
  const shell = task.kind === "shell"
  if (busy || task.state === "cancelling") return shell ? "Stopping…" : "Cancelling…"
  return shell ? "Stop task" : "Cancel subagent"
}

export function elapsed(task: Task, now = Date.now()): string {
  const seconds = Math.max(
    0,
    Math.floor(
      (task.duration_ms ??
        ((ACTIVE_STATES.has(task.state) ? now / 1000 : task.updated_at) - task.created_at) * 1000) /
        1000
    )
  )
  return seconds < 60
    ? `${seconds}s`
    : seconds < 3600
      ? `${Math.floor(seconds / 60)}m ${seconds % 60}s`
      : `${Math.floor(seconds / 3600)}h ${Math.floor((seconds % 3600) / 60)}m`
}
