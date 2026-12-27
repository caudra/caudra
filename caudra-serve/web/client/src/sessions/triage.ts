import { askSummary } from "@/chat/question"
import type { ChatSession } from "@/chat/types"
import type { ListedSession } from "@/sessions/api"
import { age, needsUser, shownOrder, type Attention, type Organized } from "@/sessions/organization"
import type { Looked } from "@/sessions/seen"

export type TriageFilter = "needs" | "working" | "finished" | "all"
export const TRIAGE_FILTERS: readonly TriageFilter[] = ["needs", "working", "finished", "all"]
export const TRIAGE_LABELS: Record<TriageFilter, string> = {
  needs: "Needs you",
  working: "Working",
  finished: "Finished since you looked",
  all: "All",
}

export type Grouping = "none" | "project" | "machine"
export const GROUPINGS: readonly Grouping[] = ["none", "project", "machine"]
export const GROUPING_LABELS: Record<Grouping, string> = { none: "No grouping", project: "By project", machine: "By machine" }

/** What a session waiting on the user waits for. */
export const BLOCKERS: Partial<Record<Attention, string>> = {
  approval: "Waiting for approval",
  secret: "Waiting for a secret",
  input: "Waiting for an answer",
  plan: "Plan ready for review",
  provider: "Model provider not answering",
  failed: "Failed",
}
/** What waits on a decision first, then what its provider keeps waiting, then what failed. */
const WAITING_RANK: Partial<Record<Attention, number>> = { approval: 0, secret: 1, input: 1, plan: 2, provider: 3, failed: 4 }

/** The rows of each filter, each in the order the home lists it. */
export type Triage = Record<TriageFilter, ListedSession[]>

/** When `row` last changed, in Unix milliseconds, or never for a row that does not say. */
export function changedAt(row: ListedSession): number {
  const time = row.updatedAt === undefined ? Number.NaN : Date.parse(row.updatedAt)
  return Number.isNaN(time) ? Number.NEGATIVE_INFINITY : time
}

/** Whether `row` rests with something new since any device looked at it, or
 * since this one signed in. Without looks from the server, the page's own
 * mark of a turn that ended unseen. */
export function finishedSinceLooked(row: ListedSession, pill: Attention | null, looked: Looked | null): boolean {
  if (row.archivedAt != null || needsUser(pill) || pill === "working") return false
  if (looked === null) return pill === "unseen"
  return changedAt(row) > Math.max(looked.since, looked.at[row.id] ?? Number.NEGATIVE_INFINITY)
}

/** Since when `row` waits on the user: when the page first heard it wait,
 * or its last change when that came earlier, as a wait the page heard of
 * only on connecting began no later than it. Null when neither is known. */
export function waitingSince(row: ListedSession, heard: number | undefined): number | null {
  const since = Math.min(heard ?? Number.POSITIVE_INFINITY, changedAt(row))
  return Number.isFinite(since) ? since : null
}

/** How long a wait that began at `since` has lasted at `now`, such as "12m". */
export function waited(since: number, now: number): string | null {
  return age(new Date(since).toISOString(), now)
}

/** The sessions of `organized` by filter. What needs the user lists what
 * waits on a decision before what failed, each the longest waiting first;
 * what finished lists the latest change first; All lists as the sidebar
 * does, what needs the user in the same order. */
export function triage(
  organized: Organized,
  pill: (id: string) => Attention | null,
  looked: Looked | null,
  since: (row: ListedSession) => number | null
): Triage {
  const rank = (row: ListedSession) => WAITING_RANK[pill(row.id) ?? "working"] ?? Number.MAX_SAFE_INTEGER
  const began = (row: ListedSession) => since(row) ?? Number.POSITIVE_INFINITY
  const needs = organized.needs.toSorted((a, b) => rank(a) - rank(b) || began(a) - began(b) || a.id.localeCompare(b.id))
  const resting = [...organized.pinned, ...organized.done, ...organized.recent]
  return {
    needs,
    working: [...organized.working, ...organized.pinned.filter((row) => pill(row.id) === "working")],
    finished: resting.filter((row) => finishedSinceLooked(row, pill(row.id), looked)).toSorted((a, b) => changedAt(b) - changedAt(a)),
    all: shownOrder({ ...organized, needs }),
  }
}

/** The session to offer once `current` needs the user no more: the first
 * of `needs` that is another. */
export function nextBlocked(needs: ListedSession[], current: string): ListedSession | null {
  return needs.find((row) => row.id !== current) ?? null
}

/** What the session's first ask asks, where the page has it open. */
export function blockerDetail(session: ChatSession | undefined): string | null {
  const ask = session?.asks[0]
  return ask === undefined ? null : askSummary(ask)
}

export interface RowGroup {
  key: string
  label: string
  rows: ListedSession[]
}

/** `rows` in runs of one key each, the groups in the order of their first
 * row and each keeping the rows' order. One unlabelled group without a
 * grouping. */
export function groupRows(rows: ListedSession[], grouping: Grouping, keyOf: (row: ListedSession) => { key: string; label: string }): RowGroup[] {
  if (grouping === "none") return rows.length === 0 ? [] : [{ key: "", label: "", rows }]
  const groups = new Map<string, RowGroup>()
  for (const row of rows) {
    const { key, label } = keyOf(row)
    const group = groups.get(key)
    if (group) group.rows.push(row)
    else groups.set(key, { key, label, rows: [row] })
  }
  return [...groups.values()]
}
