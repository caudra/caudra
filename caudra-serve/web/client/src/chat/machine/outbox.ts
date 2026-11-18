import type { OutboxEntry } from "@/chat/outbox"
import type { Ctx } from "@/chat/machine/ctx"

/** Lets go of the held prompts `taken` matches: the server took them, or the person took them back. */
export function settleOutbox(ctx: Ctx, taken: (entry: OutboxEntry) => boolean) {
  if (ctx.m.outbox.some(taken)) ctx.m.outbox = ctx.m.outbox.filter((entry) => !taken(entry))
}

/** Holds again the prompts that went out on a channel that closed before
 * the server took them, so the next channel sends them again. */
export function requeueOutbox(ctx: Ctx, channel: number) {
  if (ctx.m.outbox.some((entry) => entry.sentOn === channel)) {
    ctx.m.outbox = ctx.m.outbox.map((entry) => (entry.sentOn === channel ? { ...entry, sentOn: null } : entry))
  }
}

/** Forgets the held prompts of a session the page no longer shows. */
export function dropOutbox(ctx: Ctx, sessionId: string) {
  settleOutbox(ctx, (entry) => entry.sessionId === sessionId)
}

/** The server started the turn of `promptId`, so it holds the prompt. */
export function turnTaken(ctx: Ctx, promptId: string) {
  settleOutbox(ctx, (entry) => entry.promptId === promptId)
}
