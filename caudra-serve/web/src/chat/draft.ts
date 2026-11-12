import type { ToolCall, ToolCallUpdate } from "@agentclientprotocol/sdk"

import { caudraMeta } from "@/acp/meta"
import { structuredTool } from "@/acp/structured"
import { advance, isOpen, runOf, UNANNOUNCED_RUN, type CallRun, type Said } from "@/chat/calls"
import { editTurns, type TurnsEdit } from "@/chat/turns"
import type { CallDetail, ChatItem, ChatSession, NoticeItem, ToolItem } from "@/chat/types"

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

/** Stores `item`: a new prompt starts a turn, any other new item joins the last one. */
export function put(draft: Draft, item: ChatItem) {
  const known = item.key in draft.entities
  ownEntities(draft)
  draft.entities[item.key] = item
  draft.session.revision++
  if (known) draft.turns.touch(item.key)
  else if (item.type === "message" && item.role === "user") draft.turns.begin(item.key, draft.session.turn === null ? "finished" : "running", draft.now)
  else draft.turns.append(item.key)
}

export function remove(draft: Draft, key: string) {
  if (!(key in draft.entities)) return
  ownEntities(draft)
  delete draft.entities[key]
  draft.turns.remove(key)
  draft.session.revision++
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
  const { stage, outcome, durationMs, ...structured } = structuredTool(meta) ?? {}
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
    said: { ...(stage === undefined ? {} : { stage }), ...defined({ status: update.status ?? undefined, outcome, durationMs }) },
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

/** The transcript key of the call `id`. */
export function toolKey(id: string): string {
  return `${TOOL_PREFIX}${id}`
}

export function tool(draft: Draft, id: string): ToolItem | undefined {
  const item = draft.entities[toolKey(id)]
  return item?.type === "tool" ? item : undefined
}

/** Stores a call, and keeps the lists of open calls and of each subagent's calls with it. */
function putTool(draft: Draft, item: ToolItem, previous: ToolItem | undefined) {
  put(draft, item)
  const open = isOpen(item.call.execution)
  if (open !== (previous !== undefined && isOpen(previous.call.execution))) {
    draft.openCalls = open ? [...draft.openCalls, item.key] : draft.openCalls.filter((key) => key !== item.key)
  }
  const { subagentId } = item.call
  if (subagentId !== null && previous?.call.subagentId !== subagentId) {
    if (!draft.owned.children) {
      draft.children = { ...draft.children }
      draft.owned.children = true
    }
    draft.children[subagentId] = [...(draft.children[subagentId] ?? []), item.key]
  }
}

/**
 * A `tool_call` names a call, and each `tool_call_update` moves it on. An
 * update can overtake its call, as when a session attaches mid-turn, so an
 * unknown id gets a card from the update, and the call arriving later sits
 * under what the updates already set. A call cancelled while it was still
 * being written is announced again under the same id once the model writes
 * it anew: the card stays where it is and its run starts over.
 */
export function applyTool(draft: Draft, id: string, detail: Partial<CallDetail>, announces: boolean, said: Said = {}) {
  const key = toolKey(id)
  const item = tool(draft, id)
  if (item === undefined) {
    putTool(draft, { type: "tool", key, id, early: announces ? null : detail, call: { ...UNANNOUNCED, ...detail, ...advance(UNANNOUNCED_RUN, said, draft.now) } }, undefined)
    return
  }
  if (detail.structured) detail = { ...detail, structured: { ...item.call.structured, ...detail.structured } }
  if (announces && item.early === null && item.call.wire.outcome === "cancelled") {
    const { wire: _wire, execution: _execution, provenance: _provenance, outcome: _outcome, durationMs: _durationMs, startedAt: _startedAt, ...shown } = item.call
    putTool(draft, { ...item, call: { ...shown, ...detail, ...advance(UNANNOUNCED_RUN, said, draft.now) } }, item)
    return
  }
  const run = advance(runOf(item.call), said, draft.now)
  putTool(
    draft,
    announces && item.early !== null
      ? { ...item, early: null, call: { ...UNANNOUNCED, ...detail, ...item.early, structured: detail.structured ?? item.early.structured, ...run } }
      : { ...item, early: item.early === null ? null : { ...item.early, ...detail }, call: { ...item.call, ...detail, ...run } },
    item
  )
}

/** Marks every open call `chosen` picks, by the run `mark` makes of its own. */
export function markOpen(draft: Draft, chosen: (item: ToolItem) => boolean, mark: (run: CallRun) => CallRun) {
  for (const key of draft.openCalls.slice()) {
    const item = draft.entities[key]
    if (item?.type === "tool" && chosen(item)) putTool(draft, { ...item, call: { ...item.call, ...mark(runOf(item.call)) } }, item)
  }
}

