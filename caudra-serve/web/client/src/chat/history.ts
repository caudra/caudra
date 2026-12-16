import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { z } from "zod"

import { savedEvents } from "@/chat/children/reconcile"
import { emptySession, reduce } from "@/chat/reducer"
import { turnKeys, type Turn } from "@/chat/turns"
import type { ChatItem, ChatSession, SessionHistory } from "@/chat/types"
import { SESSION_TRANSCRIPT_FEATURE, sessionTranscriptMetaSchema, type SessionPage } from "@/sessions/meta"
import { sessionFeatures } from "@/sessions/rename"

const tailSchema = z.object({ caudra: z.object({ transcript: sessionTranscriptMetaSchema }) })

export function loadedHistory(meta: unknown): SessionHistory | undefined {
  const parsed = tailSchema.safeParse(meta)
  if (!parsed.success) return undefined
  const { start, prevCursor, snapshotId, total } = parsed.data.caudra.transcript
  return { start, prevCursor, snapshotId, total, enabled: sessionFeatures(meta).includes(SESSION_TRANSCRIPT_FEATURE), reading: null, failed: false, prepended: 0 }
}

/** Reduce only the incoming page. Start both local id counters past the live
 * ones and keep the live copy of every overlapping message or call. */
export function prependPage(session: ChatSession, history: SessionHistory, page: SessionPage): ChatSession {
  const base = emptySession(session.id, session.cwd, session.node)
  const earlier = reduce(
    { ...base, minted: session.minted, turns: { ...base.turns, minted: session.turns.minted } },
    (page.updates as SessionUpdate[]).flatMap(savedEvents)
  )
  const { turns } = session
  const prefix: Turn[] = []
  let prepended = history.prepended
  for (const id of earlier.turns.order) {
    const turn = earlier.turns.byId[id]
    const prompt = turn.prompt !== null && !session.entities[turn.prompt] ? turn.prompt : null
    const items = turn.items.filter((key) => !session.entities[key])
    if (prompt === null && !items.length) continue
    prefix.push({ ...turn, prompt, items })
    prepended += items.length + (prompt === null ? 0 : 1)
  }

  // A page boundary can split a turn. Keep the existing turn id and live state.
  const first = turns.byId[turns.order[0]]
  const byId = { ...turns.byId }
  const owner = { ...turns.owner }
  const revs = { ...turns.revs }
  if (first?.prompt === null && prefix.length) {
    const before = prefix.pop()!
    byId[first.id] = { ...first, prompt: before.prompt, items: [...before.items, ...first.items] }
    revs[first.id]++
    for (const key of turnKeys(before)) owner[key] = first.id
  }
  for (const turn of prefix) {
    byId[turn.id] = turn
    revs[turn.id] = earlier.turns.revs[turn.id]
    for (const key of turnKeys(turn)) owner[key] = turn.id
  }
  const { start, prevCursor, snapshotId, total } = page
  return {
    ...session,
    history: { ...history, start, prevCursor, snapshotId, total, reading: null, prepended },
    minted: earlier.minted,
    entities: { ...earlier.entities, ...session.entities },
    turns: { order: [...prefix.map((turn) => turn.id), ...turns.order], byId, owner, revs, minted: earlier.turns.minted },
  }
}

/** Keep the load's tail and anything received since, without paging state. */
export function sessionTail({ history, ...session }: ChatSession): ChatSession {
  let skip = history?.prepended ?? 0
  if (!skip) return session
  const { turns } = session
  const order: string[] = []
  const byId: Record<string, Turn> = {}
  const owner: Record<string, string> = {}
  const revs: Record<string, number> = {}
  const entities: Record<string, ChatItem> = {}
  for (const id of turns.order) {
    const turn = turns.byId[id]
    const size = turn.items.length + (turn.prompt === null ? 0 : 1)
    if (skip && skip >= size) {
      skip -= size
      continue
    }
    order.push(id)
    byId[id] = skip ? { ...turn, prompt: null, items: turnKeys(turn).slice(skip) } : turn
    skip = 0
    revs[id] = turns.revs[id]
    for (const key of turnKeys(byId[id])) {
      owner[key] = id
      entities[key] = session.entities[key]
    }
  }
  return { ...session, entities, turns: { order, byId, owner, revs, minted: turns.minted } }
}
