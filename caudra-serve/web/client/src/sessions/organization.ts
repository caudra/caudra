import { isSecretAsk } from "@/chat/question"
import { doneCount, firstShown, focusOf, todosOf, type TodoStatus } from "@/chat/todos/model"
import type { ChatSession } from "@/chat/types"
import type { ListedSession } from "@/sessions/api"
import type { SessionStatus } from "@/events/stream"
import type { AppState } from "@/store"

/** The most steps a plan line shows; the server tells as many of a session's plan. */
export const MAX_PLAN_STEPS = 12

export type Attention = "approval" | "secret" | "input" | "plan" | "failed" | "working" | "unseen"
export const ATTENTION_LABELS: Record<Attention, string> = {
  approval: "Approval",
  secret: "Secret",
  input: "Input",
  plan: "Plan",
  failed: "Failed",
  working: "Working",
  unseen: "Done",
}

/** What a session wants of the user, the most pressing first. A holder that
 * went offline says nothing of what its session does now. A wait of a kind
 * this page does not know yet asks for input. */
export function attention(
  status?: SessionStatus,
  session?: ChatSession,
  unseen = false
): Attention | null {
  const state = status?.offline ? null : status?.state
  const blocked = state && typeof state === "object" ? state.blocked : null
  if (blocked === "permission" || session?.asks.some((ask) => ask.kind === "permission"))
    return "approval"
  if (blocked === "secret" || session?.asks.some(isSecretAsk)) return "secret"
  if ((blocked !== null && blocked !== "plan") || session?.asks.some((ask) => ask.kind !== "permission")) return "input"
  if (blocked === "plan" && !session?.turn) return "plan"
  if (state === "working" || session?.turn) return "working"
  if (state === "error" || session?.failure) return "failed"
  return unseen ? "unseen" : null
}

/** What the session `id` wants, from all the page knows of it. */
export function sessionAttention(state: Pick<AppState, "statuses" | "sessions" | "unseenSessions">, id: string): Attention | null {
  return attention(
    Object.hasOwn(state.statuses, id) ? state.statuses[id] : undefined,
    Object.hasOwn(state.sessions, id) ? state.sessions[id] : undefined,
    Object.hasOwn(state.unseenSessions, id)
  )
}

export function planProgress(done: number, total: number): string {
  return `${done} of ${total} ${total === 1 ? "step" : "steps"}`
}

/** A plan's progress in short, such as "3/7". */
export function planSteps(done: number, total: number): string {
  return `${done}/${total}`
}

/** How many steps of the plan of the session `id` are done, and how many it
 * has: its loaded transcript's list, else the list its status tells while its
 * holder is online. Null without a list. */
export function planOf(state: Pick<AppState, "statuses" | "sessions">, id: string): { done: number; total: number } | null {
  if (Object.hasOwn(state.sessions, id)) {
    const plan = todosOf(state.sessions[id], null)
    return plan.length === 0 ? null : { done: doneCount(plan), total: plan.length }
  }
  const status = Object.hasOwn(state.statuses, id) ? state.statuses[id]! : null
  const todos = status?.offline ? undefined : status?.todos
  return todos === undefined || todos.total === 0 ? null : { done: todos.done, total: todos.total }
}

/** One step of a plan as a line of steps shows it. */
export interface PlanStep {
  text: string
  status: TodoStatus
}

/** A window of a plan's steps around the one in focus, how many steps sit
 * before and after it, and how many of all of them are done. */
export interface PlanLine {
  steps: PlanStep[]
  before: number
  after: number
  done: number
  total: number
}

const planLines = new WeakMap<object, PlanLine>()

function memoLine(source: object, build: () => PlanLine): PlanLine {
  let line = planLines.get(source)
  if (line === undefined) {
    line = build()
    planLines.set(source, line)
  }
  return line
}

/** The steps of the plan of the session `id`, from the same lists as
 * {@link planOf}: at most {@link MAX_PLAN_STEPS} around the step in focus,
 * the same object while the list does not change. Null without a list. */
export function planLine(state: Pick<AppState, "statuses" | "sessions">, id: string): PlanLine | null {
  if (Object.hasOwn(state.sessions, id)) {
    const plan = todosOf(state.sessions[id], null)
    if (plan.length === 0) return null
    return memoLine(plan, () => {
      const first = firstShown(plan, MAX_PLAN_STEPS)
      const shown = plan.slice(first, first + MAX_PLAN_STEPS)
      return {
        steps: shown.map(({ content, status }) => ({ text: content, status })),
        before: first,
        after: plan.length - first - shown.length,
        done: doneCount(plan),
        total: plan.length,
      }
    })
  }
  const status = Object.hasOwn(state.statuses, id) ? state.statuses[id]! : null
  const todos = status?.offline ? undefined : status?.todos
  if (todos === undefined || todos.total === 0) return null
  return memoLine(todos, () => ({
    steps: todos.items.map(({ text, status }) => ({ text, status })),
    before: todos.first,
    after: Math.max(0, todos.total - todos.first - todos.items.length),
    done: todos.done,
    total: todos.total,
  }))
}

/** A plan line in words, for a screen reader: how far it is, and the step in focus. */
export function planLabel(line: PlanLine): string {
  const at = focusOf(line.steps)
  const progress = `Plan: ${planProgress(line.done, line.total)} done`
  return at === null ? progress : `${progress}. Now: ${line.steps[at]!.text}`
}

/** Where the step at `index` of a line's window sits in the whole plan, such as "Step 3 of 8". */
export function stepPosition(line: PlanLine, index: number): string {
  return `Step ${line.before + index + 1} of ${line.total}`
}

/** Whether a session waits on the user rather than works or rests. */
export function needsUser(pill: Attention | null): boolean {
  return pill === "approval" || pill === "secret" || pill === "input" || pill === "plan" || pill === "failed"
}

/** Every attention, what waits on the user before what only informs. */
export const ROLL_UP: Attention[] = ["approval", "secret", "input", "plan", "failed", "unseen", "working"]

/** The one mark for many sessions: what waits on the user before what
 * only informs. */
export function rollUp(pills: (Attention | null)[]): Attention | null {
  return ROLL_UP.find((pill) => pills.includes(pill)) ?? null
}

/** What many sessions do together: their one mark, how many of them share
 * it, and how many subagents and shell commands they run. */
export interface Activity {
  pill: Attention | null
  count: number
  subagents: number
  shells: number
}

/** What the sessions `ids` do together, from all the page knows of them.
 * A session whose holder went offline runs nothing the page can count. */
export function activity(state: Pick<AppState, "statuses" | "sessions" | "unseenSessions">, ids: string[]): Activity {
  const pills = ids.map((id) => sessionAttention(state, id))
  const pill = rollUp(pills)
  let subagents = 0
  let shells = 0
  for (const id of ids) {
    const status = Object.hasOwn(state.statuses, id) ? state.statuses[id]! : null
    if (status === null || status.offline) continue
    subagents += status.subagents.length + status.more
    shells += status.shells ?? 0
  }
  return { pill, count: pill === null ? 0 : pills.filter((each) => each === pill).length, subagents, shells }
}

export type Section = "needs" | "pinned" | "working" | "done" | "recent" | "archived"
/** Where a row lists. A pin keeps its place while its session works or once it finished unseen. */
export function section(row: ListedSession, pill: Attention | null): Section {
  if (row.archivedAt != null) return "archived"
  if (needsUser(pill)) return "needs"
  if (row.pinned) return "pinned"
  if (pill === "working") return "working"
  return pill === "unseen" ? "done" : "recent"
}

export type Organized = Record<Section, ListedSession[]>

/** `rows` by where each lists, pins in their order. */
export function organize(rows: ListedSession[], pill: (id: string) => Attention | null): Organized {
  const organized: Organized = { needs: [], pinned: [], working: [], done: [], recent: [], archived: [] }
  for (const row of rows) organized[section(row, pill(row.id))].push(row)
  organized.pinned.sort(pinOrder)
  return organized
}

/** The sessions in `working` by when each started working, the newest
 * first: those `previous` lacks, in their order, then those it kept.
 * `previous` itself while nothing changed. */
export function workingOrder(previous: readonly string[], working: readonly string[]): readonly string[] {
  const kept = new Set(previous)
  const started = working.filter((id) => !kept.has(id))
  const still = new Set(working)
  const stayed = previous.filter((id) => still.has(id))
  return started.length === 0 && stayed.length === previous.length ? previous : [...started, ...stayed]
}

/** `rows` in `order`, those it lacks last in their own order. */
export function byWorkingOrder(rows: ListedSession[], order: readonly string[]): ListedSession[] {
  const rank = new Map(order.map((id, index) => [id, index]))
  const at = (row: ListedSession) => rank.get(row.id) ?? order.length
  return rows.toSorted((a, b) => at(a) - at(b))
}

/** The listed rows from the top of the sidebar down. */
export function shownOrder(organized: Organized): ListedSession[] {
  return [...organized.needs, ...organized.pinned, ...organized.working, ...organized.done, ...organized.recent]
}

export interface RailGroup {
  section: Section
  rows: ListedSession[]
}

/** What a collapsed sidebar marks, section by section: every listed row
 * but those that rest unpinned and seen. */
export function railRows(organized: Organized): RailGroup[] {
  const groups: RailGroup[] = [
    { section: "needs", rows: organized.needs },
    { section: "pinned", rows: organized.pinned },
    { section: "working", rows: organized.working },
    { section: "done", rows: organized.done },
  ]
  return groups.filter((group) => group.rows.length > 0)
}

/** The row `direction` rows from the session `from` and around the ends,
 * or the nearest end when `rows` does not hold it. */
export function stepped(rows: ListedSession[], from: string | null, direction: -1 | 1): ListedSession | null {
  if (rows.length === 0) return null
  const at = rows.findIndex((row) => row.id === from)
  const end = direction > 0 ? 0 : rows.length - 1
  return rows[at < 0 ? end : (at + direction + rows.length) % rows.length]!
}

export function pinOrder(a: ListedSession, b: ListedSession): number {
  return (a.pinOrder ?? Number.MAX_SAFE_INTEGER) - (b.pinOrder ?? Number.MAX_SAFE_INTEGER)
}

export const RECENT_GROUPS = ["Today", "Yesterday", "This week", "Older"] as const
export type RecentGroup = (typeof RECENT_GROUPS)[number]
const DAY_MS = 24 * 60 * 60 * 1000
/** The days before yesterday that still count as this week. */
const WEEK_DAYS = 7

/** The start of the local day `time` falls in, all a {@link RecentGroup} reads of the time. */
export function midnight(time: number): number {
  const day = new Date(time)
  return new Date(day.getFullYear(), day.getMonth(), day.getDate()).getTime()
}

/** Which of {@link RECENT_GROUPS} the ISO time `updatedAt` falls in, by the
 * local calendar day before `now`. A row without a time is older. */
export function recentGroup(updatedAt: string | undefined, now: number): RecentGroup {
  const time = updatedAt === undefined ? Number.NaN : Date.parse(updatedAt)
  if (Number.isNaN(time)) return "Older"
  const days = Math.round((midnight(now) - midnight(time)) / DAY_MS)
  if (days <= 0) return "Today"
  if (days === 1) return "Yesterday"
  return days <= 1 + WEEK_DAYS ? "This week" : "Older"
}

/** `rows` in runs of one {@link RecentGroup} each, in their order. */
export function recentGroups(rows: ListedSession[], now: number): { group: RecentGroup; rows: ListedSession[] }[] {
  const runs: { group: RecentGroup; rows: ListedSession[] }[] = []
  for (const row of rows) {
    const group = recentGroup(row.updatedAt, now)
    const last = runs.at(-1)
    if (last?.group === group) last.rows.push(row)
    else runs.push({ group, rows: [row] })
  }
  return runs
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
