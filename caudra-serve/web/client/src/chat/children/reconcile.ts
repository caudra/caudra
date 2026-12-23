import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { z } from "zod"

import { caudraMeta } from "@/acp/meta"
import { carriedTurnTotals, structuredEventSchema, type StructuredEvent } from "@/acp/structured"
import { isOpen } from "@/chat/calls"
import { settleCallDecisions } from "@/chat/decisions"
import { defined, draftOf, settled, toolKey } from "@/chat/draft"
import { emptySession, finishOpenThoughts, reduce } from "@/chat/reducer"
import { NO_TURNS, NO_USAGE, transcriptKeys, type Turn, type Turns } from "@/chat/turns"
import type { ChatEvent, ChatItem, ChatSession, Decision, MessageItem, ToolItem, Transcript } from "@/chat/types"
import { TRANSCRIPT_PAGE_MESSAGES, type TaskRun, type TranscriptPage, type TranscriptSaved } from "@/orchestration/model"
import { MAX_HAVE_ID_BYTES, MAX_HAVE_IDS } from "@/sessions/meta"

import { NOT_SAVED_TEXT } from "./words"

const THOUGHT_INFIX = ":thought:"
const ID_PREFIXES = new Set(["user", "agent", "thought", "tool"])
const INJECTED_PREFIX = "injected:"
const SAVED_TURN_PREFIX = "saved:"
const LEADING_TURN = "notices:leading"
const TRAILING_TURN = "notices:trailing"
const NOT_SAVED_KEY = "notice:not-saved"
const TOOL_PREFIX = "tool:"
const DRAFTING = "drafting"
const AWAITING_APPROVAL = "awaitingApproval"
const carriedDecisionsSchema = z.object({ caudra: z.object({ decisions: z.array(z.unknown()) }) })
const indexedSchema = z.object({ caudra: z.object({ messageIndex: z.number() }) })
const encoder = new TextEncoder()
const timedMessages = new WeakMap<MessageItem, MessageItem>()
const detailed = new WeakMap<ToolItem, { live: ToolItem; shown: ToolItem }>()
const decided = new WeakMap<ToolItem, { saved: ToolItem; shown: ToolItem }>()

export type ReadPosition = number | "end"

/** A read of saved pages: where it starts, the snapshot the held pages
 * belong to, and the live ids no held page shows. */
export interface PageRead {
  position: ReadPosition
  snapshotId?: string
  have: readonly string[]
  /** It reads before the first held page, not on to the end. */
  earlier?: true
  /** The past run it reads, where the conversation shows one rather than the task's newest. */
  run?: TaskRun
}

export interface HeldPage {
  start: number
  end: number
  updates: readonly SessionUpdate[]
  notices: NonNullable<TranscriptPage["notices"]>
}

/** What this page holds of the child's saved history. */
export interface History {
  invocationId: string | null
  /** The snapshot the held pages belong to: undefined until a page is read, null for an empty history. */
  snapshotId: string | null | undefined
  stableIds: boolean
  /** Held spans of message indexes, by start, none overlapping. */
  pages: readonly HeldPage[]
  total: number
  /** How many messages the latest save of the invocation said it holds. */
  told: number
  settled: Readonly<Record<string, true>>
  finished: boolean
  dropped: boolean
  reading: PageRead | null
  /** Where the read under way goes on, to the end. */
  next: number | null
  earlier: boolean
  /** A save or an end calls for the tail again. */
  stale: boolean
  /** The last read failed: none is made again until a save, the end or the reader asks. */
  failed: boolean
}

/** Whether a live item no held page shows is older than the snapshot's end, or newer than all of it. */
export type Verdict = "saved" | "newer"

/** A live-only notice: what was added to the child's conversation for it to read. */
export interface Injected {
  key: string
  text: string
  /** The id of the live item it came after, or null for the first. */
  after: string | null
  /** Told before a rewrite: the next page read holds it under the id the history told anew gave it. */
  retiring?: true
}

/** One child's conversation: what streamed live on its session, the saved
 * pages read, and the transcript the two make by the rule the server keeps. */
export interface ChildConversation {
  subagentId: string
  /** The child's own session, or null for one read from saved pages alone. */
  sessionId: string | null
  /** The call that started it: on the parent, or on the child that delegated it. */
  parentToolCallId: string | null
  /** The conversation is drawn on saved pages: this page saw only part of it live. */
  paged: boolean
  /** The past run it shows, read from its saved pages alone, or null where it follows the task. */
  run: TaskRun | null
  live: ChatSession
  /** Live ids in the order their first frame came. */
  arrivals: readonly string[]
  verdicts: Readonly<Record<string, Verdict>>
  /** Ids a reset or a rewrite threw away, whose later frames change nothing. */
  discarded: Readonly<Record<string, true>>
  /** The assistant message each live call belongs to, where its creation said. */
  owners: Readonly<Record<string, string>>
  notices: readonly Injected[]
  history: History
  /** The held pages as a transcript, the ids they show, and the notices they carry. */
  saved: { transcript: ChatSession; ids: Readonly<Record<string, true>>; notices: readonly Injected[] }
  shown: Transcript
}

const EMPTY_HISTORY: History = {
  invocationId: null,
  snapshotId: undefined,
  stableIds: true,
  pages: [],
  total: 0,
  told: 0,
  settled: {},
  finished: false,
  dropped: false,
  reading: null,
  next: null,
  earlier: false,
  stale: false,
  failed: false,
}

function liveSession(id: string): ChatSession {
  return { ...emptySession(id, null), readiness: "ready" }
}

const NO_SAVED: ChildConversation["saved"] = { transcript: liveSession(""), ids: {}, notices: [] }

/** A child's conversation before any frame of it. One without a session,
 * such as a past `run`, is read from saved pages only, as one saved without ids. */
export function newConversation(subagentId: string, sessionId: string | null, parentToolCallId: string | null, paged: boolean, run: TaskRun | null = null): ChildConversation {
  return {
    subagentId,
    sessionId,
    parentToolCallId,
    paged: paged || sessionId === null,
    run,
    live: liveSession(sessionId ?? subagentId),
    arrivals: [],
    verdicts: {},
    discarded: {},
    owners: {},
    notices: [],
    history: sessionId === null ? { ...EMPTY_HISTORY, stableIds: false } : EMPTY_HISTORY,
    saved: NO_SAVED,
    shown: { entities: {}, turns: NO_TURNS, openCalls: [], revision: 0 },
  }
}

function storedId(id: string): string {
  const thought = id.indexOf(THOUGHT_INFIX)
  return thought === -1 ? id : id.slice(0, thought)
}

/** The message or call an item key names; a run of thinking names its message. */
export function idOf(key: string): string | null {
  const colon = key.indexOf(":")
  return colon < 0 || !ID_PREFIXES.has(key.slice(0, colon)) ? null : storedId(key.slice(colon + 1))
}

function updateId(update: SessionUpdate): string | null {
  switch (update.sessionUpdate) {
    case "user_message_chunk":
    case "agent_message_chunk":
    case "agent_thought_chunk":
      return update.messageId ? storedId(update.messageId) : null
    case "tool_call":
    case "tool_call_update":
      return update.toolCallId
    default:
      return null
  }
}

function heldEnd(history: History): number {
  return history.pages.at(-1)?.end ?? 0
}

/** Whether a live item arriving now is newer than the whole snapshot: the
 * tail is held, no save since said more, and no read is out to place it.
 * The verdict is safe even if a save holding the item is already on its way:
 * every held id is in `saved.ids`, which `drawer` checks before any verdict,
 * and that save raises `told` past the held end, so the next read puts the
 * item among the saved ones and its live copy stops drawing. */
function newerOnArrival({ paged, history }: ChildConversation): boolean {
  return paged && history.stableIds && history.snapshotId !== undefined && history.reading === null && heldEnd(history) >= history.told
}

function arrived(conversation: ChildConversation, id: string): ChildConversation {
  if (conversation.arrivals.at(-1) === id || conversation.arrivals.includes(id)) return conversation
  const verdicts = newerOnArrival(conversation) ? { ...conversation.verdicts, [id]: "newer" as const } : conversation.verdicts
  return { ...conversation, arrivals: [...conversation.arrivals, id], verdicts }
}

function withoutKeys(session: ChatSession, dropped: (key: string) => boolean): ChatSession {
  const entities = { ...session.entities }
  const owner = { ...session.turns.owner }
  const byId: Record<string, Turn> = {}
  for (const id of session.turns.order) {
    const turn = session.turns.byId[id]
    const items = turn.items.filter((key) => !dropped(key))
    const prompt = turn.prompt !== null && dropped(turn.prompt) ? null : turn.prompt
    byId[id] = items.length === turn.items.length && prompt === turn.prompt ? turn : { ...turn, items, prompt }
  }
  for (const key of Object.keys(entities)) {
    if (!dropped(key)) continue
    delete entities[key]
    delete owner[key]
  }
  const turns = { ...session.turns, byId, owner }
  return { ...session, entities, turns, openCalls: session.openCalls.filter((key) => !dropped(key)), revision: session.revision + 1 }
}

/** The live message a reset threw away, never to be saved: with its
 * thinking, the calls it made, and the drafts that came after it began. */
function streamReset(conversation: ChildConversation, messageId: string): ChildConversation {
  const { live, arrivals, owners } = conversation
  const since = arrivals.indexOf(messageId)
  const drafted = (id: string) => {
    const item = live.entities[toolKey(id)]
    return item?.type === "tool" && owners[id] === undefined && item.call.execution === DRAFTING
  }
  const calls = new Set([
    ...Object.keys(owners).filter((id) => owners[id] === messageId),
    ...(since < 0 ? [] : arrivals.slice(since + 1).filter(drafted)),
  ])
  const gone = (key: string) => (key.startsWith(TOOL_PREFIX) ? calls.has(key.slice(TOOL_PREFIX.length)) : idOf(key) === messageId)
  const discarded = { ...conversation.discarded, [messageId]: true as const }
  for (const id of calls) discarded[id] = true
  return {
    ...conversation,
    live: withoutKeys(live, gone),
    arrivals: arrivals.filter((id) => id !== messageId && !calls.has(id)),
    discarded,
  }
}

/** A call the model is writing, before its creation names it. */
function pendingCall(id: string, name: string): ChatEvent {
  return {
    type: "update",
    update: { sessionUpdate: "tool_call_update", toolCallId: id, _meta: { caudra: { toolName: name, stage: "drafting" } } },
  }
}

/** The message a live frame prompts the child with, which starts its next turn. */
function promptId(event: ChatEvent): string | null {
  return event.type === "update" && event.update.sessionUpdate === "user_message_chunk" ? updateId(event.update) : null
}

/** The child's live session with its running turn ended at `now`. */
function turnEnded(live: ChatSession, now: number | null): ChatSession {
  const draft = draftOf(live, now, now)
  finishOpenThoughts(draft)
  draft.turns.end("finished", now)
  draft.session.turn = null
  draft.session.revision++
  return settled(draft)
}

/** The last message or call the conversation shows, which a notice told before any live item follows. */
function shownTail({ shown }: ChildConversation): string | null {
  return transcriptKeys(shown.turns).map(idOf).findLast((id) => id !== null) ?? null
}

/** One frame of the child's own session, as it streamed, at `now`. Progress
 * is its parent's `childPrefill`, never part of the conversation. A prompt
 * that streams live starts a running turn, which runs until the next prompt
 * or the child's end. */
export function applyLive(conversation: ChildConversation, event: ChatEvent, now: number | null): ChildConversation {
  if (event.type === "prefill" || event.type === "request-wait") return conversation
  let applied: ChatEvent = event
  if (event.type === "structured" && !("deferred" in event.notification.event)) {
    const told = event.notification.event
    if (told.type === "stream_reset") return compose(streamReset(conversation, told.messageId))
    if (told.type === "injected") {
      const key = `${INJECTED_PREFIX}${told.message_id ?? event.notification.eventId ?? conversation.notices.length}`
      if (conversation.notices.some((notice) => notice.key === key)) return conversation
      const notice = { key, text: told.text, after: conversation.arrivals.at(-1) ?? shownTail(conversation) }
      return compose({ ...conversation, notices: [...conversation.notices, notice] })
    }
    if (told.type === "tool_pending") applied = pendingCall(told.id, told.name)
  }
  let next = conversation
  if (applied.type === "update") {
    const id = updateId(applied.update)
    if (id !== null) {
      if (conversation.discarded[id]) return conversation
      next = arrived(next, id)
      const owner = applied.update.sessionUpdate === "tool_call" ? caudraMeta(applied.update._meta).messageId : null
      if (owner !== null) next = { ...next, owners: { ...next.owners, [id]: owner } }
    }
  }
  const prompt = now === null ? null : promptId(applied)
  const live = prompt === null || next.live.turn?.promptId === prompt ? next.live : { ...next.live, turn: { promptId: prompt } }
  return compose({ ...next, live: reduce(live, [applied], now) })
}

/** A page's messages under ids made from where they stand, since a page
 * without stable ids mints new ones at each read: the same message keeps its row. */
function positionalIds(updates: readonly SessionUpdate[], start: number): SessionUpdate[] {
  const ids = new Map<string, string>()
  return updates.map((update) => {
    if (!("messageId" in update) || typeof update.messageId !== "string") return update
    let id = ids.get(update.messageId)
    if (id === undefined) {
      id = `${start}:${ids.size}`
      ids.set(update.messageId, id)
    }
    return { ...update, messageId: id }
  })
}

function insertPage(pages: readonly HeldPage[], page: HeldPage): HeldPage[] {
  const kept = pages.filter((held) => held.start !== page.start && !(held.start < page.end && page.start < held.end))
  return [...kept, page].sort((a, b) => a.start - b.start)
}

/** The decisions a saved page's update hosts, in the order they were made, each as the event its note sent live. */
function carriedDecisions(meta: unknown): StructuredEvent[] {
  const envelope = carriedDecisionsSchema.safeParse(meta)
  if (!envelope.success) return []
  return envelope.data.caudra.decisions.flatMap((decision) => {
    const event = structuredEventSchema.safeParse(decision)
    return event.success ? [event.data] : []
  })
}

/** A saved update, then the decisions it hosts and the totals of the turn
 * it ends, which the page carries on it, as a load tells them after it. */
export function savedEvents(update: SessionUpdate): ChatEvent[] {
  const totals = carriedTurnTotals(update._meta)
  const carried = totals === undefined ? carriedDecisions(update._meta) : [...carriedDecisions(update._meta), totals]
  return [{ type: "update", update }, ...carried.map((event): ChatEvent => ({ type: "structured", notification: { sessionId: "", runId: null, event } }))]
}

/** The injected notices saved pages hold, under the key their live copies
 * have, each after the last item of an earlier message: first where none is held. */
function savedNotices(pages: readonly HeldPage[]): Injected[] {
  const items = pages.flatMap((page) =>
    page.updates.flatMap((update) => {
      const id = updateId(update)
      const indexed = indexedSchema.safeParse(update._meta)
      return id === null || !indexed.success ? [] : [{ id, index: indexed.data.caudra.messageIndex }]
    }),
  )
  return pages.flatMap((page) =>
    page.notices.flatMap(({ eventId, event, messageIndex }) => {
      const told = structuredEventSchema.safeParse(event)
      if (!told.success || told.data.type !== "injected") return []
      const after = items.findLast((item) => item.index < messageIndex)?.id ?? null
      return [{ key: `${INJECTED_PREFIX}${told.data.message_id ?? eventId}`, text: told.data.text, after }]
    }),
  )
}

function savedOf(pages: readonly HeldPage[]): ChildConversation["saved"] {
  const events = pages.flatMap((page) => page.updates.flatMap(savedEvents))
  const transcript = reduce(liveSession(""), events)
  const ids: Record<string, true> = {}
  for (const key of Object.keys(transcript.entities)) {
    const id = idOf(key)
    if (id !== null) ids[id] = true
  }
  return { transcript, ids, notices: savedNotices(pages) }
}

/** The live calls that wait on an ask, and the messages that own them. */
function askingIds({ live, owners }: ChildConversation): Set<string> {
  const asking = new Set<string>()
  for (const key of live.openCalls) {
    const item = live.entities[key]
    if (item?.type !== "tool" || item.call.execution !== AWAITING_APPROVAL) continue
    asking.add(item.id)
    if (owners[item.id] !== undefined) asking.add(owners[item.id])
  }
  return asking
}

/** Drops the held pages and the live items, to read the history told anew
 * from its end. A call that waits on an ask stays, with the message that
 * owns it, so the reader can still answer it. */
function rewrite(conversation: ChildConversation, invocationId: string | null, told: number): ChildConversation {
  const asking = askingIds(conversation)
  const discarded = { ...conversation.discarded }
  for (const id of conversation.arrivals) if (!asking.has(id)) discarded[id] = true
  const kept = (id: string | null) => id !== null && asking.has(id)
  return {
    ...conversation,
    paged: true,
    live: asking.size === 0 ? { ...liveSession(conversation.live.id), totals: conversation.live.totals } : withoutKeys(conversation.live, (key) => !kept(idOf(key))),
    arrivals: conversation.arrivals.filter(kept),
    verdicts: {},
    owners: Object.fromEntries(Object.entries(conversation.owners).filter(([id]) => asking.has(id))),
    discarded,
    notices: conversation.notices.map((notice): Injected => ({ ...notice, retiring: true })),
    history: { ...EMPTY_HISTORY, invocationId, told },
    saved: NO_SAVED,
  }
}

/** A save the parent was told of: more to read, or a history told anew. */
export function applySave(conversation: ChildConversation, save: TranscriptSaved): ChildConversation {
  const { history } = conversation
  const held = history.snapshotId ?? null
  if (save.rewritten || (held !== null && save.snapshotId !== undefined && save.snapshotId !== held)) {
    return compose(rewrite(conversation, save.invocationId, save.messages))
  }
  const continued = history.invocationId !== null && save.invocationId !== history.invocationId
  const told = continued ? save.messages : Math.max(history.told, save.messages)
  return { ...conversation, history: { ...history, invocationId: save.invocationId, told, stale: history.stale || !history.stableIds, failed: false } }
}

/** The child ended at `now`, and so did the turn it ran: the next read of
 * its tail tells whether its saved transcript is whole, and which live items
 * it never saved. A child seen whole live reads it too, once. */
export function applyEnd(conversation: ChildConversation, now: number | null): ChildConversation {
  const { live, history } = conversation
  const ended = live.turn === null ? conversation : compose({ ...conversation, live: turnEnded(live, now) })
  return history.finished ? ended : { ...ended, history: { ...history, stale: true, failed: false } }
}

export function applyEarlier(conversation: ChildConversation): ChildConversation {
  return { ...conversation, history: { ...conversation.history, earlier: true, failed: false } }
}

function pageStart(page: TranscriptPage, read: PageRead): number {
  if (page.start !== undefined) return page.start
  if (typeof read.position === "number") return read.position
  return page.prevCursor == null ? 0 : page.prevCursor + TRANSCRIPT_PAGE_MESSAGES
}

/** A page `read` answered. A page of another run than the past one the
 * conversation shows answers no read it made, and changes nothing. */
export function applyPage(conversation: ChildConversation, read: PageRead, page: TranscriptPage): ChildConversation {
  if (conversation.run !== null && page.invocationId !== conversation.run.invocationId) return conversation
  const { history } = conversation
  const held = history.snapshotId ?? null
  if (page.snapshotChanged || (held !== null && page.snapshotId !== undefined && page.snapshotId !== held)) {
    return compose(rewrite(conversation, page.invocationId, page.total ?? history.told))
  }
  const start = pageStart(page, read)
  const end = page.end ?? page.nextCursor ?? page.total ?? start
  const updates = page.stableIds ? (page.updates as SessionUpdate[]) : positionalIds(page.updates as SessionUpdate[], start)
  const pages = insertPage(history.pages, { start, end, updates, notices: page.notices ?? [] })
  const saved = new Set(page.saved)
  const verdicts = { ...conversation.verdicts }
  for (const id of read.have) verdicts[id] = saved.has(id) ? "saved" : "newer"
  const settled = { ...history.settled }
  for (const id of page.settled ?? []) settled[id] = true
  const onward = read.earlier === undefined && read.position !== "end" ? page.nextCursor : null
  return compose({
    ...conversation,
    verdicts,
    notices: conversation.notices.filter((notice) => notice.retiring === undefined),
    history: {
      ...history,
      reading: null,
      invocationId: page.invocationId,
      snapshotId: page.snapshotId ?? null,
      stableIds: page.stableIds ?? false,
      pages,
      total: page.total ?? end,
      told: Math.max(history.told, page.total ?? end),
      settled,
      finished: page.finished ?? false,
      dropped: page.dropped ?? false,
      next: onward,
      earlier: read.earlier === undefined && history.earlier,
      stale: false,
      failed: false,
    },
    saved: savedOf(pages),
  })
}

/** One saved page `start` begins, read on its own, as the transcript it shows. */
export function pageTranscript(page: TranscriptPage, start: number): Transcript {
  return applyPage(newConversation(page.taskId, null, null, true), { position: start, have: [] }, page).shown
}

/** A read that failed: the conversation keeps what it holds, and reads again at the next save, at its end, or when asked. */
export function applyReadFailed(conversation: ChildConversation): ChildConversation {
  return { ...conversation, history: { ...conversation.history, reading: null, next: null, earlier: false, stale: false, failed: true } }
}

/** The live ids, and the messages that own live calls, that no held page
 * shows and no answer placed, within the bounds one request takes. */
export function unplaced(conversation: ChildConversation): string[] {
  const { arrivals, verdicts, discarded, owners, saved } = conversation
  const asked = new Set<string>()
  for (const id of arrivals) {
    for (const candidate of [id, owners[id]]) {
      if (candidate === undefined || discarded[candidate] || saved.ids[candidate] || verdicts[candidate] !== undefined) continue
      if (encoder.encode(candidate).length <= MAX_HAVE_ID_BYTES) asked.add(candidate)
    }
  }
  return [...asked].slice(0, MAX_HAVE_IDS)
}

/** The read the conversation needs next, or null while it needs none or one is out. */
export function nextRead(conversation: ChildConversation): PageRead | null {
  const read = pageNeeded(conversation)
  return read === null || conversation.run === null ? read : { ...read, run: conversation.run }
}

function pageNeeded(conversation: ChildConversation): PageRead | null {
  const { history } = conversation
  if (history.reading !== null || history.failed || (!conversation.paged && !history.stale)) return null
  const have = history.stableIds ? unplaced(conversation) : []
  if (history.snapshotId === undefined) return { position: "end", have }
  const snapshot = history.snapshotId === null ? {} : { snapshotId: history.snapshotId }
  if (history.next !== null) return { position: history.next, ...snapshot, have }
  const first = history.pages[0]
  if (history.earlier && first !== undefined && first.start > 0) {
    return { position: Math.max(0, first.start - TRANSCRIPT_PAGE_MESSAGES), ...snapshot, have, earlier: true }
  }
  if (history.told > heldEnd(history) || have.length > 0 || history.stale) {
    return { position: history.pages.at(-1)?.start ?? "end", ...snapshot, have }
  }
  return null
}

export function startRead(conversation: ChildConversation, read: PageRead): ChildConversation {
  return { ...conversation, history: { ...conversation.history, reading: read } }
}

/** The first message index the held pages show, while earlier ones are not held. */
export function earlierThan({ paged, history }: ChildConversation): number | null {
  const first = history.pages[0]
  return paged && first !== undefined && first.start > 0 ? first.start : null
}

function terminal(item: ChatItem | undefined): boolean {
  return item?.type === "tool" && !isOpen(item.call.execution)
}

/** Whether the saved transcript is the whole conversation: the child ended and its last save is read. */
function whole({ history }: ChildConversation): boolean {
  return history.finished && !history.dropped && history.snapshotId !== undefined && history.total >= history.told
}

/** Whether the live item `id` is drawn, after the saved items. A child seen
 * whole live draws every live item until a read of its tail says which it
 * never saved. A call that waits on an ask draws until a page shows it. */
function drawer(conversation: ChildConversation): (id: string) => boolean {
  const { paged, history, verdicts, discarded, owners, arrivals, saved } = conversation
  const savedHere = (id: string) => saved.ids[id] === true || verdicts[id] === "saved"
  const lastSaved = arrivals.findLastIndex(savedHere)
  const order = new Map(arrivals.map((id, index) => [id, index]))
  const complete = whole(conversation)
  const asking = askingIds(conversation)
  return (id) => {
    if (discarded[id]) return false
    if (!paged) {
      if (verdicts[id] !== "newer") return true
      const owner = owners[id]
      return !complete && (owner === undefined || verdicts[owner] !== "saved")
    }
    if (asking.has(id) && !savedHere(id)) return true
    if (!history.stableIds || complete || savedHere(id) || verdicts[id] !== "newer") return false
    if ((order.get(id) ?? Infinity) < lastSaved) return false
    const owner = owners[id]
    return owner === undefined || !savedHere(owner)
  }
}

function sameItems(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((key, index) => key === b[index])
}

/** Whether a turn drawn before still shows what `source` says of it, with `prompt` and `items`. */
function sameTurn(before: Turn, source: Turn, prompt: string | null, items: readonly string[]): boolean {
  return (
    before.prompt === prompt &&
    before.state === source.state &&
    before.startedAt === source.startedAt &&
    before.endedAt === source.endedAt &&
    before.usage === source.usage &&
    before.replayed === source.replayed &&
    sameItems(before.items, items)
  )
}

/** A saved turn with what this page saw of it live: when it ran, and what it used. */
function timedTurn(saved: Turn, live: Turns): Turn {
  const id = saved.prompt === null ? undefined : live.owner[saved.prompt]
  const seen = id === undefined ? undefined : live.byId[id]
  if (seen === undefined || seen.prompt !== saved.prompt) return saved
  return { ...saved, state: seen.state, startedAt: seen.startedAt, endedAt: seen.endedAt, usage: seen.usage, ...(seen.replayed === undefined ? {} : { replayed: seen.replayed }) }
}

/** A saved message with how long it took, which only its live copy says,
 * the same object for as long as the two are. */
function timedMessage(saved: MessageItem, durationMs: number): MessageItem {
  const known = timedMessages.get(saved)
  if (known?.durationMs === durationMs) return known
  const timed = { ...saved, durationMs }
  timedMessages.set(saved, timed)
  return timed
}

/** The decisions a call's saved and live copies hold together: the saved
 * ones, then each live one past as many of its subject and feature, the
 * reducer's identity of a decision, as the saved ones hold, but none still
 * pending on a call that `ended`. */
function mergedDecisions(saved: readonly Decision[] | undefined, live: readonly Decision[] | undefined, ended: boolean): readonly Decision[] | undefined {
  const fresh = ended && live ? settleCallDecisions(live) : live
  if (saved === undefined || fresh === undefined) return saved ?? fresh
  const key = ({ subject, feature }: Decision) => JSON.stringify([subject, feature])
  const unmatched = new Map<string, number>()
  for (const decision of saved) unmatched.set(key(decision), (unmatched.get(key(decision)) ?? 0) + 1)
  const added = fresh.filter((decision) => {
    const left = unmatched.get(key(decision)) ?? 0
    unmatched.set(key(decision), left - 1)
    return left <= 0
  })
  return added.length === 0 ? saved : [...saved, ...added]
}

/** The live copy of a call drawn in place of its saved one, with the
 * decisions the saved one holds too. The same object for as long as both
 * copies are. */
function withSavedDecisions(live: ToolItem, saved: ToolItem): ToolItem {
  const known = decided.get(live)
  if (known?.saved === saved) return known.shown
  const decisions = mergedDecisions(saved.decisions, live.decisions, terminal(live))
  const shown = decisions === live.decisions ? live : { ...live, ...defined({ decisions }) }
  decided.set(live, { saved, shown })
  return shown
}

/** A saved call with what only its live copy says: the structured output
 * it ended with, where the page carries none, the decisions made on it
 * that the page does not carry, settled once the saved call ended, and
 * what it printed while it still runs. The same object for as long as the
 * live copy is. */
function withLiveDetail(saved: ToolItem, live: ToolItem): ToolItem {
  const known = detailed.get(saved)
  if (known?.live === live) return known.shown
  const { call } = saved
  const ended = terminal(saved)
  const output = call.structured?.output ?? (terminal(live) ? live.call.structured?.output : undefined)
  const decisions = mergedDecisions(saved.decisions, live.decisions, ended)
  const tail = call.tail ?? (ended ? undefined : live.call.tail)
  const childTails = call.childTails ?? (ended ? undefined : live.call.childTails)
  const printedLines = call.printedLines ?? (ended ? undefined : live.call.printedLines)
  const childLines = call.childLines ?? (ended ? undefined : live.call.childLines)
  const carried =
    output !== call.structured?.output ||
    decisions !== saved.decisions ||
    tail !== call.tail ||
    childTails !== call.childTails ||
    printedLines !== call.printedLines ||
    childLines !== call.childLines
  const structured = output === undefined ? undefined : { ...call.structured, output }
  const shown = carried
    ? { ...saved, ...defined({ decisions }), call: { ...call, ...defined({ structured, tail, childTails, printedLines, childLines }) } }
    : saved
  detailed.set(saved, { live, shown })
  return shown
}

function noticeTurn(id: string): Turn {
  return { id, prompt: null, items: [], state: "finished", startedAt: null, endedAt: null, usage: NO_USAGE }
}

/** The transcript the saved pages and the live items make: saved items by
 * their order on the pages, then live items newer than the whole snapshot
 * in arrival order, each injected notice after the item it followed, a
 * notice the pages carry drawn once, where they place it. Turns whose items
 * did not change stay the same objects. */
export function compose(conversation: ChildConversation): ChildConversation {
  const { live, saved, history, paged, verdicts } = conversation
  const previous = conversation.shown
  const carried = new Set(saved.notices.map((notice) => notice.key))
  const notices = paged ? [...saved.notices, ...conversation.notices.filter((notice) => !carried.has(notice.key))] : conversation.notices
  if (!paged && !history.dropped && notices.length === 0 && Object.keys(verdicts).length === 0) {
    return { ...conversation, shown: { entities: live.entities, turns: live.turns, openCalls: [], revision: previous.revision + 1 } }
  }
  const draws = drawer(conversation)
  const minted = !paged || (history.stableIds && !whole(conversation))
  const drawn = (key: string) => {
    const id = idOf(key)
    return id === null ? minted : draws(id)
  }
  const entities: Record<string, ChatItem> = paged ? { ...saved.transcript.entities } : {}
  const order: string[] = []
  const byId: Record<string, Turn> = {}
  const owner: Record<string, string> = {}
  const revs: Record<string, number> = {}
  const anchored = new Map<string, Injected[]>()
  for (const notice of notices) if (notice.after !== null) anchored.set(notice.after, [...(anchored.get(notice.after) ?? []), notice])
  const placed = new Set<string>()
  const withNotices = (keys: readonly string[]) =>
    keys.flatMap((key, index) => {
      const id = idOf(key)
      if (id === null || idOf(keys[index + 1] ?? "") === id) return [key]
      const after = (anchored.get(id) ?? []).filter((notice) => !placed.has(notice.key))
      for (const notice of after) {
        placed.add(notice.key)
        entities[notice.key] = { type: "notice", key: notice.key, text: notice.text, observation: true }
      }
      return [key, ...after.map((notice) => notice.key)]
    })
  const addTurn = (id: string, source: Turn, prompt: string | null, items: string[], rev: number) => {
    const before = previous.turns.byId[id]
    order.push(id)
    byId[id] = before !== undefined && sameTurn(before, source, prompt, items) ? before : { ...source, id, prompt, items }
    revs[id] = rev
    for (const key of prompt === null ? items : [prompt, ...items]) owner[key] = id
  }
  if (paged) {
    for (const turnId of saved.transcript.turns.order) {
      const turn = saved.transcript.turns.byId[turnId]
      const keys = withNotices(turn.prompt === null ? turn.items : [turn.prompt, ...turn.items])
      addTurn(`${SAVED_TURN_PREFIX}${turnId}`, timedTurn(turn, live.turns), turn.prompt, keys.filter((key) => key !== turn.prompt), saved.transcript.turns.revs[turnId] ?? 0)
    }
    for (const id of Object.keys(saved.ids)) {
      const key = toolKey(id)
      const mine = live.entities[key]
      const kept = saved.transcript.entities[key]
      if (mine?.type !== "tool" || kept?.type !== "tool") continue
      entities[key] = !terminal(kept) && (terminal(mine) || !history.settled[id]) ? withSavedDecisions(mine, kept) : withLiveDetail(kept, mine)
    }
    for (const [key, mine] of Object.entries(live.entities)) {
      const kept = saved.transcript.entities[key]
      if (mine.type === "message" && mine.durationMs !== undefined && kept?.type === "message" && kept.durationMs === undefined) entities[key] = timedMessage(kept, mine.durationMs)
    }
  }
  for (const turnId of live.turns.order) {
    const turn = live.turns.byId[turnId]
    const prompt = turn.prompt !== null && drawn(turn.prompt) ? turn.prompt : null
    const keys = withNotices(turn.prompt === null ? turn.items : [turn.prompt, ...turn.items])
    const items = keys.filter((key) => key !== turn.prompt && (key.startsWith(INJECTED_PREFIX) || drawn(key)))
    if (prompt === null && items.length === 0) continue
    for (const key of prompt === null ? items : [prompt, ...items]) if (!key.startsWith(INJECTED_PREFIX)) entities[key] = live.entities[key]
    addTurn(turnId, turn, prompt, items, live.turns.revs[turnId] ?? 0)
  }
  const leading = notices.filter((notice) => notice.after === null).map((notice) => notice.key)
  if (history.dropped && order.length === 0) leading.push(NOT_SAVED_KEY)
  const trailing = notices.filter((notice) => notice.after !== null && !placed.has(notice.key)).map((notice) => notice.key)
  for (const notice of notices) entities[notice.key] ??= { type: "notice", key: notice.key, text: notice.text, observation: true }
  if (leading.includes(NOT_SAVED_KEY)) entities[NOT_SAVED_KEY] = { type: "notice", key: NOT_SAVED_KEY, text: NOT_SAVED_TEXT }
  const ends = [
    [LEADING_TURN, leading],
    [TRAILING_TURN, trailing],
  ] as const
  for (const [id, items] of ends) {
    if (items.length === 0) continue
    addTurn(id, noticeTurn(id), null, [...items], 0)
    if (id === LEADING_TURN) order.unshift(order.pop()!)
  }
  const unchanged = sameItems(order, previous.turns.order) && order.every((id) => byId[id] === previous.turns.byId[id] && revs[id] === previous.turns.revs[id])
  const turns: Turns = unchanged ? previous.turns : { order, byId, owner, revs, minted: 0 }
  return { ...conversation, shown: { entities, turns, openCalls: [], revision: previous.revision + 1 } }
}
