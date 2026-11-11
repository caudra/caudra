import { isOpen } from "@/chat/calls"
import { turnKeys, type Turn } from "@/chat/turns"
import type { ChatItem, ToolItem, Transcript } from "@/chat/types"

export type SingleKind =
  | "prompt"
  | "reply"
  | "thinking"
  | "tool"
  | "usage"
  | "compaction"
  | "notice"
  | "plan"
  | "subagent"
  | "task"
  | "ask"
  | "deferred-event"

interface RowBase {
  key: string
  /** The turn the row belongs to. */
  turn: string
  /** What the list pools and sizes the row with: its kind, and for text how long it is. */
  size: string
  /** The id of the prompt whose turn this row ends, which its footer shows under it. */
  footer: string | null
}

/** A row names its items by key and holds nothing they say, so it stays the
 * same row while they change. */
export type TimelineRow = (RowBase & { kind: SingleKind; id: string }) | (RowBase & { kind: "work-group"; ids: readonly string[] })

export type GroupRow = Extract<TimelineRow, { kind: "work-group" }>

interface TurnRows {
  turn: Turn
  rev: number
  rows: readonly TimelineRow[]
  /** The group each item joined when it was first seen, so it never moves between rows. */
  groups: Readonly<Record<string, string | null>>
}

export interface DerivedRows {
  rows: readonly TimelineRow[]
  turns: ReadonlyMap<string, TurnRows>
}

const GROUP_LIMIT = 50
const PROMPT_KEY = "user:"
/** Text lengths that part one size class from the next, so the list averages
 * the height of a long message apart from a short one's. */
const TEXT_BUCKETS = [512, 2048, 8192, 32768]
const WORK_LABELS: Record<string, [string, string, string]> = {
  file_read: ["Read", "file", "files"],
  file_grep: ["Searched", "time", "times"],
  file_glob: ["Listed", "directory", "directories"],
  file_index: ["Indexed", "file", "files"]
}

export function promptMessageId(key: string): string | null {
  return key.startsWith(PROMPT_KEY) ? key.slice(PROMPT_KEY.length) : null
}

export function workSummary(tools: readonly ToolItem[]): string {
  const counts = new Map<string, number>()
  for (const tool of tools) {
    const name = tool.call.toolName ?? "tool"
    counts.set(name, (counts.get(name) ?? 0) + 1)
  }
  return [...counts]
    .map(([name, count]) => {
      const label = WORK_LABELS[name]
      return label ? `${label[0]} ${count} ${label[count === 1 ? 1 : 2]}` : `${name} × ${count}`
    })
    .join(", ")
}

/** What a group's header says of its calls. */
export function groupFacts(tools: readonly ToolItem[]): { summary: string; active: boolean; failed: boolean; count: number } {
  return {
    summary: workSummary(tools),
    active: tools.some((item) => isOpen(item.call.execution)),
    failed: tools.some((item) => item.call.execution === "failed" || item.call.execution === "unknown"),
    count: tools.length
  }
}

function kindOf(item: ChatItem): SingleKind {
  if (item.type === "message") return item.role === "user" ? "prompt" : item.role === "thought" ? "thinking" : "reply"
  return item.type
}

function textBucket(length: number): number {
  const bucket = TEXT_BUCKETS.findIndex((limit) => length < limit)
  return bucket < 0 ? TEXT_BUCKETS.length : bucket
}

function sizeOf(item: ChatItem): string {
  if (item.type === "message" && item.role !== "thought") return `${kindOf(item)}:${textBucket(item.text.length)}`
  if (item.type === "tool") {
    const hints = item.call.structured?.card
    return hints && (hints.write || !hints.collapsed) ? "tool:open" : "tool"
  }
  return kindOf(item)
}

function groups(item: ChatItem): boolean {
  return item.type === "tool" && !!item.call.structured?.card?.collapsed && !item.call.structured.card.write
}

function sameRow(old: TimelineRow, next: TimelineRow): boolean {
  if (old.kind !== next.kind || old.size !== next.size || old.footer !== next.footer) return false
  if (old.kind !== "work-group" || next.kind !== "work-group") return true
  return old.ids.length === next.ids.length && old.ids.every((id, index) => id === next.ids[index])
}

function deriveTurn(cached: TurnRows | undefined, turn: Turn, rev: number, entities: Transcript["entities"]): TurnRows {
  let grouping = cached?.groups ?? {}
  const made: TimelineRow[] = []
  let pending: string[] = []
  let pendingGroup: string | null = null
  const flush = () => {
    if (pendingGroup === null) return
    made.push({ kind: "work-group", key: pendingGroup, turn: turn.id, size: "work-group", footer: null, ids: pending })
    pending = []
    pendingGroup = null
  }
  for (const key of turnKeys(turn)) {
    const item = entities[key]
    if (item === undefined) continue
    if (!(key in grouping)) {
      if (grouping === cached?.groups) grouping = { ...grouping }
      ;(grouping as Record<string, string | null>)[key] = groups(item) ? (pendingGroup ?? `work:${key}`) : null
    }
    const group = grouping[key]
    if (group !== null) {
      if (pendingGroup !== group) flush()
      pendingGroup = group
      pending.push(key)
      if (pending.length === GROUP_LIMIT) flush()
      continue
    }
    flush()
    made.push({ kind: kindOf(item), key, turn: turn.id, size: sizeOf(item), footer: null, id: key })
  }
  flush()
  const footer = turn.prompt === null ? null : promptMessageId(turn.prompt)
  if (footer !== null && made.length > 0) made[made.length - 1] = { ...made[made.length - 1], footer }
  const old = cached?.rows ?? []
  let byKey: Map<string, TimelineRow> | null = null
  let same = made.length === old.length
  const rows = made.map((row, index) => {
    const before = old[index]?.key === row.key ? old[index] : (byKey ??= new Map(old.map((known) => [known.key, known]))).get(row.key)
    if (before !== undefined && sameRow(before, row)) {
      same &&= before === old[index]
      return before
    }
    same = false
    return row
  })
  return { turn, rev, rows: same ? old : rows, groups: grouping }
}

/** The rows `transcript` shows. A turn whose items did not change keeps its
 * rows, a row whose shape did not change stays the same object, and the list
 * of rows stays the same array until a row is added, removed, or reshaped:
 * text streaming into a message changes nothing here. */
export function deriveRows(previous: DerivedRows | null, transcript: Pick<Transcript, "entities" | "turns">): DerivedRows {
  const { turns, entities } = transcript
  const next = new Map<string, TurnRows>()
  let same = previous !== null && previous.turns.size === turns.order.length
  for (const id of turns.order) {
    const cached = previous?.turns.get(id)
    const turn = turns.byId[id]
    const rev = turns.revs[id]
    const derived = cached !== undefined && cached.turn === turn && cached.rev === rev ? cached : deriveTurn(cached, turn, rev, entities)
    same &&= derived.rows === cached?.rows
    next.set(id, derived)
  }
  return { rows: same ? previous!.rows : turns.order.flatMap((id) => next.get(id)!.rows), turns: next }
}

/** Derives rows from one transcript after another, keeping what did not change. */
export function rowDeriver(): (transcript: Pick<Transcript, "entities" | "turns">) => readonly TimelineRow[] {
  let derived: DerivedRows | null = null
  let seen: { entities: Transcript["entities"]; turns: Transcript["turns"] } | null = null
  return (transcript) => {
    if (seen === null || seen.entities !== transcript.entities || seen.turns !== transcript.turns) {
      derived = deriveRows(derived, transcript)
      seen = { entities: transcript.entities, turns: transcript.turns }
    }
    return derived!.rows
  }
}

function itemText(item: ChatItem | undefined): string {
  if (item === undefined) return ""
  if (item.type === "message" || item.type === "notice") return item.text
  if (item.type === "tool") return `${item.call.toolName} ${item.call.title}`
  if (item.type === "plan") return item.entries.map((entry) => entry.content).join(" ")
  if (item.type === "subagent") return `${item.subagent.label} ${item.subagent.activity ?? ""}`
  if (item.type === "task") return `${item.task.command ?? item.task.taskId} ${item.task.output ?? ""}`
  return ""
}

/** What a search of the conversation reads in a row. */
export function rowText(row: TimelineRow, entities: Transcript["entities"]): string {
  if (row.kind !== "work-group") return itemText(entities[row.id])
  const tools = row.ids.flatMap((id) => {
    const item = entities[id]
    return item?.type === "tool" ? [item] : []
  })
  return `${workSummary(tools)} ${tools.map((tool) => tool.call.title).join(" ")}`
}
