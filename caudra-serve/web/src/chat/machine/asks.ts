import type { AskAnswer } from "@/acp/connection"
import { answeredText, questionReply } from "@/acp/controls"
import { answerSummary } from "@/chat/answered"
import type { Ask, RequestId } from "@/chat/types"
import { SELF_NODE } from "@/lib/node"
import type { Msg } from "@/chat/machine/messages"
import { deliverFrom, deliverSession, emit, live, without, type Ctx } from "@/chat/machine/ctx"
import { childOf, deliverOwn } from "@/chat/machine/inbound"

export function cancelAnswer(ask: Ask): AskAnswer {
  return ask.kind === "permission"
    ? { outcome: { outcome: "cancelled" } }
    : ask.kind === "question"
      ? questionReply(null)
      : { action: "cancel" }
}

/** The id the page knows a question by. A linked instance's questions take
 * ids of their own, so two instances asking under the same id answer apart. */
export function scopedRequestId(key: string, requestId: RequestId): RequestId {
  return key === SELF_NODE ? requestId : `${key}:${String(requestId)}`
}

function askKey(requestId: RequestId): string {
  return String(requestId)
}

/** Answers a question waiting on the person, as cancelled when `answer` is
 * null, and tells every session it was settled. */
export function settle(ctx: Ctx, requestId: RequestId, answer: AskAnswer | null) {
  const key = askKey(requestId)
  const open = ctx.m.pendingAsks[key]
  if (open === undefined) return
  ctx.m.pendingAsks = without(ctx.m.pendingAsks, key)
  ctx.m.settledAsks = { ...ctx.m.settledAsks, [open.sessionId]: { ...ctx.m.settledAsks[open.sessionId], [key]: true } }
  if (answer !== null && open.ask.kind === "question") ctx.m.answeredHere = { ...ctx.m.answeredHere, [open.ask.nativeId]: true }
  emit(ctx, { type: "AnswerAsk", requestId: open.ask.requestId, answer: answer ?? cancelAnswer(open.ask) })
  const settled = { type: "ask-settled", requestId: open.ask.requestId, ...(answer === null ? {} : { answer: answerSummary(open.ask, answer) }) } as const
  for (const sessionId in ctx.m.sessions) deliverSession(ctx, sessionId, settled)
}

/** A question asked again after it was settled, as a change to it that
 * crossed the answer, is answered as cancelled unseen, which the agent drops
 * as late; so is one asked over a socket no longer open. */
function askArrived(ctx: Ctx, msg: Extract<Msg, { type: "AskArrived" }>) {
  const child = childOf(ctx, msg.sessionId)
  const sessionId = child?.parent ?? msg.sessionId
  const ask = { ...msg.ask, requestId: scopedRequestId(msg.key, msg.ask.requestId), ...(child === null ? {} : { childSessionId: msg.sessionId }) }
  const key = askKey(ask.requestId)
  if (!live(ctx.m, msg.key, msg.channel) || ctx.m.settledAsks[sessionId]?.[key]) {
    emit(ctx, { type: "AnswerAsk", requestId: ask.requestId, answer: cancelAnswer(ask) })
    return
  }
  ctx.m.pendingAsks = { ...ctx.m.pendingAsks, [key]: { sessionId, ask } }
  deliverFrom(ctx, msg.key, sessionId, { type: "ask", ask })
}

export function handleAsk(ctx: Ctx, msg: Msg): boolean {
  switch (msg.type) {
    case "AskArrived":
      askArrived(ctx, msg)
      return true
    case "AskAborted":
    case "RequestResolved":
      settle(ctx, scopedRequestId(msg.key, msg.requestId), null)
      return true
    case "AnsweredAsk":
      settle(ctx, msg.requestId, msg.answer)
      return true
    case "RequestRefused": {
      const requestId = scopedRequestId(msg.key, msg.requestId)
      const sessionId = childOf(ctx, msg.sessionId)?.parent ?? msg.sessionId
      const settled = ctx.m.settledAsks[sessionId]
      if (settled?.[askKey(requestId)]) ctx.m.settledAsks = { ...ctx.m.settledAsks, [sessionId]: without(settled, askKey(requestId)) }
      deliverFrom(ctx, msg.key, sessionId, { type: "ask-refused", requestId, kind: msg.kind, message: msg.message })
      return true
    }
    case "QuestionResolved": {
      const { sessionId, requestId, status, by } = msg.resolved
      if (ctx.m.answeredHere[requestId]) ctx.m.answeredHere = without(ctx.m.answeredHere, requestId)
      else deliverOwn(ctx, msg.key, sessionId, { type: "notice", text: answeredText(status === "closed" ? null : by, "question") })
      return true
    }
    case "PermissionResolved":
      deliverOwn(ctx, msg.key, msg.resolved.sessionId, { type: "notice", text: answeredText(msg.resolved.by, "permission") })
      return true
    default:
      return false
  }
}
