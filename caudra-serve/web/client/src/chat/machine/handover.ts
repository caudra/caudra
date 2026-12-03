import type { AskAnswer } from "@/acp/connection"
import { QUESTION_DEFERRED_REPLY, questionReply } from "@/acp/controls"
import { askDraftKey } from "@/chat/question"
import type { Ask } from "@/chat/types"
import type { PendingAsk } from "@/chat/machine/model"
import { deliverSession, emit, openAsks, putDraft, without, type Ctx } from "@/chat/machine/ctx"

export function cancelAnswer(ask: Ask): AskAnswer {
  return ask.kind === "permission"
    ? { outcome: { outcome: "cancelled" } }
    : ask.kind === "question"
      ? questionReply(null)
      : { action: "cancel" }
}

/** A form put off comes back under a new request with the same draft, so
 * only another answer, or its withdrawal, ends the draft; and only once no
 * other open ask shares it. */
export function settleDraft(ctx: Ctx, open: PendingAsk, answer: AskAnswer | null) {
  if (answer !== null && "reply" in answer && answer.reply === QUESTION_DEFERRED_REPLY) return
  const key = askDraftKey(open.ask)
  const shared = openAsks(ctx.m, open.sessionId).some((other) => askDraftKey(other) === key)
  if (!shared && ctx.m.askDrafts[open.sessionId]?.[key] !== undefined) putDraft(ctx, open.sessionId, key, null)
}

/** Cancels the question `requestId` toward its socket, which another took
 * the place of and which takes the answer nowhere, and keeps it shown, so the
 * session's view stays as it was until the load over the new socket shows
 * the questions still open. */
export function handOver(ctx: Ctx, requestId: string) {
  const open = ctx.m.pendingAsks[requestId]
  if (open === undefined || open.handedOver) return
  ctx.m.pendingAsks = { ...ctx.m.pendingAsks, [requestId]: { ...open, handedOver: true } }
  emit(ctx, { type: "AnswerAsk", requestId: open.ask.requestId, answer: cancelAnswer(open.ask) })
}

/** Lets go of the questions of `sessionId` handed over to another socket,
 * telling every session they were settled when `seen`, or unseen once a load
 * reset the session's view. */
export function letGoHandedOver(ctx: Ctx, sessionId: string, seen: boolean) {
  for (const [key, open] of Object.entries(ctx.m.pendingAsks)) {
    if (!open.handedOver || open.sessionId !== sessionId) continue
    ctx.m.pendingAsks = without(ctx.m.pendingAsks, key)
    settleDraft(ctx, open, null)
    if (!seen) continue
    const settled = { type: "ask-settled", requestId: open.ask.requestId } as const
    for (const shown in ctx.m.sessions) deliverSession(ctx, shown, settled)
  }
}
