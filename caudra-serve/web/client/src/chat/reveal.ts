import { ACTIVE_TASKS } from "@/acp/tasks"
import { vendorCardKey } from "@/chat/children/vendor/ids"
import { toolKey } from "@/chat/draft"
import type { TimelineRow } from "@/chat/timeline"
import type { ChatItem, ChatSession } from "@/chat/types"

/** What a session's chat scrolls to once it shows it: the call that started
 * a subagent, or the newest shell command still running. */
export type ChatTarget = { kind: "subagent"; id: string } | { kind: "shell" }

function takesRow(item: ChatItem | undefined): boolean {
  return item !== undefined && !(item.type === "subagent" && item.anchored)
}

function runsShell(item: ChatItem | undefined): boolean {
  if (item?.type === "tool") return item.call.kind === "execute"
  return item?.type === "task" && ACTIVE_TASKS.has(item.task.state ?? "running")
}

/** The items of `session` that `target` names. */
export function revealKeys(session: Pick<ChatSession, "entities" | "openCalls" | "delegations">, target: ChatTarget): string[] {
  const { entities, delegations } = session
  if (target.kind === "subagent") {
    const calls = Object.keys(delegations).filter((call) => delegations[call] === target.id).map(toolKey)
    return [...calls, vendorCardKey(target.id)].filter((key) => takesRow(entities[key]))
  }
  const tasks = Object.values(entities).flatMap((item) => (item.type === "task" ? [item.key] : []))
  return [...session.openCalls, ...tasks].filter((key) => runsShell(entities[key]))
}

/** The last of `rows` that shows one of `keys`, or -1. */
export function lastRowOf(rows: readonly TimelineRow[], keys: readonly string[]): number {
  const wanted = new Set(keys)
  return rows.findLastIndex((row) => (row.kind === "work-group" ? row.ids.some((id) => wanted.has(id)) : wanted.has(row.id)))
}
