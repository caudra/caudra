import type { AskAnswer } from "@/acp/connection"
import { answeredText, QUESTION_DEFERRED_REPLY, questionReply } from "@/acp/controls"
import { answerSummary } from "@/chat/answered"
import { askDraftKey, freshAskDraft } from "@/chat/question"
import type { Ask, RequestId } from "@/chat/types"
import { SELF_NODE } from "@/lib/node"
import type { Msg } from "@/chat/machine/messages"
import type { PendingAsk } from "@/chat/machine/model"
import { deliverFrom, deliverSession, emit, live, openAsks, putDraft, without, type Ctx } from "@/chat/machine/ctx"
import { childOf, deliverOwn } from "@/chat/machine/inbound"
import { stopRun } from "@/chat/machine/prompts"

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

/** A form put off comes back under a new request with the same draft, so
 * only another answer, or its withdrawal, ends the draft; and only once no
 * other open ask shares it. */
function settleDraft(ctx: Ctx, open: PendingAsk, answer: AskAnswer | null) {
  if (answer !== null && "reply" in answer && answer.reply === QUESTION_DEFERRED_REPLY) return
  const key = askDraftKey(open.ask)
  const shared = openAsks(ctx.m, open.sessionId).some((other) => askDraftKey(other) === key)
  if (!shared && ctx.m.askDrafts[open.sessionId]?.[key] !== undefined) putDraft(ctx, open.sessionId, key, null)
}

/** Answers a question waiting on the person, as cancelled when `answer` is
 * null, and tells every session it was settled. One handed over takes no
 * answer, as its socket is gone and the load after it asks it again. */
export function settle(ctx: Ctx, requestId: RequestId, answer: AskAnswer | null) {
  const key = askKey(requestId)
  const open = ctx.m.pendingAsks[key]
  if (open === undefined || open.handedOver) return
  ctx.m.pendingAsks = without(ctx.m.pendingAsks, key)
  settleDraft(ctx, open, answer)
  ctx.m.settledAsks = { ...ctx.m.settledAsks, [open.sessionId]: { ...ctx.m.settledAsks[open.sessionId], [key]: true } }
  if (answer !== null && open.ask.kind === "question") ctx.m.answeredHere = { ...ctx.m.answeredHere, [open.ask.nativeId]: true }
  emit(ctx, { type: "AnswerAsk", requestId: open.ask.requestId, answer: answer ?? cancelAnswer(open.ask) })
  const settled = { type: "ask-settled", requestId: open.ask.requestId, ...(answer === null ? {} : { answer: answerSummary(open.ask, answer) }) } as const
  for (const sessionId in ctx.m.sessions) deliverSession(ctx, sessionId, settled)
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
  if (ask.kind === "question" && ask.delivery?.kind === "deferred") {
    const draftKey = askDraftKey(ask)
    putDraft(ctx, sessionId, draftKey, { ...(ctx.m.askDrafts[sessionId]?.[draftKey] ?? freshAskDraft(ask)), aside: !ask.delivery.docked })
  }
  deliverFrom(ctx, msg.key, sessionId, { type: "ask", ask })
}

/** A change to what the person holds on an ask the session shows, over a
 * fresh draft where none was held. */
function editedAsk(ctx: Ctx, msg: Extract<Msg, { type: "EditedAsk" }>) {
  const ask = ctx.m.sessions[msg.sessionId]?.asks.find((each) => askDraftKey(each) === msg.key)
  if (ask === undefined) return
  putDraft(ctx, msg.sessionId, msg.key, { ...(ctx.m.askDrafts[msg.sessionId]?.[msg.key] ?? freshAskDraft(ask)), ...msg.change })
}

/** The note the person wrote on the ask goes to the composer, after what it
 * holds, once a stop went out: to the child that asked, which the store
 * stops, or to the session's run. */
function stoppedFromAsk(ctx: Ctx, msg: Extract<Msg, { type: "StoppedFromAsk" }>) {
  if (msg.asker === null && !stopRun(ctx, msg.sessionId)) return
  const open = ctx.m.pendingAsks[askKey(msg.requestId)]
  if (open === undefined) return
  const key = askDraftKey(open.ask)
  const draft = ctx.m.askDrafts[open.sessionId]?.[key]
  const note = draft?.note.trim() ?? ""
  if (draft === undefined || note === "") return
  putDraft(ctx, open.sessionId, key, { ...draft, note: "", noting: false })
  emit(ctx, { type: "ReturnDraft", sessionId: open.sessionId, draft: { text: note, attachments: [] } })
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
    case "EditedAsk":
      editedAsk(ctx, msg)
      return true
    case "StoppedFromAsk":
      stoppedFromAsk(ctx, msg)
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
