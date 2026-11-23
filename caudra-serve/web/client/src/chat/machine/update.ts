import type { Effect } from "@/chat/machine/effects"
import { NO_EFFECTS } from "@/chat/machine/effects"
import type { Msg } from "@/chat/machine/messages"
import type { ChatModel, World } from "@/chat/machine/model"
import { emit, flush, type Ctx } from "@/chat/machine/ctx"
import { handleAsk } from "@/chat/machine/asks"
import { handleInbound } from "@/chat/machine/inbound"
import { handleLink } from "@/chat/machine/links"
import { handleLoad, openSession, shownPlacement } from "@/chat/machine/loads"
import { adoptHeld } from "@/chat/machine/outbox"
import { drainOutbox, handlePrompt } from "@/chat/machine/prompts"
import { reconcileSockets } from "@/chat/machine/sockets"

export interface Updated {
  model: ChatModel
  effects: readonly Effect[]
}

/** Routes each loaded session to the process the status says holds it,
 * once it is known, unless that process is offline. */
function routeOwners(ctx: Ctx) {
  for (const session of Object.values(ctx.m.sessions)) {
    const status = ctx.world.statuses[session.id]
    const owner = status?.held_by
    if (!owner || status.offline || session.instance !== undefined) continue
    openSession(ctx, { id: session.id, cwd: session.cwd, title: session.title, node: owner.node, instance: owner.instance }, shownPlacement(ctx, session.id))
  }
}

/** Loads, in the background, each session a held prompt waits for that the
 * page does not show, as after a restart, so the prompt goes out unopened. */
function openHeld(ctx: Ctx) {
  if (ctx.world.connection !== "online") return
  for (const { sessionId, cwd, node, instance } of ctx.m.outbox) {
    if (ctx.m.sessions[sessionId] !== undefined) continue
    openSession(ctx, { id: sessionId, cwd: cwd ?? null, title: null, node: node ?? ctx.world.statuses[sessionId]?.node, instance }, null)
  }
}

/** Whether a step may have changed which sockets the page needs. */
function mayChangeSockets(before: ChatModel, after: ChatModel, msg: Msg): boolean {
  return (
    msg.type === "WorldChanged" ||
    before.sessions !== after.sessions ||
    before.links !== after.links ||
    before.leases !== after.leases ||
    before.starts !== after.starts ||
    before.nodeChats !== after.nodeChats
  )
}

/** The chat's one transition: what `msg` makes of `model`, and what the
 * runtime is to do about it. */
export function update(model: ChatModel, msg: Msg, world: World, now: number | null = null): Updated {
  const ctx: Ctx = { m: { ...model }, world, fx: [], now, urgent: false }
  if (msg.type === "FlushDue") flush(ctx)
  else if (msg.type === "WorldChanged") {
    routeOwners(ctx)
    openHeld(ctx)
  } else if (msg.type === "AdoptedHeld") {
    adoptHeld(ctx, msg.prompts)
    openHeld(ctx)
  } else if (msg.type !== "ControlsChanged") handleLink(ctx, msg) || handleAsk(ctx, msg) || handleLoad(ctx, msg) || handlePrompt(ctx, msg) || handleInbound(ctx, msg)
  if (ctx.urgent) flush(ctx)
  if (ctx.m.outbox.length > 0) drainOutbox(ctx)
  if (mayChangeSockets(model, ctx.m, msg)) reconcileSockets(ctx)
  if (model.queued === null && ctx.m.queued !== null) emit(ctx, { type: "ScheduleFlush" })
  return { model: ctx.m, effects: ctx.fx.length === 0 ? NO_EFFECTS : ctx.fx }
}
