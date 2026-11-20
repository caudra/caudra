import type { ToolCall, ToolCallUpdate } from "@agentclientprotocol/sdk"

import { caudraMeta } from "@/acp/meta"
import { structuredTool, type StructuredTool } from "@/acp/structured"
import { advance, clears, isOpen, runOf, UNANNOUNCED_RUN, type CallRun, type Said } from "@/chat/calls"
import { runsCalls, splitChildId } from "@/chat/child-calls"
import { projected } from "@/chat/children/vendor/ids"
import { settleCallDecisions } from "@/chat/decisions"
import { editTurns, type TurnsEdit } from "@/chat/turns"
import type { CallDetail, ChatItem, ChatSession, NoticeItem, ToolCallState, ToolItem } from "@/chat/types"

const TOOL_PREFIX = "tool:"

/** One pass over a session: its own fields are replaced on `session`, and
 * what the transcript keeps by key is copied the first time it is written. */
export interface Draft {
  session: ChatSession
  entities: Record<string, ChatItem>
  children: Record<string, readonly string[]>
  openCalls: string[]
  owned: { entities: boolean; children: boolean }
  turns: TurnsEdit
  /** When the events happened, or null for ones a load replays. */
  now: number | null
  live: number | null
}

export function draftOf(session: ChatSession, now: number | null, live: number | null): Draft {
  return {
    session: { ...session },
    entities: session.entities as Record<string, ChatItem>,
    children: session.children as Record<string, readonly string[]>,
    openCalls: session.openCalls as string[],
    owned: { entities: false, children: false },
    turns: editTurns(session.turns),
    now,
    live,
  }
}

export function settled(draft: Draft): ChatSession {
  const { session, entities, children, openCalls } = draft
  return { ...session, entities, children, openCalls, turns: draft.turns.done() }
}

function ownEntities(draft: Draft) {
  if (draft.owned.entities) return
  draft.entities = { ...draft.entities }
  draft.owned.entities = true
}

/** Stores `item` apart from the turns. */
function keep(draft: Draft, item: ChatItem) {
  ownEntities(draft)
  const held = draft.entities[item.key]?.decisions
  draft.entities[item.key] = held && !item.decisions ? { ...item, decisions: held } : item
  draft.session.revision++
}

/** Stores `item`: a new prompt starts a turn, any other new item joins the last one. */
export function put(draft: Draft, item: ChatItem) {
  const known = item.key in draft.entities
  keep(draft, item)
  if (known) draft.turns.touch(item.key)
  else if (item.type === "message" && item.role === "user") draft.turns.begin(item.key, draft.session.turn === null ? "finished" : "running", draft.now)
  else draft.turns.append(item.key)
}

export function mint(draft: Draft, prefix: string): string {
  return `${prefix}:${draft.session.minted++}`
}

export function notice(draft: Draft, text: string, ended?: NoticeItem["ended"]) {
  put(draft, { type: "notice", key: mint(draft, "notice"), text, ...(ended === undefined ? {} : { ended }) })
}

export function defined<T extends object>(fields: T): Partial<T> {
  return Object.fromEntries(
    Object.entries(fields).filter(([, value]) => value !== undefined && value !== null)
  ) as Partial<T>
}

export function callFields(update: ToolCall | ToolCallUpdate, meta: unknown): { detail: Partial<CallDetail>; said: Said } {
  const caudra = caudraMeta(meta)
  const { stage, outcome, durationMs, provenance, revised, abandoned, ...structured } = structuredTool(meta) ?? {}
  return {
    detail: defined({
      structured: Object.keys(structured).length === 0 ? undefined : structured,
      title: update.title ?? undefined,
      kind: update.kind ?? undefined,
      content: update.content ?? undefined,
      rawInput: update.rawInput,
      rawOutput: update.rawOutput,
      toolName: caudra.toolName ?? update.name ?? undefined,
      subagentId: caudra.subagentId ?? undefined,
    }),
    said: {
      ...(stage === undefined ? {} : { stage }),
      ...(outcome === null ? { outcome } : {}),
      ...(provenance === null ? { provenance } : {}),
      ...(abandoned === null ? { abandoned } : {}),
      ...defined({ status: update.status ?? undefined, outcome, durationMs, provenance, revised, abandoned }),
    },
  }
}

const UNANNOUNCED: CallDetail = {
  title: "",
  toolName: null,
  kind: null,
  content: [],
  rawInput: undefined,
  rawOutput: undefined,
  subagentId: null,
}

/** A batch's output lists only the calls its final response made, so the
 * children that response left out keep their rows, in place. Every such
 * child is still early when the batch starts, and abandoned before it ends. */
function leftOutKept(structured: StructuredTool, previous: StructuredTool | undefined): StructuredTool {
  const { output } = structured
  const before = previous?.output
  if (output === undefined || before === undefined || !("Batch" in output) || !("Batch" in before) || output === before) return structured
  const leftOut = before.Batch.entries.slice(output.Batch.entries.length).filter((entry) => entry?.provenance === "early" || entry?.provenance === "abandoned")
  return leftOut.length === 0 ? structured : { ...structured, output: { Batch: { ...output.Batch, entries: [...output.Batch.entries, ...leftOut] } } }
}

type Preview = StructuredTool["preview"]

/** A preview frame says only what changed: the body it adds to what came
 * before, and null for each field it left as it was. A frame too large to
 * send inline cannot be added to what came before, which stays. */
function mergedPreview(before: Preview, after: Preview): Preview {
  if (before === undefined) return after
  if (after === undefined || "deferred" in after) return before
  if ("deferred" in before) return after
  return {
    preview: after.preview ?? before.preview,
    size: after.size ?? before.size,
    body: after.body === null ? before.body : (before.body ?? "") + after.body,
    roster: after.roster ?? before.roster,
    todos: after.todos ?? before.todos,
    patch: after.patch ?? before.patch,
    delegations: after.delegations,
    complete: after.complete,
  }
}

function merged(before: StructuredTool | undefined, after: StructuredTool): StructuredTool {
  const preview = mergedPreview(before?.preview, after.preview)
  return { ...before, ...after, ...(preview && { preview }) }
}

/** `held` without the preview of a call the model writes anew, whose frames
 * say each field again only once it changes. */
function withoutPreview<T extends { structured?: StructuredTool }>(held: T): T {
  if (held.structured?.preview === undefined) return held
  const { preview: _preview, ...structured } = held.structured
  return { ...held, structured }
}

function nextAttempt(call: ToolCallState): number {
  return (call.attempt ?? 0) + 1
}

/** The transcript key of the call `id`. */
export function toolKey(id: string): string {
  return `${TOOL_PREFIX}${id}`
}

export function tool(draft: Draft, id: string): ToolItem | undefined {
  const item = draft.entities[toolKey(id)]
  return item?.type === "tool" ? item : undefined
}

/** The batch or snippet the transcript shows that ran `id`, itself or through
 * a call it ran, as its `index`th call, or null: an id that merely holds a
 * colon names a call of its own. The nearest call the transcript shows decides. */
export function nestedChild(entities: Readonly<Record<string, ChatItem>>, id: string): { root: string; index: number } | null {
  for (let split = splitChildId(id); split !== null; split = splitChildId(split.root)) {
    const root = entities[toolKey(split.root)]
    if (root !== undefined) return root.type === "tool" && runsCalls(root.call) ? split : null
  }
  return null
}

/** Keeps what the call `id`, run by the call `root`, printed so far on
 * `root`'s row, where the child shows. */
function childTail(draft: Draft, root: ToolItem, id: string, tail: string) {
  if (!isOpen(root.call.execution) || root.call.childTails?.[id] === tail) return
  putTool(draft, { ...root, call: { ...root.call, childTails: { ...root.call.childTails, [id]: tail } } }, root)
}

/** Stores a call, and keeps the lists of open calls and of each Vendor
 * child's calls with it. A Vendor child's call belongs to its child's card,
 * not to the parent's turns. */
function putTool(draft: Draft, item: ToolItem, previous: ToolItem | undefined) {
  if (item.decisions && previous && isOpen(previous.call.execution) && !isOpen(item.call.execution)) {
    item = { ...item, decisions: settleCallDecisions(item.decisions) }
  }
  const child = projected(item) ? item.call.subagentId : null
  if (child === null) put(draft, item)
  else keep(draft, item)
  const open = isOpen(item.call.execution)
  if (open !== (previous !== undefined && isOpen(previous.call.execution))) {
    draft.openCalls = open ? [...draft.openCalls, item.key] : draft.openCalls.filter((key) => key !== item.key)
  }
  if (child !== null && previous?.call.subagentId !== child) {
    if (!draft.owned.children) {
      draft.children = { ...draft.children }
      draft.owned.children = true
    }
    draft.children[child] = [...(draft.children[child] ?? []), item.key]
  }
}

/**
 * A `tool_call` names a call, and each `tool_call_update` moves it on. An
 * update can overtake its call, as when a session attaches mid-turn, so an
 * unknown id gets a card from the update, and the call arriving later sits
 * under what the updates already set. A call cancelled while it was still
 * being written is announced again under the same id once the model writes
 * it anew: the card stays where it is and its run starts over. So does a
 * call the model left behind whose id a retry writes again, which leaves
 * nothing of what the old run printed or answered. A call a batch or snippet
 * runs is never announced and shows on its runner's row, which keeps only
 * what it prints.
 */
export function applyTool(draft: Draft, id: string, detail: Partial<CallDetail>, announces: boolean, said: Said = {}) {
  const key = toolKey(id)
  const found = tool(draft, id)
  if (found === undefined) {
    const nested = nestedChild(draft.entities, id)
    if (nested !== null) {
      if (detail.tail !== undefined) childTail(draft, tool(draft, nested.root)!, id, detail.tail)
      return
    }
    putTool(draft, { type: "tool", key, id, early: announces ? null : detail, call: { ...UNANNOUNCED, ...detail, ...advance(UNANNOUNCED_RUN, said, draft.now) } }, undefined)
    return
  }
  if (clears(said)) {
    const { output: _output, annotation: _annotation, resultTokens: _resultTokens, documents: _documents, preview: _preview, ...kept } = found.call.structured ?? {}
    const structured = { ...kept, ...detail.structured }
    const { title, toolName, kind, subagentId } = found.call
    const early = announces || found.early === null ? null : detail
    putTool(draft, { ...found, early, call: { ...UNANNOUNCED, title, toolName, kind, subagentId, ...detail, structured, attempt: nextAttempt(found.call), ...advance(UNANNOUNCED_RUN, said, draft.now) } }, found)
    return
  }
  const writtenAnew = announces && found.call.wire.outcome === "cancelled"
  const item = writtenAnew ? { ...found, call: withoutPreview(found.call), early: found.early && withoutPreview(found.early) } : found
  if (detail.structured) detail = { ...detail, structured: leftOutKept(merged(item.call.structured, detail.structured), item.call.structured) }
  if (writtenAnew && item.early === null) {
    const { wire: _wire, execution: _execution, provenance: _provenance, revised: _revised, abandoned: _abandoned, outcome: _outcome, durationMs: _durationMs, startedAt: _startedAt, ...shown } = item.call
    putTool(draft, { ...item, call: { ...shown, ...detail, attempt: nextAttempt(item.call), ...advance(UNANNOUNCED_RUN, said, draft.now) } }, found)
    return
  }
  const run = advance(runOf(item.call), said, draft.now)
  putTool(
    draft,
    announces && item.early !== null
      ? { ...item, early: null, call: { ...UNANNOUNCED, ...detail, ...item.early, structured: detail.structured ?? item.early.structured, ...run } }
      : { ...item, early: item.early === null ? null : { ...item.early, ...detail }, call: { ...item.call, ...detail, ...run } },
    found
  )
}

/** Marks every open call `chosen` picks, by the run `mark` makes of its own. */
export function markOpen(draft: Draft, chosen: (item: ToolItem) => boolean, mark: (run: CallRun) => CallRun) {
  for (const key of draft.openCalls.slice()) {
    const item = draft.entities[key]
    if (item?.type === "tool" && chosen(item)) putTool(draft, { ...item, call: { ...item.call, ...mark(runOf(item.call)) } }, item)
  }
}

