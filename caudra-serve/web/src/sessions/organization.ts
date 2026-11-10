import type { ChatSession } from "@/chat/types"
import type { ListedSession } from "@/sessions/api"
import type { SessionStatus } from "@/events/stream"
import type { AppState } from "@/store"

export type Attention = "approval" | "input" | "failed" | "working" | "unseen"
export const ATTENTION_LABELS: Record<Attention, string> = {
  approval: "Approval",
  input: "Input",
  failed: "Failed",
  working: "Working",
  unseen: "Done",
}

/** What a session wants of the user, the most pressing first. A holder that
 * went offline says nothing of what its session does now. */
export function attention(
  status?: SessionStatus,
  session?: ChatSession,
  unseen = false
): Attention | null {
  const state = status?.offline ? null : status?.state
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
  return unseen ? "unseen" : null
}

/** What the session `id` wants, from all the page knows of it. */
export function sessionAttention(state: AppState, id: string): Attention | null {
  return attention(
    Object.hasOwn(state.statuses, id) ? state.statuses[id] : undefined,
    Object.hasOwn(state.sessions, id) ? state.sessions[id] : undefined,
    Object.hasOwn(state.unseenSessions, id)
  )
}

/** Whether a session waits on the user rather than works or rests. */
export function needsUser(pill: Attention | null): boolean {
  return pill === "approval" || pill === "input" || pill === "failed"
}

const ROLL_UP: Attention[] = ["approval", "input", "failed", "unseen", "working"]

/** The one mark for many sessions: what waits on the user before what
 * only informs. */
export function rollUp(pills: (Attention | null)[]): Attention | null {
  return ROLL_UP.find((pill) => pills.includes(pill)) ?? null
}

export type Section = "needs" | "pinned" | "recent" | "working" | "archived"
/** Where a row lists. A pin keeps its place while its session works. */
export function section(row: ListedSession, pill: Attention | null): Section {
  if (row.archivedAt != null) return "archived"
  if (needsUser(pill)) return "needs"
  if (row.pinned) return "pinned"
  return pill === "working" ? "working" : "recent"
}

export function pinOrder(a: ListedSession, b: ListedSession): number {
  return (a.pinOrder ?? Number.MAX_SAFE_INTEGER) - (b.pinOrder ?? Number.MAX_SAFE_INTEGER)
}

const MINUTE = 60
const HOUR = 60 * MINUTE
const DAY = 24 * HOUR
const WEEK = 7 * DAY
const YEAR = 365 * DAY
const AGES: [number, string][] = [
  [YEAR, "y"],
  [WEEK, "w"],
  [DAY, "d"],
  [HOUR, "h"],
  [MINUTE, "m"],
]
export const JUST_NOW = "now"

/** How long before `now` the ISO time `updatedAt` was, such as "3h". */
export function age(updatedAt: string, now: number): string | null {
  const seconds = (now - Date.parse(updatedAt)) / 1000
  if (Number.isNaN(seconds)) return null
  const [size, unit] = AGES.find(([size]) => seconds >= size) ?? [0, ""]
  return size === 0 ? JUST_NOW : `${Math.floor(seconds / size)}${unit}`
}
