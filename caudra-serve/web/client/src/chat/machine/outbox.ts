import { PROMPT_RETRY_FEATURE } from "@/acp/meta"
import type { OutboxEntry } from "@/chat/outbox"
import { supports, type Ctx } from "@/chat/machine/ctx"

/** Lets go of the held prompts `taken` matches: the server took them, or the person took them back. */
export function settleOutbox(ctx: Ctx, taken: (entry: OutboxEntry) => boolean) {
  if (ctx.m.outbox.some(taken)) ctx.m.outbox = ctx.m.outbox.filter((entry) => !taken(entry))
}

/** Holds again the prompts that went out on a channel that closed before
 * the server took them, as ones that may have reached it: the next channel
 * sends them again only to a session that runs a message id once. */
export function requeueOutbox(ctx: Ctx, channel: number) {
  if (ctx.m.outbox.some((entry) => entry.sentOn === channel)) {
    ctx.m.outbox = ctx.m.outbox.map((entry) => (entry.sentOn === channel ? { ...entry, sentOn: null, uncertain: true } : entry))
  }
}

/** Changes the held prompt `messageId`, unless it is out now. */
export function changeHeld(ctx: Ctx, messageId: string, change: (entry: OutboxEntry) => OutboxEntry) {
  if (ctx.m.outbox.some((entry) => entry.messageId === messageId && entry.sentOn === null)) {
    ctx.m.outbox = ctx.m.outbox.map((entry) => (entry.messageId === messageId && entry.sentOn === null ? change(entry) : entry))
  }
}

/** Holds `prompts` after the prompts held already, each message id once.
 * One that was out where it came from may have reached its server. */
export function adoptHeld(ctx: Ctx, prompts: readonly OutboxEntry[]) {
  const held = new Set(ctx.m.outbox.map(({ messageId }) => messageId))
  const added: OutboxEntry[] = []
  for (const entry of prompts) {
    if (held.has(entry.messageId)) continue
    held.add(entry.messageId)
    added.push(entry.sentOn === null ? entry : { ...entry, sentOn: null, uncertain: true })
  }
  if (added.length > 0) ctx.m.outbox = [...ctx.m.outbox, ...added]
}

/** `entry` known not to have reached its server. */
export function certain({ uncertain: _, ...entry }: OutboxEntry): OutboxEntry {
  return entry
}

/** Whether the session sends `entry` on its own: never sent, or sure to run it once. */
export function sendsAlone(ctx: Ctx, entry: OutboxEntry): boolean {
  return !entry.uncertain || supports(ctx, entry.sessionId, PROMPT_RETRY_FEATURE)
}

/** Forgets the held prompts of a session the page no longer shows. */
export function dropOutbox(ctx: Ctx, sessionId: string) {
  settleOutbox(ctx, (entry) => entry.sessionId === sessionId)
}

/** The server started the turn of `promptId`, so it holds the prompt. */
export function turnTaken(ctx: Ctx, promptId: string) {
  settleOutbox(ctx, (entry) => entry.promptId === promptId)
}
