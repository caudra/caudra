import { SELF_NODE } from "@/lib/node"
import { sessionTarget, type InstanceTarget } from "@/nodes/routing"
import type { ChatModel, LinkModel, World } from "@/chat/machine/model"
import { endedFor, keyOf, type Ctx } from "@/chat/machine/ctx"
import { dropLink, openSocket } from "@/chat/machine/links"

/** Whether the page may hold a socket to `target`: the server's own always;
 * a linked instance while the hub lists it linked, unless it ended the link
 * for good. A request someone made asks past an ended link. */
export function routable(m: ChatModel, world: World, target: InstanceTarget, pastEnded = false): boolean {
  if (target.node === SELF_NODE) return true
  if (!pastEnded && endedFor(m, target)) return false
  const listing = world.nodeListing
  if (listing?.kind !== "listed") return true
  const node = listing.nodes.find((candidate) => candidate.id === target.node)
  if (node === undefined || node.revoked_at !== null || !node.online) return false
  return target.instance === undefined || node.instances.some((row) => row.instance === target.instance)
}

/** The sockets the page needs now, by instance key: the server's own while
 * signed in, once opened until signed out, or while showing a session; a
 * linked instance's while one of its shown sessions loads or takes prompts;
 * and each request's. A linked session that
 * failed, is held elsewhere, or was closed opens its socket again only once
 * it is opened again. */
export function wantedSockets(m: ChatModel, world: World): Map<string, InstanceTarget> {
  const wanted = new Map<string, InstanceTarget>()
  const keepsOwn = world.connection === "online" || (m.links[SELF_NODE] !== undefined && world.connection !== "signed-out")
  if (keepsOwn) wanted.set(SELF_NODE, { node: SELF_NODE })
  for (const sessionId in m.sessions) {
    const target = sessionTarget(m, sessionId)
    const { readiness } = m.sessions[sessionId]!
    if (target.node !== SELF_NODE && readiness !== "loading" && readiness !== "ready") continue
    if (routable(m, world, target)) wanted.set(keyOf(target), target)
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

/** Opens each wanted socket that is neither open, opening, waiting to
 * reconnect, nor waiting for the hub to list anew, and closes each socket
 * no longer wanted. */
export function reconcileSockets(ctx: Ctx) {
  const wanted = wantedSockets(ctx.m, ctx.world)
  for (const [key, target] of wanted) {
    const link = ctx.m.links[key]
    if (link === undefined || (link.channel === null && !link.retrying && !waitsForListing(link, ctx.world))) openSocket(ctx, key, target)
  }
  for (const key in ctx.m.links) {
    if (!wanted.has(key)) dropLink(ctx, key)
  }
}
