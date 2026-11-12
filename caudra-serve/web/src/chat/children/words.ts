import type { SubagentState } from "@/acp/meta"
import { formatTokens } from "@/chat/turn/facts"

export const OPEN_CONVERSATION = "Open conversation"
export const CHILD_STATES: Record<SubagentState, string> = { working: "Running", completed: "Done", failed: "Failed", stopped: "Stopped" }
export const NEEDS_ANSWER = "Needs your answer"
export const STOPPING = "Stopping"
export const GUIDANCE_QUEUED = "Guidance queued"
export const BLOCKED = "Blocked"
export const DELEGATING = "Delegating"
export const DELEGATED = "Delegated"
export const BRIEF = "Brief"
/** What heads what a child said last: its answer, a report it sent while it
 * worked or what it had when it stopped, its blocker, or how it failed. */
export const ENDINGS = { result: "Result", update: "Update", blocked: BLOCKED, error: "Error" } as const
export const BACK_TO_MAIN = "Main"
export const CLOSE_CONVERSATION = "Close conversation"
export const LOAD_EARLIER = "Load earlier"
export const LOADING_EARLIER = "Loading earlier…"
export const STOP_CHILD = "Stop subagent"
export const STOPPING_CHILD = "Stopping…"
export const TASK_CONTROLS = "More controls"
export const STOP_FAILED = "Could not stop this subagent."
export const NOT_SAVED_TEXT = "Caudra did not save this conversation."

export function earlierSteps(count: number): string {
  return count === 1 ? "1 earlier step" : `${count} earlier steps`
}

export function conversationLabel(label: string): string {
  return `Conversation of ${label}`
}

export function tokensText(count: number): string {
  return `${formatTokens(count)} tokens`
}

export function thinkingText(level: string): string {
  return `thinking ${level}`
}

export function toolCountText(count: number): string {
  return count === 1 ? "1 tool call" : `${count} tool calls`
}
