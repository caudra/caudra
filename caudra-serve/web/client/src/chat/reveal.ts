import { ACTIVE_TASKS } from "@/acp/tasks"
import { vendorCardKey } from "@/chat/children/vendor/ids"
import { nestedChild, toolKey } from "@/chat/draft"
import type { TimelineRow } from "@/chat/timeline"
import type { ChatItem, ChatSession } from "@/chat/types"
import type { RunningShell, SessionStatus } from "@/events/stream"

/** What a session's chat scrolls to once it shows it: the call that started
 * a subagent, or a shell command still running, the newest when the
 * session's holder does not name them. */
export type ChatTarget = { kind: "subagent"; id: string } | { kind: "shell"; shell: RunningShell | null }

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

/** The last of `rows` that shows one of `keys`, or -1. */
export function lastRowOf(rows: readonly TimelineRow[], keys: readonly string[]): number {
  const wanted = new Set(keys)
  return rows.findLastIndex((row) => (row.kind === "work-group" ? row.ids.some((id) => wanted.has(id)) : wanted.has(row.id)))
}
