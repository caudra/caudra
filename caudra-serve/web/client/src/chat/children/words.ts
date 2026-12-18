import type { SubagentState } from "@/acp/meta"
import type { DockBlock } from "@/chat/children/dock"
import { THINKING_LABEL, THOUGHT_LABEL } from "@/chat/reasoning-summary"
import { formatTokens } from "@/chat/turn/facts"

export const OPEN_CONVERSATION = "Open conversation"
export const CHILD_STATES: Record<SubagentState, string> = { working: "Running", completed: "Done", failed: "Failed", stopped: "Stopped" }
export const NEEDS_ANSWER = "Needs your answer"
export const STOPPING = "Stopping"
export const GUIDANCE_QUEUED = "Guidance queued"
export const IN_BACKGROUND = "In background"
export const BLOCKED = "Blocked"
export const DELEGATING = "Delegating"
export const SUBAGENT = "Subagent"
export const BRIEF = "Brief"
export const CHILD_DETAILS = "Details"
/** The badge of a child asked to return its result in a shape, and what the badge says in full. */
export const STRUCTURED = "structured"
export const STRUCTURED_OUTPUT = "Structured output"
export const OUTPUT_SCHEMA = "Output schema"
/** What a child's Details call each phase that is not a call, as the TUI's
 * history does: while it is the one the child is in, then once it is done. */
export const PHASE_WORDS = {
  guidance: { now: "Guidance delivered", done: "Guidance delivered" },
  thought: { now: THINKING_LABEL, done: THOUGHT_LABEL },
  reply: { now: "Responding", done: "Responded" },
  compaction: { now: "Compacting", done: "Compacted" },
} as const
/** What heads what a child said last: its answer, a report it sent while it
 * worked or what it had when it stopped, its blocker, or how it failed. */
export const ENDINGS = { result: "Result", update: "Update", blocked: BLOCKED, error: "Error" } as const
export const BACK_TO_MAIN = "Main"
export const CLOSE_CONVERSATION = "Close conversation"
export const LOAD_EARLIER = "Load earlier"
export const LOADING_EARLIER = "Loading earlier…"
export const EARLIER_FAILED = "Could not load earlier messages."
export const TRY_AGAIN = "Try again"
export const LOADING_CONVERSATION = "Loading conversation…"
export const NO_MESSAGES = "No messages yet."
export const CONVERSATION_FAILED = "Could not load this conversation."
export const CONVERSATION_UNAVAILABLE = "Caudra cannot show this subagent's conversation here."
export const CONVERSATION_NEEDS_UPDATE = "Update Caudra on the server to read this conversation."
export const STOP_CHILD = "Stop subagent"
export const STOPPING_CHILD = "Stopping…"
export const ASK_DETAIL = "The answer opens in the side panel. The subagent keeps working."
/** Why a child's composer takes no guidance, one line under its field. */
export const DOCK_REASONS: Record<DockBlock, string> = {
  loading: "Loading this subagent…",
  completed: "This subagent finished.",
  stopped: "This subagent was stopped.",
  failed: "This subagent failed.",
  past: "This is an earlier run. Only the current run takes guidance.",
  stopping: "This subagent is stopping.",
  reconnecting: "Reconnecting to the server…",
  "needs-update": "Update Caudra on the server to guide subagents.",
  held: "Another process holds this session. Take it over to guide this subagent.",
  "read-only": "This page cannot change this session now.",
}
export const STOP_FAILED = "Could not stop this subagent."
export const STOP_TASK = "Stop task"
export const CANCEL_SUBAGENT = "Cancel subagent"
/** What stopping a child from its card keeps, said before it stops. */
export const STOP_KEEPS = { task: "The command stops now. What it printed stays.", subagent: "The subagent stops now. What it already did stays." } as const
export const UNREAD_GUIDANCE = "This guidance did not reach the subagent."
export const MOVE_TO_COMPOSER = "Move to message box"
export const BACKGROUND_CHILD = "Move to background"
export const BACKGROUNDING_CHILD = "Moving…"
export const BACKGROUND_FAILED = "Could not move this subagent to the background."
export const BACKGROUND_WHILE_STOPPING = "This subagent is stopping, so it stays with its turn."
export const NOT_SAVED_TEXT = "Caudra did not save this conversation."

/** What a move to the background that found the child ended says, with the word its card's head ends on. */
export function notRunningText(ended: string): string {
  return `This subagent has already ended: ${ended}.`
}

/** Who asked, where one of several children `label` started may have. */
export function subagentOf(label: string): string {
  return `a subagent of ${label}`
}

/** Who asked, where `label` or one of several children it started may have. */
export function itOrSubagentOf(label: string): string {
  return `${label} or a subagent of it`
}

/** The fields a child's result carries, as `schemaFields` names them. */
export function returnsText(fields: string): string {
  return `returns ${fields}`
}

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
