import type { SessionUpdate } from "@agentclientprotocol/sdk"
import type { z } from "zod"

import { emptySession, reduce } from "@/chat/reducer"
import type { Subagent } from "@/chat/types"
import type {
  taskGuideResultSchema,
  taskListResultSchema,
  taskTranscriptResultSchema,
  taskTranscriptSavedSchema
} from "@/sessions/meta"

export type TaskList = z.infer<typeof taskListResultSchema>
export type Task = TaskList["tasks"][number]
export type Workflow = TaskList["workflows"][number]
export type Guidance = z.infer<typeof taskGuideResultSchema>
export type TranscriptPage = z.infer<typeof taskTranscriptResultSchema>
export type TranscriptSaved = z.infer<typeof taskTranscriptSavedSchema>["event"]
export type TranscriptPosition = number | "end"
export const LIST_FEATURE = "task/list"
export const GUIDE_FEATURE = "task/guide"
export const TRANSCRIPT_FEATURE = "task/transcript"
export const TRANSCRIPT_TAIL_FEATURE = "task/transcript/tail"
export const TRANSCRIPT_PAGE_MESSAGES = 50
export const MAX_GUIDANCE_BYTES = 128 * 1024
export const ACTIVE_STATES = new Set(["queued", "running"])
const SETTLED_STATES: Partial<Record<Subagent["state"], string>> = {
  completed: "completed",
  failed: "failed",
  stopped: "cancelled"
}

export interface TaskNode {
  task: Task
  children: TaskNode[]
  missingParent: boolean
}

function parentInvocation(task: Task): string | null {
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

export function taskAgent(task: Task, agents: readonly Subagent[]): Subagent | undefined {
  return agents.find((agent) => agent.id === task.task_id || agent.id === task.invocation_id)
}

export function guidanceReason(task: Task): string | null {
  if (task.kind !== "agent") return "Only subagents accept guidance."
  if (task.state === "cancelling") return "This subagent is stopping."
  if (!ACTIVE_STATES.has(task.state)) return "This subagent has finished."
  return null
}

export function isTerminal(task: Task): boolean {
  return !ACTIVE_STATES.has(task.state) && task.state !== "cancelling"
}

export function taskState(
  task: Task,
  agent: Subagent | undefined,
  cancelling: ReadonlySet<string>
): Task {
  if (isTerminal(task)) return task
  const state = agent && SETTLED_STATES[agent.state]
  if (state) return { ...task, state, duration_ms: agent?.durationMs ?? task.duration_ms }
  return cancelling.has(task.invocation_id) && ACTIVE_STATES.has(task.state)
    ? { ...task, state: "cancelling" }
    : task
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

export function transcriptSession(page: TranscriptPage, cursor: number) {
  const ids = new Map<string, string>()
  const updates = page.updates.map((update) => {
    if (typeof update.messageId !== "string") return update as SessionUpdate
    let id = ids.get(update.messageId)
    if (!id) {
      id = `${cursor}:${ids.size}`
      ids.set(update.messageId, id)
    }
    return { ...update, messageId: id } as SessionUpdate
  })
  return reduce(
    emptySession(page.invocationId, null),
    updates.map((update) => ({ type: "update", update }))
  )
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
