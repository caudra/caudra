import { SELF_NODE, type NodeId } from "@/lib/node"
import { sessionTarget, type SocketTarget } from "@/nodes/routing"
import type { ChatModel, LinkModel, World } from "@/chat/machine/model"
import { changeNodeChat, endedFor, keyOf, type Ctx } from "@/chat/machine/ctx"
import { dropLink, openSocket } from "@/chat/machine/links"

/** How many sessions shown last keep their linked sockets open once hidden. */
export const KEPT_WARM = 3

/** Puts `sessionId` first among the sessions shown last. */
export function warmed(warm: readonly string[], sessionId: string): readonly string[] {
  return [sessionId, ...warm.filter((id) => id !== sessionId)].slice(0, KEPT_WARM)
}

/** Whether the page may hold a socket to `target`: the server's own always;
 * a linked node's while the hub lists it linked, unless it ended the link
 * for good. A request someone made asks past an ended link. */
export function routable(m: ChatModel, world: World, target: SocketTarget, pastEnded = false): boolean {
  if (target.node === SELF_NODE) return true
  if (!pastEnded && endedFor(m, target)) return false
  const listing = world.nodeListing
  if (listing?.kind !== "listed") return true
  const node = listing.nodes.find((candidate) => candidate.id === target.node)
  return node !== undefined && node.revoked_at === null && node.online
}

/** Whether `node` holds no sessions for the server until it applies its spaces. */
function blocked({ nodeListing }: World, node: NodeId): boolean {
  return nodeListing?.kind === "listed" && nodeListing.nodes.some(({ id, spaces }) => id === node && spaces != null && spaces.blocked !== null)
}

/** Whether `sessionId` has work the page waits on: a running turn, a
 * question for the person, or a prompt sent, held or queued, as the page
 * saw it or the hub's status says, for a turn another client started. */
function hasWorkOut(m: ChatModel, world: World, sessionId: string): boolean {
  const session = m.sessions[sessionId]!
  const live = world.statuses[sessionId]?.state
  return (
    live === "working" ||
    typeof live === "object" ||
    session.turn !== null ||
    session.asks.length > 0 ||
    (world.sessionControls[sessionId]?.queue?.items.length ?? 0) > 0 ||
    m.outbox.some((held) => held.sessionId === sessionId) ||
    Object.values(m.outgoing).some((sent) => sent.sessionId === sessionId)
  )
}

/** Whether a linked session needs its own socket: while it loads, and once
 * ready while a chat shows it, it was shown lately, or it has work out. One that failed, is held
 * elsewhere, or was closed opens its socket again only once it is opened
 * again. */
function needsOwnSocket(m: ChatModel, world: World, sessionId: string): boolean {
  const { readiness } = m.sessions[sessionId]!
  if (readiness === "loading") return true
  if (readiness !== "ready") return false
  return sessionId === m.activeSessionId || world.shown.includes(sessionId) || m.warm.includes(sessionId) || hasWorkOut(m, world, sessionId)
}

/** The sockets the page needs now, by key: the server's own while signed
 * in, once opened until signed out, or while showing a session; each linked
 * session's own that it needs, a new one only on a machine that holds
 * sessions; and each request's. */
export function wantedSockets(m: ChatModel, world: World): Map<string, SocketTarget> {
  const wanted = new Map<string, SocketTarget>()
  const keepsOwn = world.connection === "online" || (m.links[SELF_NODE] !== undefined && world.connection !== "signed-out")
  if (keepsOwn) wanted.set(SELF_NODE, { node: SELF_NODE })
  for (const sessionId in m.sessions) {
    const target = sessionTarget(m, sessionId)
    if (target.node !== SELF_NODE && !needsOwnSocket(m, world, sessionId)) continue
    const key = keyOf(target)
    if (m.links[key]?.channel == null && blocked(world, target.node)) continue
    if (routable(m, world, target)) wanted.set(key, target)
  }
  for (const id in m.leases) {
    const { key, target } = m.leases[id]!
    if (routable(m, world, target, true)) wanted.set(key, target)
  }
  for (const id in m.starts) {
    const { key, target } = m.starts[id]!
    if (routable(m, world, target, true)) wanted.set(key, target)
  }
  return wanted
}

/** The node turned its link off, and the hub has listed nothing since. */
function waitsForListing(link: LinkModel, world: World): boolean {
  return link.off !== null && link.off.listing === world.nodeListing
}

/** Takes back the refusal of each machine that does not apply the server's
 * spaces, as it is not for good: the machine holds sessions again once it does. */
function excuseBlocked(ctx: Ctx) {
  for (const key in ctx.m.links) {
    const { target } = ctx.m.links[key]!
    if (ctx.m.nodeChats[key]?.ended === "refused" && blocked(ctx.world, target.node)) changeNodeChat(ctx, target, { ended: null })
  }
}

/** Opens each wanted socket that is neither open, opening, waiting to
 * reconnect, nor waiting for the hub to list anew, and closes each socket
 * no longer wanted. */
export function reconcileSockets(ctx: Ctx) {
  excuseBlocked(ctx)
  const wanted = wantedSockets(ctx.m, ctx.world)
  for (const [key, target] of wanted) {
    const link = ctx.m.links[key]
    if (link === undefined || (link.channel === null && !link.retrying && !waitsForListing(link, ctx.world))) openSocket(ctx, key, target)
  }
  for (const key in ctx.m.links) {
    if (!wanted.has(key)) dropLink(ctx, key)
  }
}
