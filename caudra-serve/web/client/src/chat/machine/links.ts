import { STALE_GOAL_REVISION } from "@/acp/controls"
import { TOO_BIG_CLOSE } from "@/acp/socket"
import { LINK_DISABLED_CLOSE, linkEnd } from "@/lib/link-end"
import { SELF_NODE } from "@/lib/node"
import type { SocketTarget } from "@/nodes/routing"
import type { Msg } from "@/chat/machine/messages"
import { RETRY_FIRST_MS, RETRY_MAX_MS, type Holding, type LinkModel } from "@/chat/machine/model"
import {
  changeNodeChat,
  connectionOf,
  emit,
  keyOf,
  openChannel,
  parked,
  patchSession,
  sessionKey,
  setConnection,
  shown,
  without,
  type Ctx,
} from "@/chat/machine/ctx"
import { settle } from "@/chat/machine/asks"
import { handOver, letGoHandedOver } from "@/chat/machine/handover"
import { closeRestoration, loadAll } from "@/chat/machine/loads"
import { requeueOutbox } from "@/chat/machine/outbox"
import { failStart, sendStart } from "@/chat/machine/prompts"
import { routable, wantedSockets } from "@/chat/machine/sockets"

export const NOT_CONNECTED = "The chat is not connected, so it cannot let go of the session"
export const TOO_BIG_TO_SHOW =
  "The server had more of this session to send at once than the browser takes, so it stopped loading. Open it again to try once more."

function setLink(ctx: Ctx, key: string, target: SocketTarget, change: Partial<LinkModel>) {
  const link = ctx.m.links[key] ?? { target, channel: null, open: false, superseding: null, retryMs: RETRY_FIRST_MS, retrying: false, heldBy: null, off: null }
  ctx.m.links = { ...ctx.m.links, [key]: { ...link, ...change } }
}

function retryTimer(key: string): string {
  return `retry:${key}`
}

export function openSocket(ctx: Ctx, key: string, target: SocketTarget) {
  const channel = ++ctx.m.nextChannel
  setLink(ctx, key, target, { channel, open: false, superseding: null, retrying: false, off: null, heldBy: holderOf(ctx, target) })
  if (connectionOf(ctx.m, target) === "idle") setConnection(ctx, target, "connecting")
  emit(ctx, { type: "OpenSocket", key, target, channel })
}

/** Opens each open socket anew over the route that just opened, keeping the
 * one it replaces until it opened, so the chat never goes without one. */
function supersede(ctx: Ctx) {
  for (const key in ctx.m.links) {
    const link = ctx.m.links[key]!
    if (!link.open || link.superseding !== null) continue
    const channel = ++ctx.m.nextChannel
    setLink(ctx, key, link.target, { superseding: channel })
    emit(ctx, { type: "OpenSocket", key, target: link.target, channel })
  }
}

/** Lets the socket `channel` superseded go, now that `channel` opened in its
 * place, handing its questions over so the sessions show them until their
 * loads over `channel` show what is still open. */
function takeOver(ctx: Ctx, key: string, link: LinkModel, channel: number) {
  if (link.channel !== null) {
    emit(ctx, { type: "CloseSocket", key, channel: link.channel })
    lost(ctx, key, link.channel, null, true)
  }
  if (link.retrying) emit(ctx, { type: "CancelTimer", id: retryTimer(key) })
  setLink(ctx, key, link.target, { channel, open: false, superseding: null, retrying: false, heldBy: holderOf(ctx, link.target) })
}

/** Opens the socket to `key` now, past any reconnect waiting its turn,
 * unless it is open or opening. */
export function kick(ctx: Ctx, key: string, target: SocketTarget) {
  const link = ctx.m.links[key]
  if (link?.channel != null) return
  if (link?.retrying) emit(ctx, { type: "CancelTimer", id: retryTimer(key) })
  openSocket(ctx, key, target)
}

/** Closes the socket to `key`, which nothing needs now, and waits for no
 * reconnect. */
export function dropLink(ctx: Ctx, key: string) {
  const link = ctx.m.links[key]!
  if (link.channel === null && link.superseding === null && !link.retrying && link.off === null) return
  if (link.channel !== null) {
    emit(ctx, { type: "CloseSocket", key, channel: link.channel })
    lost(ctx, key, link.channel, null)
  }
  if (link.retrying) emit(ctx, { type: "CancelTimer", id: retryTimer(key) })
  setLink(ctx, key, link.target, { channel: null, open: false, superseding: null, retrying: false, off: null })
  if (connectionOf(ctx.m, link.target) !== "idle") setConnection(ctx, link.target, "idle")
}

/** The process on `target`'s node the status names holding its session,
 * with its tenure of it. */
function holderOf(ctx: Ctx, target: SocketTarget): Holding | null {
  const status = target.session === undefined ? undefined : ctx.world.statuses[target.session]
  const heldBy = status?.offline ? undefined : status?.held_by
  return heldBy?.node === target.node ? { instance: heldBy.instance, tenure: heldBy.tenure } : null
}

function retry(ctx: Ctx, key: string) {
  const link = ctx.m.links[key]!
  setLink(ctx, key, link.target, { retrying: true, retryMs: Math.min(link.retryMs * 2, RETRY_MAX_MS), heldBy: holderOf(ctx, link.target) })
  emit(ctx, { type: "StartTimer", id: retryTimer(key), ms: link.retryMs, then: { type: "RetryElapsed", key } })
}

/** A dropped socket costs the page its live view of the node's sessions,
 * not the sessions, which run on there: what was waiting on the socket
 * gives up, and the next socket loads each session again, but for those it
 * was loading when it closed as too big to send. A goal state stays shown,
 * and the owner's next word replaces it, since a restarted owner counts its
 * revisions from the start again. A socket `handedOver` to another keeps its
 * questions shown, as the other loads each session again. */
function lost(ctx: Ctx, key: string, channel: number, code: number | null, handedOver = false) {
  emit(ctx, { type: "AbortDirectories", key })
  requeueOutbox(ctx, channel)
  const onLink = (sessionId: string) => sessionKey(ctx.m, sessionId) === key
  if (code === TOO_BIG_CLOSE) {
    for (const sessionId in ctx.m.held) {
      if (!onLink(sessionId)) continue
      ctx.m.tooBig = { ...ctx.m.tooBig, [sessionId]: true }
      patchSession(ctx, sessionId, { readiness: "failed", failure: TOO_BIG_TO_SHOW, catchingUp: false })
    }
  }
  for (const id in ctx.m.restorations) {
    const restoration = ctx.m.restorations[id]!
    if (restoration.channel === channel) closeRestoration(ctx, restoration)
  }
  for (const request in ctx.m.starts) {
    const start = ctx.m.starts[request]!
    if (start.key !== key || !start.waiting || start.question !== undefined) continue
    emit(ctx, { type: "CancelTimer", id: `start:${request}` })
    ctx.m.starts = { ...ctx.m.starts, [request]: { ...start, waiting: false, attempt: start.attempt + 1 } }
  }
  const lettingGo = new Set<string>()
  for (const [requestId, open] of Object.entries(ctx.m.pendingAsks)) {
    if (!onLink(open.sessionId)) continue
    if (handedOver) handOver(ctx, requestId)
    else if (open.handedOver) lettingGo.add(open.sessionId)
    else settle(ctx, open.ask.requestId, null)
  }
  for (const sessionId of lettingGo) letGoHandedOver(ctx, sessionId, true)
  for (const sessionId in ctx.m.settledAsks) {
    if (onLink(sessionId)) ctx.m.settledAsks = without(ctx.m.settledAsks, sessionId)
  }
  for (const sessionId in ctx.world.sessionControls) {
    const held = ctx.world.sessionControls[sessionId]!.goalState
    if (onLink(sessionId) && held && held.revision !== STALE_GOAL_REVISION) emit(ctx, { type: "StaleGoalState", sessionId })
  }
}

/** The current socket to `key` is `channel`, or the message is stale. */
function current(ctx: Ctx, key: string, channel: number): LinkModel | null {
  const link = ctx.m.links[key]
  return link?.channel === channel ? link : null
}

function socketOpened(ctx: Ctx, msg: Extract<Msg, { type: "SocketOpened" }>) {
  const superseded = ctx.m.links[msg.key]
  if (superseded?.superseding === msg.channel) takeOver(ctx, msg.key, superseded, msg.channel)
  const link = current(ctx, msg.key, msg.channel)
  if (link === null) {
    emit(ctx, { type: "CloseSocket", key: msg.key, channel: msg.channel })
    return
  }
  const { target } = link
  setLink(ctx, msg.key, target, { open: true, retryMs: RETRY_FIRST_MS })
  if (target.node === SELF_NODE) {
    emit(ctx, { type: "SetServerFeatures", features: msg.features })
    if (msg.models) emit(ctx, { type: "SetModels", models: msg.models })
    ctx.m.chatConnection = "open"
    ctx.m.chatError = null
  } else {
    changeNodeChat(ctx, target, { features: msg.features, connection: "open", ended: null, ...(msg.models ? { models: msg.models } : {}) })
  }
  let sessions = ctx.m.sessions
  for (const sessionId in sessions) {
    const session = sessions[sessionId]!
    if (sessionKey(ctx.m, sessionId) === msg.key && !parked(session) && !ctx.m.tooBig[sessionId]) {
      sessions = { ...sessions, [sessionId]: { ...session, readiness: "loading" } }
    }
  }
  ctx.m.sessions = sessions
  loadAll(ctx, msg.key, msg.channel)
  for (const request in ctx.m.starts) {
    const start = ctx.m.starts[request]!
    if (start.key === msg.key && !start.waiting && start.sentOn === null) sendStart(ctx, request)
  }
  for (const lease in ctx.m.leases) {
    const held = ctx.m.leases[lease]!
    if (held.key !== msg.key || held.ready) continue
    ctx.m.leases = { ...ctx.m.leases, [lease]: { ...held, ready: true } }
    emit(ctx, { type: "LeaseReady", lease, channel: msg.channel })
  }
}

/** Waits to connect again while the link is wanted, else lets it rest. */
function reconnectOrRest(ctx: Ctx, key: string, target: SocketTarget) {
  if (wantedSockets(ctx.m, ctx.world).has(key)) {
    setConnection(ctx, target, "reconnecting")
    retry(ctx, key)
  } else {
    setConnection(ctx, target, "idle")
  }
}

/** A socket that failed to supersede another leaves that one to carry on. */
function socketFailed(ctx: Ctx, msg: Extract<Msg, { type: "SocketFailed" }>) {
  const superseded = ctx.m.links[msg.key]
  if (superseded?.superseding === msg.channel) {
    setLink(ctx, msg.key, superseded.target, { superseding: null })
    return
  }
  const link = current(ctx, msg.key, msg.channel)
  if (link === null) return
  setLink(ctx, msg.key, link.target, { channel: null, open: false })
  const failure = shown(ctx, msg.error)
  if (link.target.node === SELF_NODE) ctx.m.chatError = failure
  for (const request in ctx.m.starts) {
    const start = ctx.m.starts[request]!
    if (start.key === msg.key && !start.waiting && start.sentOn === null) failStart(ctx, request, failure)
  }
  for (const lease in ctx.m.leases) {
    if (ctx.m.leases[lease]!.key === msg.key) emit(ctx, { type: "LeaseFailed", lease, error: msg.error })
  }
  disconnected(ctx, msg.key, link.target, msg.code)
  followHolder(ctx, msg.key)
}

function socketClosed(ctx: Ctx, msg: Extract<Msg, { type: "SocketClosed" }>) {
  const link = current(ctx, msg.key, msg.channel)
  if (link === null) return
  setLink(ctx, msg.key, link.target, { channel: null, open: false, heldBy: holderOf(ctx, link.target) })
  lost(ctx, msg.key, msg.channel, msg.code)
  disconnected(ctx, msg.key, link.target, msg.code)
}

function disconnected(ctx: Ctx, key: string, target: SocketTarget, code?: number) {
  const end = code === undefined ? null : linkEnd(code)
  if (target.node !== SELF_NODE && end !== null) {
    changeNodeChat(ctx, target, { connection: "idle", ended: end })
    return
  }
  if (target.node !== SELF_NODE && code === LINK_DISABLED_CLOSE) {
    setLink(ctx, key, target, { off: { listing: ctx.world.nodeListing } })
    setConnection(ctx, target, "idle")
    return
  }
  reconnectOrRest(ctx, key, target)
}

function retryElapsed(ctx: Ctx, key: string) {
  const link = ctx.m.links[key]
  if (!link?.retrying) return
  setLink(ctx, key, link.target, { retrying: false })
  if (ctx.world.connection === "signed-out") {
    retry(ctx, key)
  } else if (wantedSockets(ctx.m, ctx.world).has(key)) {
    openSocket(ctx, key, link.target)
  } else {
    setConnection(ctx, link.target, "idle")
  }
}

function tookLease(ctx: Ctx, lease: string, target: SocketTarget) {
  if (!routable(ctx.m, ctx.world, target, true)) {
    emit(ctx, { type: "LeaseFailed", lease, error: { message: NOT_CONNECTED } })
    return
  }
  const key = keyOf(target)
  const channel = openChannel(ctx.m, key)
  ctx.m.leases = { ...ctx.m.leases, [lease]: { key, target, ready: channel !== null } }
  if (channel !== null) emit(ctx, { type: "LeaseReady", lease, channel })
  else kick(ctx, key, target)
}

/** Connects at once each waiting socket whose session another process took
 * over, or another TUI behind the same node under a new tenure: the node
 * closed it for the move, and now has the new holder. */
export function followHolders(ctx: Ctx) {
  for (const key in ctx.m.links) followHolder(ctx, key)
}

export function followHolder(ctx: Ctx, key: string) {
  const { target, heldBy, retrying } = ctx.m.links[key]!
  const holder = holderOf(ctx, target)
  if (!holder || (holder.instance === heldBy?.instance && holder.tenure === heldBy.tenure)) return
  if (retrying) return kick(ctx, key, target)
  const session = target.session && ctx.m.sessions[target.session]
  if (!session || session.node !== target.node || !ctx.world.statusLive || !routable(ctx.m, ctx.world, target, true)) return
  const ended = ctx.m.nodeChats[key]?.ended
  if (ended === "refused" && (session.readiness === "loading" || session.readiness === "ready")) {
    reconnectNode(ctx, target)
  } else if (!ended && (session.readiness === "held" || (session.readiness === "failed" && ctx.m.latest[session.id]?.inUse))) {
    dropLink(ctx, key)
    patchSession(ctx, session.id, { readiness: "loading", blockedBy: null, failure: null })
    kick(ctx, key, target)
  }
}

/** Connects again to a linked node whose link ended for good. */
export function reconnectNode(ctx: Ctx, target: SocketTarget) {
  if (target.node === SELF_NODE || ctx.m.nodeChats[keyOf(target)]?.ended == null) return
  changeNodeChat(ctx, target, { ended: null })
  kick(ctx, keyOf(target), target)
}

export function handleLink(ctx: Ctx, msg: Msg): boolean {
  switch (msg.type) {
    case "SocketOpened":
      socketOpened(ctx, msg)
      return true
    case "SocketFailed":
      socketFailed(ctx, msg)
      return true
    case "SocketClosed":
      socketClosed(ctx, msg)
      return true
    case "RetryElapsed":
      retryElapsed(ctx, msg.key)
      return true
    case "RouteOpened":
      supersede(ctx)
      return true
    case "TookLease":
      tookLease(ctx, msg.lease, msg.target)
      return true
    case "ReleasedLease":
      ctx.m.leases = without(ctx.m.leases, msg.lease)
      return true
    case "ClickedReconnectNode":
      reconnectNode(ctx, msg.target)
      return true
    default:
      return false
  }
}
