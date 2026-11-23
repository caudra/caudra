import { FORK_FEATURE, RETRY_FEATURE, REWIND_FEATURE } from "@/acp/composer"
import { REVERT_AT_FEATURE, REVERT_FEATURE, UNREVERT_FEATURE, type RevertAnchor } from "@/acp/controls"
import { cut } from "@/chat/budget"
import { isOpen } from "@/chat/calls"
import type { CountFact } from "@/chat/count-facts"
import { turnFacts } from "@/chat/turn/facts"
import type { MessageItem, ToolItem, Transcript } from "@/chat/types"
import { UNDO_REVERT_LABEL } from "@/controls/model"
import { MESSAGE_ID_PATTERN, messageCreatedAt } from "@/lib/typeid"
import { chatOpenFor, type AppState } from "@/store"

const PROMPT_EXCERPT_CHARS = 60
const ROW_TIME = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" })

export const DETAILS_TITLE = "Row actions"
/** What the actions of a prompt and a reply name their row by. */
export const ROW_LABELS = { prompt: "prompt", reply: "response" } as const
export const COPY_LABELS = { copy: "Copy", copyCommand: "Copy command", copyInput: "Copy input", copyOutput: "Copy output" } as const
export const OPEN_SUBAGENT = "Open subagent"
export const OPEN_FULL_OUTPUT = "Open full output"
export const NESTED_NOTE = "Fork and revert work from the main chat."
export const SENT_LABEL = "Sent"
export const CREATED_LABEL = "Created"
export const detailsLabel = (row: string) => `Actions for ${row}`
export const PROMPT_ACTION_LABELS = {
  edit: "Edit",
  retry: "Retry",
  forkBefore: "Fork before this prompt",
  fork: "Fork here",
  revert: "Revert…",
  undo: UNDO_REVERT_LABEL,
} as const
export const EDIT_PROMPT_TITLE = "Edit this prompt?"
export const EDIT_PROMPT_TEXT = "This removes the prompt and everything after it from the conversation in every tab. It replaces your current draft. Files are not reverted."
export const EDIT_PROMPT = "Edit prompt"
export const EDIT_FAILED = "Could not edit this prompt."
export const RETRY_FAILED = "Could not retry this prompt."
export const REVERT_LABEL = "Revert"
export const RESTORE_LABEL = "Restore"
export const UNDO_LABEL = "Undo"

export type RowItem = MessageItem | ToolItem
export type RowAction = "cite" | keyof typeof PROMPT_ACTION_LABELS

/** The question a revert at `before` a prompt, or at a later row, asks. */
export function revertTitle(before: boolean): string {
  return before ? "Revert to before this prompt?" : "Revert to here?"
}

/** What a revert does, and whether it can be undone. */
export function revertText(before: boolean, canUndo: boolean): string {
  const text = before
    ? "This restores the conversation, the files, or both to before this prompt, in every tab."
    : "This keeps the conversation through this row, restores the files to that point, or does both, in every tab."
  return canUndo ? `${text} You can undo it until another prompt starts.` : text
}

/** Whether the session is open here, current, and waiting for nothing. */
export function idle(state: AppState, sessionId: string): boolean {
  const session = state.sessions[sessionId]
  return chatOpenFor(state, sessionId) && session?.readiness === "ready" && session.turn === null && session.asks.length === 0
}

/** What a prompt's actions name it by: its first words on one line. */
export function promptLabel(text: string): string {
  return `prompt · ${cut(text.replace(/\s+/g, " ").trim(), PROMPT_EXCERPT_CHARS)}`
}

/** When a row was written, as a fact of its own: when a prompt was sent, else when its message was created, where either is known. */
export function rowTime(transcript: Pick<Transcript, "turns" | "entities">, item: RowItem): CountFact | null {
  const at = rowAnchor(item)
  const created = at && "messageId" in at ? messageCreatedAt(at.messageId) : null
  const sent = item.key.startsWith("user:") ? (created ?? turnFacts(transcript, item.key)?.sentAt) : null
  const time = sent ?? created
  return time == null ? null : { label: sent != null ? SENT_LABEL : CREATED_LABEL, value: ROW_TIME.format(time) }
}

/** Where a fork, revert or rewind at `item` lands, where it can land there. */
export function rowAnchor(item: RowItem): RevertAnchor | null {
  if (item.type === "tool") return item.id && !isOpen(item.call.execution) && item.call.execution !== "unknown" ? { toolCallId: item.id } : null
  if (item.local === "pending") return null
  const match = /^(user|agent|thought):([^:]+)(?::thought:(\d+))?$/.exec(item.key)
  if (!match || !MESSAGE_ID_PATTERN.test(match[2])) return null
  const [, role, messageId, part] = match
  if (role === "thought") return part !== undefined && Number.isSafeInteger(Number(part)) ? { messageId, role, part: Number(part) } : null
  return part === undefined ? { messageId, role: role as "user" | "agent" } : null
}

/** The actions a row's menu offers, in its order, from what the session lists. A side thread's rows only cite. */
export function rowActions(item: RowItem, options: { features: readonly string[]; ready: boolean; canFork: boolean; last: boolean; nested: boolean; pending: boolean; side?: boolean }): RowAction[] {
  const { features, ready, canFork, last, nested, pending, side = false } = options
  const actions: RowAction[] = item.type === "message" && item.role !== "thought" && item.text !== "" ? ["cite"] : []
  if (side) return actions
  if (nested) return []
  if (ready && pending && features.includes(REVERT_AT_FEATURE) && features.includes(UNREVERT_FEATURE)) actions.push("undo")
  if (rowAnchor(item) === null) return actions
  const prompt = item.type === "message" && item.role === "user"
  if (ready && prompt && features.includes(REWIND_FEATURE)) actions.push("edit")
  if (ready && prompt && last && features.includes(RETRY_FEATURE)) actions.push("retry")
  if (canFork && features.includes(FORK_FEATURE) && (prompt || features.includes(REVERT_AT_FEATURE))) actions.push(prompt ? "forkBefore" : "fork")
  if (ready && features.includes(REVERT_AT_FEATURE) && features.includes(REVERT_FEATURE)) actions.push("revert")
  return actions
}

/** Whether `item` takes an action beyond Cite in a session that lists `features`, once that session is ready for it. */
export function offersActions(item: RowItem, features: readonly string[]): boolean {
  return rowActions(item, { features, ready: true, canFork: true, last: true, nested: false, pending: false }).some((action) => action !== "cite")
}

/** Where a fork at `anchor` starts: the anchor itself where the session forks at any row, else its message. */
export function forkPoint(anchor: RevertAnchor | null, features: readonly string[]): RevertAnchor | string | null {
  return anchor && (features.includes(REVERT_AT_FEATURE) ? anchor : "messageId" in anchor ? anchor.messageId : null)
}

/** Whether a fork from `sessionId` can start now: open, ready, not stopping, and for a row other than a prompt, idle. */
export function canFork(state: AppState, sessionId: string, prompt: boolean): boolean {
  const session = state.sessions[sessionId]
  return chatOpenFor(state, sessionId) && session?.readiness === "ready" && !session.turn?.stopping && (prompt || idle(state, sessionId))
}
