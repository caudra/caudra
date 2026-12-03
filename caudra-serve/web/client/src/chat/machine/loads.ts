import { interrupted, interruptionOpen, modeInForce, omittedCount, workingDirectory } from "@/acp/meta"
import type { ChatPlacement } from "@/center/model"
import { rewoundSession } from "@/composer/rewind"
import { emptySession } from "@/chat/reducer"
import type { ChatEvent, ChatSession, Holder } from "@/chat/types"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { selectTarget, sessionTarget, type InstanceTarget } from "@/nodes/routing"
import type { Failure, ListedEntry, Msg, OpenTarget } from "@/chat/machine/messages"
import type { Restoration } from "@/chat/machine/model"
import {
  changeNodeChat,
  deliverSession,
  emit,
  endedFor,
  enqueue,
  eventArray,
  flush,
  keyOf,
  openChannel,
  patchSession,
  relocated,
  sessionKey,
  supports,
  without,
  type Ctx,
} from "@/chat/machine/ctx"
import { letGoHandedOver } from "@/chat/machine/handover"
import { kick, NOT_CONNECTED, reconnectNode } from "@/chat/machine/links"
import { dropOutbox } from "@/chat/machine/outbox"
import { routable } from "@/chat/machine/sockets"
import { LIST_FEATURE } from "@/orchestration/model"

/** How many pages of the server's session list a load looks through for
 * the session its address names. */
export const MAX_LIST_PAGES = 50
/** How many sessions the page asks the server where they work at once,
 * leaving the browser room for the page's other requests. */
export const DIRECTORY_ASKS_AT_ONCE = 4
/** The server's answer to a request it cannot take yet, which changed
 * nothing: it still sends this connection the replay of an earlier load, or
 * it is busy starting other sessions. */
export const TRY_AGAIN = -32003
/** How long a refused request first waits before it is sent again, doubling
 * each time, and how many times it is sent in all. */
export const TRY_AGAIN_FIRST_MS = 250
export const TRY_AGAIN_ATTEMPTS = 6
/** The server's answer to a load of a session another process holds open. */
export const SESSION_IN_USE = -32001

/** A load's failure, naming where the session runs. */
export function openFailure(cwd: string, error: string): string {
  return `Could not open the session in ${cwd}: ${error}`
}

export function tryAgainDelay(attempt: number): number {
  return TRY_AGAIN_FIRST_MS * 2 ** (attempt - 1)
}

function backoffTimer(restoration: number): string {
  return `backoff:${restoration}`
}

function isLatest(ctx: Ctx, restoration: Restoration): boolean {
  return ctx.m.latest[restoration.sessionId]?.id === restoration.id
}

/** Whether `restoration` is the session's latest load, on the open socket
 * of the instance the session shows on. */
function isCurrent(ctx: Ctx, restoration: Restoration): boolean {
  return (
    isLatest(ctx, restoration) &&
    openChannel(ctx.m, restoration.key) === restoration.channel &&
    sessionKey(ctx.m, restoration.sessionId) === restoration.key
  )
}

function setRestoration(ctx: Ctx, restoration: Restoration) {
  ctx.m.restorations = { ...ctx.m.restorations, [restoration.id]: restoration }
}

/** Ends a restoration and, when it held its reconnect's turn, starts the
 * next one's replay. */
function finish(ctx: Ctx, restoration: Restoration) {
  ctx.m.restorations = without(ctx.m.restorations, restoration.id)
  if (restoration.batch === null) return
  const queue = ctx.m.batches[restoration.batch]
  const position = queue?.indexOf(restoration.id) ?? -1
  if (position < 0) return
  const rest = queue!.filter((id) => id !== restoration.id)
  ctx.m.batches = rest.length === 0 ? without(ctx.m.batches, restoration.batch) : { ...ctx.m.batches, [restoration.batch]: rest }
  if (position === 0 && rest.length > 0) replay(ctx, ctx.m.restorations[rest[0]!]!)
}

/** Takes what arrived for the session while `restoration` loaded it. */
function takeHeld(ctx: Ctx, restoration: Restoration): ChatEvent[] {
  const held = ctx.m.held[restoration.sessionId]
  if (held?.restoration !== restoration.id) return []
  ctx.m.held = without(ctx.m.held, restoration.sessionId)
  return eventArray(held.events)
}

/** Delivers again the questions that arrived meanwhile, for a load that showed nothing. */
function redeliverAsks(ctx: Ctx, sessionId: string, events: ChatEvent[]) {
  for (const event of events) {
    if (event.type === "ask" || event.type === "ask-settled") deliverSession(ctx, sessionId, event)
  }
}

/** Loads a session again rather than replaying what the page missed: the
 * load replays the transcript, then the running turn. A session the address
 * named loads where the server lists it, under the name the server lists.
 * `ask` says the page's cwd may predate a removal that moved the session, so
 * the load asks the server where it works now. A load in `batch` replays only
 * once the loads of its batch before it have replayed theirs. */
export function startLoad(ctx: Ctx, sessionId: string, ask: boolean, batch: number | null = null) {
  const session = ctx.m.sessions[sessionId]
  const key = session === undefined ? null : sessionKey(ctx.m, sessionId)
  const channel = key === null ? null : openChannel(ctx.m, key)
  if (session === undefined || key === null || channel === null) return
  const restoration: Restoration = {
    id: ++ctx.m.nextId,
    sessionId,
    key,
    channel,
    batch,
    ask,
    stage: "loading",
    cwd: session.cwd,
    title: session.title,
    placed: null,
    pages: 0,
    attempt: 1,
    refusal: null,
  }
  ctx.m.latest = { ...ctx.m.latest, [sessionId]: { id: restoration.id, channel } }
  patchSession(ctx, sessionId, { readiness: "loading", failure: null, blockedBy: null })
  if (session.cwd === null) {
    setRestoration(ctx, { ...restoration, stage: "locating" })
    emit(ctx, { type: "ListPage", key, channel, restoration: restoration.id })
  } else if (ask) {
    askDirectory(ctx, restoration)
  } else {
    setRestoration(ctx, restoration)
    place(ctx, restoration, null, null)
  }
}

/** Loads every session of the instance at `key` that `channel` has not
 * restored yet: one the user opened meanwhile already has its turn and
 * questions, which the server does not send a connection twice. One the
 * server closed stays closed until the user opens it again. */
export function loadAll(ctx: Ctx, key: string, channel: number) {
  const batch = ++ctx.m.nextId
  for (const sessionId in ctx.m.sessions) {
    if (
      sessionKey(ctx.m, sessionId) === key &&
      ctx.m.sessions[sessionId]!.readiness !== "closed" &&
      !ctx.m.tooBig[sessionId] &&
      ctx.m.latest[sessionId]?.channel !== channel
    ) {
      startLoad(ctx, sessionId, true, batch)
    }
  }
}

function askDirectory(ctx: Ctx, restoration: Restoration) {
  setRestoration(ctx, { ...restoration, stage: "asking" })
  const { running, waiting } = ctx.m.directoryAsks
  if (running < DIRECTORY_ASKS_AT_ONCE) {
    ctx.m.directoryAsks = { running: running + 1, waiting }
    emit(ctx, { type: "AskDirectory", target: ctx.m.links[restoration.key]!.target, sessionId: restoration.sessionId, restoration: restoration.id })
  } else {
    ctx.m.directoryAsks = { running, waiting: [...waiting, restoration.id] }
  }
}

/** Frees the slot an answered ask held, and gives it to the next ask that
 * still matters. */
function directoryAnswered(ctx: Ctx) {
  let { running, waiting } = ctx.m.directoryAsks
  running--
  while (running < DIRECTORY_ASKS_AT_ONCE && waiting.length > 0) {
    const next = ctx.m.restorations[waiting[0]!]
    waiting = waiting.slice(1)
    if (next === undefined) continue
    if (!isCurrent(ctx, next)) {
      finish(ctx, next)
      continue
    }
    running++
    emit(ctx, { type: "AskDirectory", target: ctx.m.links[next.key]!.target, sessionId: next.sessionId, restoration: next.id })
  }
  ctx.m.directoryAsks = { running, waiting }
}

/** Places the session where the server said, or where the page has it. */
function place(ctx: Ctx, restoration: Restoration, asked: string | null, listed: ListedEntry | null) {
  if (!isCurrent(ctx, restoration)) {
    finish(ctx, restoration)
    return
  }
  const cwd = asked ?? restoration.cwd ?? listed?.cwd ?? null
  if (cwd === null) {
    patchSession(ctx, restoration.sessionId, { missing: true, readiness: "failed" })
    finish(ctx, restoration)
    return
  }
  const session = ctx.m.sessions[restoration.sessionId]!
  patchSession(ctx, restoration.sessionId, { cwd, missing: false, title: listed?.title ?? restoration.title })
  emit(ctx, { type: "RefreshProjects", cwd, node: session.node })
  const placed = { ...restoration, placed: cwd }
  if (placed.batch === null) {
    replay(ctx, placed)
    return
  }
  const queue = [...(ctx.m.batches[placed.batch] ?? []), placed.id]
  ctx.m.batches = { ...ctx.m.batches, [placed.batch]: queue }
  setRestoration(ctx, { ...placed, stage: "queued" })
  if (queue.length === 1) replay(ctx, placed)
}

/** Sends the load, holding what arrives for the session meanwhile. */
function replay(ctx: Ctx, restoration: Restoration) {
  if (!isCurrent(ctx, restoration)) {
    finish(ctx, restoration)
    return
  }
  const { sessionId } = restoration
  const earlier = ctx.m.held[sessionId]
  let events = null
  let count = 0
  if (earlier !== undefined) {
    for (const event of eventArray(earlier.events)) {
      if (event.type !== "ask" && event.type !== "ask-settled") continue
      events = { sessionId, event, next: events }
      count++
    }
  }
  ctx.m.held = { ...ctx.m.held, [sessionId]: { restoration: restoration.id, events, count } }
  setRestoration(ctx, { ...restoration, stage: "loading" })
  emit(ctx, { type: "Load", key: restoration.key, channel: restoration.channel, restoration: restoration.id, sessionId, cwd: restoration.placed! })
}

function loadAnswered(ctx: Ctx, restoration: Restoration, { configOptions, meta, modesMeta }: Extract<Msg, { type: "LoadAnswered" }>) {
  const { sessionId } = restoration
  emit(ctx, { type: "ReceiveSessionMeta", sessionId, meta })
  const working = workingDirectory(meta)
  if (working !== null) relocated(ctx, sessionId, working)
  emit(ctx, { type: "RefreshQueue", sessionId })
  if (supports(ctx, sessionId, LIST_FEATURE)) emit(ctx, { type: "ListTasks", key: restoration.key, channel: restoration.channel, sessionId })
  const held = takeHeld(ctx, restoration)
  if (isCurrent(ctx, restoration)) {
    letGoHandedOver(ctx, sessionId, false)
    enqueue(ctx, sessionId, { type: "reset" })
    enqueue(ctx, sessionId, { type: "interruption", told: interrupted(meta), open: interruptionOpen(meta) })
    for (const event of held) enqueue(ctx, sessionId, event)
    enqueue(ctx, sessionId, { type: "config", configOptions, omitted: omittedCount(meta) })
    enqueue(ctx, sessionId, { type: "mode-in-force", mode: modeInForce(modesMeta) })
    enqueue(ctx, sessionId, { type: "ready" })
    flush(ctx)
    patchSession(ctx, sessionId, { catchingUp: false })
  } else {
    redeliverAsks(ctx, sessionId, held)
  }
  finish(ctx, restoration)
}

function fail(ctx: Ctx, restoration: Restoration, error: Failure) {
  if (isLatest(ctx, restoration)) {
    patchSession(ctx, restoration.sessionId, { catchingUp: false })
    if (openChannel(ctx.m, restoration.key) === restoration.channel) {
      const failure = restoration.placed === null ? error.message : openFailure(restoration.placed, error.message)
      patchSession(ctx, restoration.sessionId, { readiness: "failed", failure })
      letGoHandedOver(ctx, restoration.sessionId, true)
    }
  }
  finish(ctx, restoration)
}

/** Follows a linked owner the status names, for a session the page shows on
 * the server's own node; else the refusal stands. */
function followOwner(ctx: Ctx, restoration: Restoration, error: Failure) {
  const owner = ctx.world.statuses[restoration.sessionId]!.held_by!
  const session = ctx.m.sessions[restoration.sessionId]
  if (session?.node !== SELF_NODE) {
    fail(ctx, restoration, error)
    return
  }
  finish(ctx, restoration)
  openSession(ctx, { id: session.id, cwd: restoration.placed, title: session.title, node: owner.node, instance: owner.instance }, shownPlacement(ctx, session.id))
}

function loadFailed(ctx: Ctx, restoration: Restoration, error: Failure) {
  redeliverAsks(ctx, restoration.sessionId, takeHeld(ctx, restoration))
  if (error.code === SESSION_IN_USE) {
    if (!isCurrent(ctx, restoration)) finish(ctx, restoration)
    else if (ctx.world.statuses[restoration.sessionId]?.held_by) followOwner(ctx, restoration, error)
    else {
      setRestoration(ctx, { ...restoration, stage: "holder", refusal: error })
      emit(ctx, { type: "FetchHolder", target: ctx.m.links[restoration.key]!.target, restoration: restoration.id, sessionId: restoration.sessionId })
    }
    return
  }
  if (error.code === TRY_AGAIN && restoration.attempt < TRY_AGAIN_ATTEMPTS) {
    if (!isCurrent(ctx, restoration)) {
      finish(ctx, restoration)
      return
    }
    patchSession(ctx, restoration.sessionId, { catchingUp: true })
    setRestoration(ctx, { ...restoration, stage: "backoff" })
    emit(ctx, {
      type: "StartTimer",
      id: backoffTimer(restoration.id),
      ms: tryAgainDelay(restoration.attempt),
      then: { type: "BackoffElapsed", restoration: restoration.id },
    })
    return
  }
  fail(ctx, restoration, error)
}

function holderFound(ctx: Ctx, restoration: Restoration, found: Extract<Msg, { type: "HolderFound" }>["holder"]) {
  if (!isCurrent(ctx, restoration)) {
    finish(ctx, restoration)
    return
  }
  const status = ctx.world.statuses[restoration.sessionId]
  if (status?.held_by) {
    followOwner(ctx, restoration, restoration.refusal!)
    return
  }
  const blockedBy: Holder = {
    pid: found?.pid ?? null,
    kind: found?.takeOver || status?.holder === "terminal" ? "tui" : "process",
    takeOver: found?.takeOver ?? false,
  }
  patchSession(ctx, restoration.sessionId, { readiness: "held", blockedBy, interrupted: null, catchingUp: false })
  finish(ctx, restoration)
}

function backoffElapsed(ctx: Ctx, restoration: Restoration) {
  if (!isCurrent(ctx, restoration)) {
    if (isLatest(ctx, restoration)) patchSession(ctx, restoration.sessionId, { catchingUp: false })
    finish(ctx, restoration)
    return
  }
  replay(ctx, { ...restoration, attempt: restoration.attempt + 1 })
}

/** Ends a restoration whose socket closed: what it waited on changes nothing now. */
export function closeRestoration(ctx: Ctx, restoration: Restoration) {
  if (restoration.stage === "backoff") emit(ctx, { type: "CancelTimer", id: backoffTimer(restoration.id) })
  if (isLatest(ctx, restoration)) patchSession(ctx, restoration.sessionId, { catchingUp: false })
  redeliverAsks(ctx, restoration.sessionId, takeHeld(ctx, restoration))
  ctx.m.restorations = without(ctx.m.restorations, restoration.id)
  if (restoration.batch !== null) ctx.m.batches = without(ctx.m.batches, restoration.batch)
}

/** Loads a session on its instance's open socket, or opens one, which loads it. */
export function restore(ctx: Ctx, target: InstanceTarget, sessionId: string, ask = false) {
  const key = keyOf(target)
  if (openChannel(ctx.m, key) !== null) startLoad(ctx, sessionId, ask)
  else if (routable(ctx.m, ctx.world, target)) kick(ctx, key, target)
}

/** Loads a session the server lists unless it is loaded already, and
 * shows it as `placement` says, or leaves the shown one when null; one that
 * failed or was held elsewhere is loaded again. */
export function openSession(ctx: Ctx, listed: OpenTarget, placement: ChatPlacement | null) {
  const shown = ctx.m.sessions[listed.id]
  const owner = ctx.world.statuses[listed.id]?.held_by
  const node = owner?.node ?? listed.node ?? shown?.node ?? SELF_NODE
  if (placement !== null) {
    ctx.m.activeSessionId = listed.id
    ctx.m.chatError = null
    emit(ctx, { type: "ShowSession", sessionId: listed.id, placement })
  }
  let target: InstanceTarget
  try {
    target = selectTarget(ctx.world, node, {
      instance: owner?.instance ?? listed.instance ?? shown?.instance,
      cwd: listed.cwd ?? undefined,
      savedSession: true,
    })
  } catch (error) {
    const session = shown ?? emptySession(listed.id, listed.cwd, node)
    const failure = error instanceof Error ? error.message : String(error)
    ctx.m.sessions = { ...ctx.m.sessions, [listed.id]: { ...session, readiness: "failed", failure } }
    return
  }
  const sameHost = shown?.node === target.node && shown.instance === target.instance
  if (sameHost && (shown.readiness === "loading" || shown.readiness === "ready")) {
    reconnectNode(ctx, { node, instance: target.instance })
    return
  }
  if (endedFor(ctx.m, target)) changeNodeChat(ctx, target, { ended: null })
  if (sameHost && shown.readiness === "closed") {
    reopenSession(ctx, listed.id)
    return
  }
  ctx.m.tooBig = without(ctx.m.tooBig, listed.id)
  const session = shown ?? { ...emptySession(listed.id, listed.cwd, node), title: listed.title }
  ctx.m.sessions = { ...ctx.m.sessions, [listed.id]: { ...session, ...target, instance: target.instance, cwd: listed.cwd, missing: false } }
  restore(ctx, target, listed.id, shown !== undefined)
}

/** Loads a session the server closed for a worktree removal from where the
 * server says it works now, which it answers once the removal has moved it.
 * The session stays closed meanwhile, so no reconnect loads it from where it
 * was. */
function reopenSession(ctx: Ctx, sessionId: string) {
  if (ctx.m.reopening[sessionId]) return
  ctx.m.reopening = { ...ctx.m.reopening, [sessionId]: true }
  emit(ctx, { type: "AskWhereReopened", target: sessionTarget(ctx.m, sessionId), sessionId })
}

function reopenPlaced(ctx: Ctx, sessionId: string, cwd: string | null) {
  ctx.m.reopening = without(ctx.m.reopening, sessionId)
  const session = ctx.m.sessions[sessionId]
  if (session?.readiness !== "closed") return
  patchSession(ctx, sessionId, { cwd: cwd ?? session.cwd, missing: false, readiness: "loading" })
  emit(ctx, { type: "RefreshSessions" })
  emit(ctx, { type: "RefreshProjects" })
  restore(ctx, sessionTarget(ctx.m, sessionId), sessionId)
}

/** Stops showing a session the page let go of, its chat tab too. */
function removeSession(ctx: Ctx, sessionId: string) {
  emit(ctx, { type: "CloseChat", sessionId })
  ctx.m.latest = without(ctx.m.latest, sessionId)
  ctx.m.tooBig = without(ctx.m.tooBig, sessionId)
  ctx.m.settledAsks = without(ctx.m.settledAsks, sessionId)
  ctx.m.sessions = without(ctx.m.sessions, sessionId)
  ctx.m.sideViews = without(ctx.m.sideViews, sessionId)
  ctx.m.askDrafts = without(ctx.m.askDrafts, sessionId)
  dropOutbox(ctx, sessionId)
  if (ctx.m.activeSessionId === sessionId) ctx.m.activeSessionId = null
}

/** Closes a shown session and stops showing it, done once the server said so. */
function releaseSession(ctx: Ctx, request: string, sessionId: string) {
  const session = ctx.m.sessions[sessionId]
  if (session?.readiness === "ready") {
    const key = sessionKey(ctx.m, sessionId)
    const channel = openChannel(ctx.m, key)
    if (channel === null) emit(ctx, { type: "Done", request, error: NOT_CONNECTED })
    else emit(ctx, { type: "CloseSession", key, channel, request, sessionId })
    return
  }
  if (session !== undefined) removeSession(ctx, sessionId)
  emit(ctx, { type: "Done", request })
}

/** Reloads a session the server says changed under the page, when its
 * socket is open. */
function reload(ctx: Ctx, key: string, sessionId: string) {
  if (openChannel(ctx.m, key) !== null && ctx.m.sessions[sessionId]) startLoad(ctx, sessionId, false)
}

/** Following an owner keeps the address on the session the page shows,
 * and loads any other in the background. */
export function shownPlacement(ctx: Ctx, sessionId: string): ChatPlacement | null {
  return ctx.m.activeSessionId === sessionId ? "route" : null
}

/** The address names `sessionId` now, on `node` where it says: its chat
 * shows, in the focused chat unless a tab shows it already. */
function resumed(ctx: Ctx, sessionId: string | null, node: NodeId | undefined) {
  if (sessionId !== null && ctx.m.sessions[sessionId] === undefined) {
    openSession(ctx, { id: sessionId, cwd: null, title: null, node: ctx.world.statuses[sessionId]?.node ?? node }, "follow")
    return
  }
  if (ctx.m.activeSessionId === sessionId) return
  ctx.m.activeSessionId = sessionId
  if (sessionId !== null) emit(ctx, { type: "ShowSession", sessionId, placement: "follow" })
}

/** Where the status says `sessionId` is served now: by the process that
 * holds it, else by the server itself once no process of its machine does. */
function servedAt(ctx: Ctx, sessionId: string): InstanceTarget | null {
  const status = ctx.world.statuses[sessionId]
  if (status === undefined || status.offline) return null
  if (status.held_by) return { node: status.held_by.node, instance: status.held_by.instance }
  return status.node === SELF_NODE ? { node: SELF_NODE } : null
}

/** Loads `sessionId` where the status says it is served, when the page
 * shows it elsewhere, as on an instance that quit or restarted under
 * another id. Says whether it did. */
export function followServer(ctx: Ctx, sessionId: string): boolean {
  const session = ctx.m.sessions[sessionId]
  const at = servedAt(ctx, sessionId)
  if (session === undefined || at === null || session.readiness === "closed") return false
  if (session.node === at.node && session.instance === at.instance) return false
  openSession(ctx, { id: session.id, cwd: session.cwd, title: session.title, ...at }, shownPlacement(ctx, session.id))
  return true
}

/** Shows a session as the app saved it, then loads it where it is served
 * now, which replaces what it shows. */
function openSaved(ctx: Ctx, saved: ChatSession) {
  if (ctx.m.sessions[saved.id] !== undefined) return
  ctx.m.sessions = { ...ctx.m.sessions, [saved.id]: { ...saved, readiness: "loading" } }
  if (!followServer(ctx, saved.id)) restore(ctx, sessionTarget(ctx.m, saved.id), saved.id, true)
}

export function handleLoad(ctx: Ctx, msg: Msg): boolean {
  const restoration = "restoration" in msg ? ctx.m.restorations[msg.restoration] : undefined
  switch (msg.type) {
    case "OpenedSession":
      openSession(ctx, msg.listed, msg.placement)
      return true
    case "OpenedInBackground":
      if (ctx.m.sessions[msg.listed.id] === undefined) openSession(ctx, msg.listed, null)
      return true
    case "Resumed":
      resumed(ctx, msg.sessionId, msg.node)
      return true
    case "OpenedSaved":
      openSaved(ctx, msg.session)
      return true
    case "ClickedReopen": {
      const session = ctx.m.sessions[msg.sessionId]
      if (session?.readiness === "closed") reopenSession(ctx, session.id)
      return true
    }
    case "PickedDirectory": {
      const session = ctx.m.sessions[msg.sessionId]
      if (session === undefined || session.cwd !== null) return true
      patchSession(ctx, session.id, { cwd: msg.cwd, missing: false })
      restore(ctx, sessionTarget(ctx.m, session.id), session.id)
      return true
    }
    case "ReleasedSession":
      releaseSession(ctx, msg.request, msg.sessionId)
      return true
    case "CloseAnswered":
      removeSession(ctx, msg.sessionId)
      emit(ctx, { type: "Done", request: msg.request })
      return true
    case "DeletedSession":
      removeSession(ctx, msg.sessionId)
      return true
    case "CloseFailed":
      emit(ctx, { type: "Done", request: msg.request, error: msg.error })
      return true
    case "ReopenPlaced":
      reopenPlaced(ctx, msg.sessionId, msg.cwd)
      return true
    case "ReopenFailed":
      ctx.m.reopening = without(ctx.m.reopening, msg.sessionId)
      patchSession(ctx, msg.sessionId, { failure: msg.error.message })
      return true
    case "BoundaryCrossed":
      emit(ctx, { type: "SeeRun", sessionId: msg.sessionId, runId: msg.runId })
      if (msg.cwd !== undefined) relocated(ctx, msg.sessionId, msg.cwd)
      reload(ctx, msg.key, msg.sessionId)
      return true
    case "Rewound": {
      flush(ctx)
      const session = ctx.m.sessions[msg.sessionId]
      if (!session) return true
      const next = rewoundSession(session, msg.messageId)
      if (next) ctx.m.sessions = { ...ctx.m.sessions, [msg.sessionId]: next }
      else reload(ctx, msg.key, msg.sessionId)
      return true
    }
    case "Listed": {
      if (!restoration) return true
      const found = msg.sessions.find((info) => info.sessionId === restoration.sessionId)
      const pages = restoration.pages + 1
      if (found) place(ctx, restoration, null, found)
      else if (msg.nextCursor === null || pages >= MAX_LIST_PAGES) place(ctx, restoration, null, null)
      else {
        setRestoration(ctx, { ...restoration, pages })
        emit(ctx, { type: "ListPage", key: restoration.key, channel: restoration.channel, restoration: restoration.id, cursor: msg.nextCursor })
      }
      return true
    }
    case "ListFailed":
      if (restoration) fail(ctx, restoration, msg.error)
      return true
    case "DirectoryAnswered":
      directoryAnswered(ctx)
      if (restoration) place(ctx, restoration, msg.cwd, null)
      return true
    case "DirectoryFailed":
      directoryAnswered(ctx)
      if (restoration) fail(ctx, restoration, msg.error)
      return true
    case "LoadAnswered":
      if (restoration) loadAnswered(ctx, restoration, msg)
      return true
    case "LoadFailed":
      if (restoration) loadFailed(ctx, restoration, msg.error)
      return true
    case "HolderFound":
      if (restoration) holderFound(ctx, restoration, msg.holder)
      return true
    case "BackoffElapsed":
      if (restoration) backoffElapsed(ctx, restoration)
      return true
    default:
      return false
  }
}
