import { childReads, reduceChildren } from "@/chat/children/session"
import { cardKind, placeVendorCards } from "@/chat/children/vendor/links"
import { reduce } from "@/chat/reducer"
import { askDraftKey, isDeferred, type AskDraft } from "@/chat/question"
import type { Ask, ChatEvent, ChatSession } from "@/chat/types"
import type { Effect } from "@/chat/machine/effects"
import type { Failure } from "@/chat/machine/messages"
import { NO_NODE_CHAT, type ChatConnection, type ChatModel, type EventList, type NodeChat, type World } from "@/chat/machine/model"
import { sessionFeatures } from "@/chat/machine/selectors"
import { SELF_NODE } from "@/lib/node"
import { instanceKey, sessionTarget, type InstanceTarget } from "@/nodes/routing"
import { LIST_FEATURE, type TranscriptSaved } from "@/orchestration/model"

/** One update in progress: `m` is a fresh shallow copy of the model, whose
 * fields handlers replace, never change in place. */
export interface Ctx {
  m: ChatModel
  world: World
  fx: Effect[]
  /** When the message arrived, or null where nobody says. */
  now: number | null
  /** An event was queued that the person must see at once, so the queue is applied before the update ends. */
  urgent: boolean
}

/** What does not wait for the next frame: a request for an answer, the end
 * of a turn, and what a press of stop did. */
const URGENT: ReadonlySet<ChatEvent["type"]> = new Set(["ask", "turn-ended", "stop-requested", "stop-refused"])

export function emit(ctx: Ctx, effect: Effect) {
  ctx.fx.push(effect)
}

export function keyOf(target: InstanceTarget): string {
  return instanceKey(target.node, target.instance)
}

export function sessionKey(m: Pick<ChatModel, "sessions">, sessionId: string): string {
  return keyOf(sessionTarget(m, sessionId))
}

/** The open channel to `key`, or null while none is open. */
export function openChannel(m: Pick<ChatModel, "links">, key: string): number | null {
  const link = m.links[key]
  return link?.open ? link.channel : null
}

/** Whether `channel` is still the open channel to `key`. */
export function live(m: Pick<ChatModel, "links">, key: string, channel: number): boolean {
  return openChannel(m, key) === channel
}

export function without<T>(record: Record<string, T>, key: string | number): Record<string, T> {
  if (!Object.hasOwn(record, key)) return record
  const next = { ...record }
  delete next[key]
  return next
}

export function eventArray(list: EventList): ChatEvent[] {
  const events: ChatEvent[] = []
  for (let node = list; node !== null; node = node.next) events.push(node.event)
  return events.reverse()
}

export function patchSession(ctx: Ctx, sessionId: string, change: Partial<ChatSession>) {
  const session = ctx.m.sessions[sessionId]
  if (session) ctx.m.sessions = { ...ctx.m.sessions, [sessionId]: { ...session, ...change } }
}

export function changeNodeChat(ctx: Ctx, target: InstanceTarget, change: Partial<NodeChat>) {
  const key = keyOf(target)
  const nodeChats = ctx.m.nodeChats
  ctx.m.nodeChats = { ...nodeChats, [key]: { ...(nodeChats[key] ?? NO_NODE_CHAT), ...change } }
}

export function connectionOf(m: ChatModel, target: InstanceTarget): ChatConnection {
  return target.node === SELF_NODE ? m.chatConnection : (m.nodeChats[keyOf(target)] ?? NO_NODE_CHAT).connection
}

export function setConnection(ctx: Ctx, target: InstanceTarget, connection: ChatConnection) {
  if (target.node === SELF_NODE) ctx.m.chatConnection = connection
  else changeNodeChat(ctx, target, { connection })
}

export function endedFor(m: ChatModel, target: InstanceTarget): boolean {
  return target.node !== SELF_NODE && (m.nodeChats[keyOf(target)]?.ended ?? null) !== null
}

/** What a chat failure shows: none once the browser is signed out, which the
 * shell then finds, so the page shows only the sign-in. */
export function shown(ctx: Ctx, error: Failure): string | null {
  if (error.signedOut) {
    emit(ctx, { type: "ShowSignIn" })
    return null
  }
  return error.message
}

export function supports(ctx: Ctx, sessionId: string, feature: string): boolean {
  const { serverFeatures, sessionControls } = ctx.world
  return sessionFeatures({ serverFeatures, sessionControls, nodeChats: ctx.m.nodeChats, sessions: ctx.m.sessions }, sessionId).includes(feature)
}

export function putDraft(ctx: Ctx, sessionId: string, key: string, draft: AskDraft | null) {
  const drafts = ctx.m.askDrafts[sessionId] ?? {}
  ctx.m.askDrafts = { ...ctx.m.askDrafts, [sessionId]: draft === null ? without(drafts, key) : { ...drafts, [key]: draft } }
}

/** The asks still open in `sessionId`, oldest first. */
export function openAsks(m: Pick<ChatModel, "pendingAsks">, sessionId: string): Ask[] {
  return Object.values(m.pendingAsks).flatMap((open) => (open.sessionId === sessionId ? [open.ask] : []))
}

/** Drops the drafts no open ask holds. At a turn's end, as in the terminal,
 * the oldest question put off comes back from aside where none shows, since
 * the agent may now wait on its answer. */
function tidyDrafts(ctx: Ctx, sessionId: string, turnEnded: boolean) {
  const drafts = ctx.m.askDrafts[sessionId]
  if (drafts === undefined) return
  const open = openAsks(ctx.m, sessionId)
  const held = new Set(open.map(askDraftKey))
  const kept = Object.fromEntries(Object.entries(drafts).filter(([key]) => held.has(key)))
  if (Object.keys(kept).length !== Object.keys(drafts).length) ctx.m.askDrafts = { ...ctx.m.askDrafts, [sessionId]: kept }
  const deferred = open.filter(isDeferred)
  const aside = (ask: Ask) => kept[askDraftKey(ask)]?.aside === true
  if (!turnEnded || deferred.length === 0 || !deferred.every(aside)) return
  const oldest = askDraftKey(deferred[0]!)
  putDraft(ctx, sessionId, oldest, { ...kept[oldest]!, aside: false })
}

export function enqueue(ctx: Ctx, sessionId: string, event: ChatEvent) {
  if (event.type === "reset") emit(ctx, { type: "DiscardReview", sessionId })
  if (event.type === "turn-ended") ctx.m.settledAsks = without(ctx.m.settledAsks, sessionId)
  if (event.type === "turn-ended" || event.type === "reset") tidyDrafts(ctx, sessionId, event.type === "turn-ended")
  ctx.m.queued = { sessionId, event, next: ctx.m.queued }
  ctx.urgent ||= URGENT.has(event.type)
}

/** Holds `event` while the session's load is answered, else queues it. */
export function deliverSession(ctx: Ctx, sessionId: string, event: ChatEvent) {
  const held = ctx.m.held[sessionId]
  if (held === undefined) {
    enqueue(ctx, sessionId, event)
    return
  }
  const count = held.count + 1
  ctx.m.held = { ...ctx.m.held, [sessionId]: { ...held, events: { sessionId, event, next: held.events }, count } }
  emit(ctx, { type: "Held", sessionId, count })
}

/** Delivers what a socket heard about a session, unless the session shows
 * on another instance. */
export function deliverFrom(ctx: Ctx, key: string, sessionId: string, event: ChatEvent) {
  if (!ctx.m.sessions[sessionId] || sessionKey(ctx.m, sessionId) === key) deliverSession(ctx, sessionId, event)
}

/** Follows the server's word that `sessionId` works in `cwd`. */
export function relocated(ctx: Ctx, sessionId: string, cwd: string) {
  if (ctx.m.sessions[sessionId]?.cwd !== cwd) {
    patchSession(ctx, sessionId, { cwd })
    emit(ctx, { type: "RefreshSessions" })
  }
}

function transcriptSave(event: ChatEvent): TranscriptSaved | null {
  if (event.type !== "structured") return null
  const saved = event.notification.event
  return "type" in saved && saved.type === "task_transcript_saved" ? saved : null
}

/** Whether an event can change what the Tasks panel lists or shows. */
function changesTasks(event: ChatEvent): boolean {
  switch (event.type) {
    case "subagent":
    case "background-task":
    case "turn-ended":
      return true
    case "structured":
      return "type" in event.notification.event && event.notification.event.type === "task_guidance_queued"
    case "child-background":
      return event.standing === "moved"
    case "update":
      return event.update.sessionUpdate === "tool_call_update" && ["completed", "failed"].includes(event.update.status ?? "")
    default:
      return false
  }
}

/** Starts the page reads the session's children need, over the session's open socket. */
function readChildren(ctx: Ctx, session: ChatSession): ChatSession {
  const key = sessionKey(ctx.m, session.id)
  const channel = openChannel(ctx.m, key)
  if (channel === null) return session
  const { session: reading, reads } = childReads(session)
  for (const { subagentId, read } of reads) emit(ctx, { type: "ReadChildPage", key, channel, sessionId: session.id, subagentId, read })
  return reading
}

function ended(session: ChatSession, subagentId: string): boolean {
  return session.subagents.some((row) => row.id === subagentId && row.state !== "working")
}

/** Whether a report among `events` ended a child of the session. Only the
 * task list says a child ended blocked or what it reported, and the server
 * sends a child's end only once the list says how it ended. */
function endsChild(before: ChatSession, after: ChatSession, events: readonly ChatEvent[]): boolean {
  return events.some((event) => event.type === "subagent" && !ended(before, event.report.subagentId) && ended(after, event.report.subagentId))
}

/** Whether a call among `events` that started a child finished while the
 * child still works: the child moved to the background, which only the task
 * list then tells, wherever the move was asked. */
function releasesChild(after: ChatSession, events: readonly ChatEvent[]): boolean {
  return events.some((event) => {
    if (event.type !== "update" || event.update.sessionUpdate !== "tool_call_update" || event.update.status !== "completed") return false
    const subagentId = after.delegations[event.update.toolCallId]
    return subagentId !== undefined && after.subagents.some((row) => row.id === subagentId && row.state === "working" && !row.background)
  })
}

/** Whether a `spawned` among `events` announced a Vendor child no call is
 * known to have started: only the task list names the call that started it. */
function strandsChild(after: ChatSession, events: readonly ChatEvent[]): boolean {
  const linked = new Set(Object.values(after.delegations))
  return events.some((event) => {
    if (event.type !== "subagent" || event.report.label === undefined || linked.has(event.report.subagentId)) return false
    return cardKind(after.subagents.find((row) => row.id === event.report.subagentId)) === "vendor"
  })
}

/** Reads the session's task list over its open socket, where the server lists tasks. */
function listTasks(ctx: Ctx, sessionId: string) {
  const key = sessionKey(ctx.m, sessionId)
  const channel = openChannel(ctx.m, key)
  if (channel !== null && supports(ctx, sessionId, LIST_FEATURE)) emit(ctx, { type: "ListTasks", key, channel, sessionId })
}

/** Applies what was queued, each session's events in one pass. */
export function flush(ctx: Ctx) {
  const queued = ctx.m.queued
  if (queued === null) return
  ctx.m.queued = null
  const newestFirst = new Map<string, ChatEvent[]>()
  for (let node: EventList = queued; node !== null; node = node.next) {
    const events = newestFirst.get(node.sessionId)
    if (events === undefined) newestFirst.set(node.sessionId, [node.event])
    else events.push(node.event)
  }
  const sessions = { ...ctx.m.sessions }
  const orchestrationRevision = { ...ctx.m.orchestrationRevision }
  const taskTranscriptSaves = { ...ctx.m.taskTranscriptSaves }
  for (const [sessionId, reversed] of newestFirst) {
    const session = sessions[sessionId]
    if (!session) continue
    const events = reversed.reverse()
    const next = readChildren(ctx, placeVendorCards(reduceChildren(reduce(session, events, ctx.now), events, ctx.now, session.readiness === "ready")))
    sessions[sessionId] = next
    if (session.readiness === "ready" && (endsChild(session, next, events) || releasesChild(next, events) || strandsChild(next, events))) listTasks(ctx, sessionId)
    for (const event of events) {
      const saved = transcriptSave(event)
      if (!saved) continue
      const previous = taskTranscriptSaves[sessionId]?.[saved.taskId]
      if (previous?.invocationId === saved.invocationId) {
        if (previous.messages >= saved.messages) continue
      } else {
        orchestrationRevision[sessionId] = (orchestrationRevision[sessionId] ?? 0) + 1
      }
      taskTranscriptSaves[sessionId] = { ...taskTranscriptSaves[sessionId], [saved.taskId]: saved }
    }
    if (events.some(changesTasks)) {
      orchestrationRevision[sessionId] = (orchestrationRevision[sessionId] ?? 0) + 1
    }
  }
  ctx.m.sessions = sessions
  ctx.m.orchestrationRevision = orchestrationRevision
  ctx.m.taskTranscriptSaves = taskTranscriptSaves
}
