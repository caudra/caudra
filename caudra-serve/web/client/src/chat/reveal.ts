import { ACTIVE_TASKS } from "@/acp/tasks"
import { childSessionOf } from "@/chat/children/session"
import { vendorCardKey } from "@/chat/children/vendor/ids"
import { nestedChild, toolKey } from "@/chat/draft"
import type { ShellTarget } from "@/chat/side-view"
import type { TimelineRow } from "@/chat/timeline"
import type { ChatItem, ChatSession } from "@/chat/types"
import type { RunningShell, SessionStatus } from "@/events/stream"

export const SHOW_IN_CHAT = "Show in chat"
export const SHOWING_CALL = "Showing the call"
export const FINDING_CALL = "Finding the call…"
export const CALL_UNAVAILABLE = "Calling message unavailable"

/** What a session's chat scrolls to once it shows it: the call that started
 * a subagent, or a shell command still running, the newest when the
 * session's holder does not name them. */
export type ChatTarget = { kind: "subagent"; id: string } | { kind: "shell"; shell: RunningShell | null }

/** What a side view shows, whose call the chat can scroll to: a subagent by the key the session keeps it under, or a shell command. */
export type CallTarget = { kind: "subagent"; id: string } | { kind: "shell"; shell: ShellTarget }

/** Where a call shows in a session's chat. */
export interface CallSite {
  /** The child whose conversation holds it, by the key the session keeps it under, or null for the session's own. */
  lane: string | null
  /** The rows there that show it. */
  keys: readonly string[]
  /** Whether the row opens to show it, as a batch or snippet that ran it does. */
  expand: boolean
}

/** What a session's chat scrolls to: a call's site, or a target `revealInChat`
 * named. The chat finds a target's rows once the session holds them, and
 * opens its subagent's conversation after it scrolled there. */
export type ChatReveal = CallSite | { reopen: ChatTarget }

type Revealed = Pick<ChatSession, "entities" | "openCalls" | "delegations">

function takesRow(item: ChatItem | undefined): boolean {
  return item !== undefined && !(item.type === "subagent" && item.anchored)
}

function runsShell(item: ChatItem | undefined): boolean {
  if (item?.type === "tool") return item.call.kind === "execute"
  return item?.type === "task" && ACTIVE_TASKS.has(item.task.state ?? "running")
}

/** The newest shell command `status` names, or null where it names none. */
export function newestShell(status: Pick<SessionStatus, "running_shells"> | undefined): RunningShell | null {
  return status?.running_shells?.at(-1) ?? null
}

/** The subagent whose conversation `target` opens once the chat shows it. */
export function childOf(target: ChatTarget): string | null {
  if (target.kind === "subagent") return target.id
  return target.shell?.subagent ?? null
}

/** The key of the row that shows the call `id`: its own, or that of the batch or snippet that ran it. */
function callKey(entities: Revealed["entities"], id: string): string {
  return toolKey(nestedChild(entities, id)?.root ?? id)
}

function subagentKeys({ entities, delegations }: Revealed, id: string): string[] {
  const calls = Object.keys(delegations).filter((call) => delegations[call] === id).map((call) => callKey(entities, call))
  return [...calls, vendorCardKey(id)].filter((key) => takesRow(entities[key]))
}

function anyShellKeys({ entities, openCalls }: Revealed): string[] {
  const tasks = Object.values(entities).flatMap((item) => (item.type === "task" ? [item.key] : []))
  return [...openCalls, ...tasks].filter((key) => runsShell(entities[key]))
}

/** The items of `session` that `target` names. */
export function revealKeys(session: Revealed, target: ChatTarget): string[] {
  if (target.kind === "subagent") return subagentKeys(session, target.id)
  const { shell } = target
  if (shell === null) return anyShellKeys(session)
  if (shell.subagent !== undefined) return subagentKeys(session, shell.subagent)
  const named = [...(shell.task === undefined ? [] : [`task:${shell.task}`]), callKey(session.entities, shell.call_id)]
  const shown = named.filter((key) => session.entities[key] !== undefined)
  return shown.length > 0 ? shown : anyShellKeys(session)
}

/** The child of `session` whose conversation is the session `sessionId`, null for the session's own, or undefined where it lists none. */
function laneOf(session: ChatSession, sessionId: string | undefined): string | null | undefined {
  if (sessionId === undefined || sessionId === session.id) return null
  return session.subagents.find((row) => childSessionOf(session, row.id) === sessionId)?.id
}

/** The items of the conversation `lane` that hold the call `callId`: the session's own where it shows that child's calls itself. */
function laneEntities(session: ChatSession, lane: string | null, callId: string): ChatSession["entities"] {
  if (lane === null || session.children[lane]?.includes(toolKey(callId))) return session.entities
  return session.childConversations[lane]?.shown.entities ?? {}
}

function delegationSite(session: ChatSession, id: string): CallSite | null {
  const row = session.subagents.find((candidate) => candidate.id === id)
  const lane = laneOf(session, row?.parentSessionId)
  const callId = row?.parentToolCallId
  if (lane === undefined || (lane !== null && callId === undefined)) return null
  if (callId !== undefined) {
    const key = callKey(laneEntities(session, lane, callId), callId)
    if (lane !== null || session.entities[key] !== undefined) return { lane, keys: [key], expand: key !== toolKey(callId) }
  }
  const keys = subagentKeys(session, id)
  return keys.length === 0 ? null : { lane: null, keys, expand: false }
}

function shellSite(session: ChatSession, { callId, lane, taskId }: ShellTarget): CallSite | null {
  const entities = laneEntities(session, lane, callId)
  const keys = [callKey(entities, callId), ...(taskId === undefined ? [] : [`task:${taskId}`])]
  const shown = lane === null ? keys.filter((key) => entities[key] !== undefined) : keys
  return shown.length === 0 ? null : { lane, keys: shown, expand: true }
}

/** Where `target` shows in `session`'s chat: a subagent at the call that
 * started it, in the conversation that made it, and a shell command at its
 * call in the conversation that ran it. Call ids are unique only within a
 * session, so it is never a call of another conversation. A child's
 * conversation may hold the call on a page not read yet; the session's own
 * holds every row, so null where it holds none of them. */
export function callSite(session: ChatSession, target: CallTarget): CallSite | null {
  return target.kind === "subagent" ? delegationSite(session, target.id) : shellSite(session, target.shell)
}

export function sameSite(a: CallSite | null, b: CallSite | null): boolean {
  return a === b || (a !== null && b !== null && a.lane === b.lane && a.expand === b.expand && a.keys.join("\n") === b.keys.join("\n"))
}

/** The last of `rows` that shows one of `keys`, or -1. */
export function lastRowOf(rows: readonly TimelineRow[], keys: readonly string[]): number {
  const wanted = new Set(keys)
  return rows.findLastIndex((row) => (row.kind === "work-group" ? row.ids.some((id) => wanted.has(id)) : wanted.has(row.id)))
}
