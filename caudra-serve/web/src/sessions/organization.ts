import type { ChatSession } from "@/chat/types"
import type { Project } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import type { SessionStatus } from "@/events/stream"

export type Attention = "approval" | "input" | "working" | "failed" | "plan" | "unseen"
export const ATTENTION_LABELS: Record<Attention, string> = {
  approval: "Approval needed",
  input: "Input needed",
  working: "Working",
  failed: "Failed",
  plan: "Plan ready",
  unseen: "Finished · unread",
}

export function attention(
  status?: SessionStatus,
  session?: ChatSession,
  unseen = false
): Attention | null {
  const state = status?.state
  const blocked = state && typeof state === "object" ? state.blocked : null
  if (blocked === "permission" || session?.asks.some((ask) => ask.kind === "permission"))
    return "approval"
  if (
    blocked === "question" ||
    blocked === "auth" ||
    session?.asks.some((ask) => ask.kind !== "permission")
  )
    return "input"
  if (state === "working" || session?.turn) return "working"
  if (state === "error" || session?.failure) return "failed"
  if (session?.plan.some((entry) => entry.status !== "completed")) return "plan"
  return unseen ? "unseen" : null
}

export type Section = "needs" | "working" | "pinned" | "recent" | "archived"
export function section(row: ListedSession, pill: Attention | null): Section {
  if (row.archivedAt != null) return "archived"
  if (pill === "approval" || pill === "input") return "needs"
  if (pill === "working") return "working"
  return row.pinned ? "pinned" : "recent"
}

export function pinOrder(a: ListedSession, b: ListedSession): number {
  return (a.pinOrder ?? Number.MAX_SAFE_INTEGER) - (b.pinOrder ?? Number.MAX_SAFE_INTEGER)
}

export function recentGroups(rows: ListedSession[], projects: Project[]) {
  const groups = new Map<string, { label: string; root: string; rows: ListedSession[] }>()
  const candidates = projects
    .flatMap((project) => [
      { root: project.root, label: project.name },
      ...(project.worktrees ?? []).map((tree) => ({
        root: tree.root,
        label: `${project.name} / ${tree.branch ?? "Detached HEAD"}`,
      })),
    ])
    .sort((a, b) => b.root.length - a.root.length)
  for (const row of rows) {
    const group = candidates.find(
      (group) => row.cwd === group.root || row.cwd.startsWith(`${group.root}/`)
    ) ?? { root: row.cwd, label: row.cwd.split("/").filter(Boolean).at(-1) ?? row.cwd }
    const existing = groups.get(group.root)
    if (existing) existing.rows.push(row)
    else groups.set(group.root, { ...group, rows: [row] })
  }
  return [...groups.values()]
}
