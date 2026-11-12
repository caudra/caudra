import { CANCEL_FEATURE, cancelText } from "@/acp/controls"
import { omittedCount } from "@/acp/meta"
import { emptySession } from "@/chat/reducer"
import { selectTarget } from "@/nodes/routing"
import type { Msg } from "@/chat/machine/messages"
import {
  deliverSession,
  emit,
  enqueue,
  flush,
  keyOf,
  live,
  openChannel,
  sessionKey,
  shown,
  supports,
  without,
  type Ctx,
} from "@/chat/machine/ctx"
import { kick } from "@/chat/machine/links"
import { TRY_AGAIN, TRY_AGAIN_ATTEMPTS, tryAgainDelay } from "@/chat/machine/loads"

/** The socket to a session that takes prompts, or null while it takes none. */
function readyOver(ctx: Ctx, sessionId: string): { key: string; channel: number } | null {
  if (ctx.m.sessions[sessionId]?.readiness !== "ready") return null
  const key = sessionKey(ctx.m, sessionId)
  const channel = openChannel(ctx.m, key)
  return channel === null ? null : { key, channel }
}

export function sendStart(ctx: Ctx, request: string) {
  const start = ctx.m.starts[request]!
  const channel = openChannel(ctx.m, start.key)!
  ctx.m.starts = { ...ctx.m.starts, [request]: { ...start, sentOn: channel } }
  emit(ctx, { type: "NewSession", key: start.key, channel, request, cwd: start.cwd, ...(start.model === undefined ? {} : { model: start.model }) })
}

export function failStart(ctx: Ctx, request: string, failure: string | null) {
  ctx.m.starts = without(ctx.m.starts, request)
  ctx.m.chatError = failure
  emit(ctx, { type: "Done", request })
}

/** Asks for a fresh session in `cwd`, again after a wait while the instance
 * cannot start one yet, on the next socket when this one drops meanwhile. */
function startedNewSession(ctx: Ctx, msg: Extract<Msg, { type: "StartedNewSession" }>) {
  let target
  try {
    target = selectTarget(ctx.world, msg.node, { instance: msg.instance, cwd: msg.cwd, newSession: true })
  } catch (error) {
    ctx.m.chatError = error instanceof Error ? error.message : String(error)
    emit(ctx, { type: "Done", request: msg.request })
    return
  }
  const key = keyOf(target)
  ctx.m.starts = {
    ...ctx.m.starts,
    [msg.request]: { key, target, node: msg.node, cwd: msg.cwd, placement: msg.placement, attempt: 1, sentOn: null, waiting: false, ...(msg.model === undefined ? {} : { model: msg.model }) },
  }
  if (openChannel(ctx.m, key) !== null) sendStart(ctx, msg.request)
  else kick(ctx, key, target)
}

function newSessionAnswered(ctx: Ctx, msg: Extract<Msg, { type: "NewSessionAnswered" }>) {
  const start = ctx.m.starts[msg.request]
  if (start === undefined) return
  ctx.m.starts = without(ctx.m.starts, msg.request)
  emit(ctx, { type: "ReceiveSessionMeta", sessionId: msg.sessionId, meta: msg.meta })
  ctx.m.sessions = {
    ...ctx.m.sessions,
    [msg.sessionId]: {
      ...emptySession(msg.sessionId, start.cwd, start.node),
      instance: start.target.instance,
      configOptions: msg.configOptions,
      configOmitted: omittedCount(msg.meta),
      readiness: "ready",
    },
  }
  ctx.m.activeSessionId = msg.sessionId
  ctx.m.chatError = null
  emit(ctx, { type: "ShowSession", sessionId: msg.sessionId, placement: start.placement })
  emit(ctx, { type: "RefreshProjects", cwd: start.cwd, node: start.node })
  emit(ctx, { type: "Done", request: msg.request })
}

function newSessionFailed(ctx: Ctx, msg: Extract<Msg, { type: "NewSessionFailed" }>) {
  const start = ctx.m.starts[msg.request]
  if (start === undefined || start.sentOn !== msg.channel) return
  if (msg.error.code !== TRY_AGAIN || start.attempt >= TRY_AGAIN_ATTEMPTS) {
    failStart(ctx, msg.request, shown(ctx, msg.error))
    return
  }
  ctx.m.starts = { ...ctx.m.starts, [msg.request]: { ...start, sentOn: null, waiting: true } }
  emit(ctx, {
    type: "StartTimer",
    id: `start:${msg.request}`,
    ms: tryAgainDelay(start.attempt),
    then: { type: "NewSessionRetry", request: msg.request },
  })
}

function newSessionRetry(ctx: Ctx, request: string) {
  const start = ctx.m.starts[request]
  if (start === undefined || !start.waiting) return
  ctx.m.starts = { ...ctx.m.starts, [request]: { ...start, waiting: false, attempt: start.attempt + 1 } }
  if (openChannel(ctx.m, start.key) !== null) sendStart(ctx, request)
  else kick(ctx, start.key, start.target)
}

/** Prompts a session, or steers its running turn. A steer waits in the
 * queue's steer lane until a turn takes it in, and the server's echo shows
 * it then. */
function sentPrompt(ctx: Ctx, msg: Extract<Msg, { type: "SentPrompt" }>) {
  const session = ctx.m.sessions[msg.sessionId]
  const over = readyOver(ctx, msg.sessionId)
  if (session === undefined || over === null) return
  const steer = session.turn !== null
  ctx.m.sent = { ...ctx.m.sent, [msg.messageId]: true }
  if (!steer) {
    enqueue(ctx, msg.sessionId, { type: "prompt-sent", promptId: msg.promptId, messageId: msg.messageId, text: msg.text, content: msg.content })
    flush(ctx)
  }
  emit(ctx, { type: "Send", ...over, sessionId: msg.sessionId, promptId: msg.promptId, messageId: msg.messageId, content: msg.content, steer })
}

export function handlePrompt(ctx: Ctx, msg: Msg): boolean {
  switch (msg.type) {
    case "SentPrompt":
      sentPrompt(ctx, msg)
      return true
    case "QueuedPrompt": {
      const over = readyOver(ctx, msg.sessionId)
      if (over === null) return true
      ctx.m.sent = { ...ctx.m.sent, [msg.messageId]: true }
      emit(ctx, {
        type: "Send",
        ...over,
        sessionId: msg.sessionId,
        promptId: msg.messageId,
        messageId: msg.messageId,
        content: msg.content,
        steer: false,
        delivery: msg.delivery,
      })
      return true
    }
    case "PromptAnswered":
      if (!msg.steer && !msg.queued) enqueue(ctx, msg.sessionId, { type: "turn-ended", promptId: msg.promptId, stopReason: msg.stopReason, error: null })
      return true
    case "PromptFailed":
      if (!live(ctx.m, msg.key, msg.channel)) return true
      if (msg.queued) ctx.m.chatError = shown(ctx, msg.error)
      else enqueue(ctx, msg.sessionId, { type: "turn-ended", promptId: msg.promptId, stopReason: null, error: msg.error.message })
      return true
    case "ClickedStop": {
      const over = readyOver(ctx, msg.sessionId)
      if (over === null) return true
      if (!supports(ctx, msg.sessionId, CANCEL_FEATURE)) emit(ctx, { type: "CancelTurn", ...over, sessionId: msg.sessionId })
      else emit(ctx, { type: "CancelRun", ...over, sessionId: msg.sessionId, runId: ctx.world.sessionControls[msg.sessionId]?.runId ?? null })
      enqueue(ctx, msg.sessionId, { type: "stop-requested" })
      return true
    }
    case "CancelAnswered": {
      const text = msg.outcome === null ? null : cancelText(msg.outcome)
      if (text === null) return true
      deliverSession(ctx, msg.sessionId, { type: "notice", text })
      deliverSession(ctx, msg.sessionId, { type: "stop-refused" })
      return true
    }
    case "CancelFailed":
      if (!live(ctx.m, msg.key, msg.channel)) return true
      ctx.m.chatError = shown(ctx, msg.error)
      deliverSession(ctx, msg.sessionId, { type: "stop-refused" })
      return true
    case "ChangedOption": {
      const over = readyOver(ctx, msg.sessionId)
      if (over === null) emit(ctx, { type: "Done", request: msg.request })
      else emit(ctx, { type: "SetOption", ...over, request: msg.request, sessionId: msg.sessionId, configId: msg.configId, value: msg.value })
      return true
    }
    case "OptionAnswered":
      enqueue(ctx, msg.sessionId, { type: "config", configOptions: msg.configOptions, omitted: omittedCount(msg.meta) })
      emit(ctx, { type: "Done", request: msg.request })
      return true
    case "OptionFailed":
      ctx.m.chatError = shown(ctx, msg.error)
      emit(ctx, { type: "Done", request: msg.request })
      return true
    case "StartedNewSession":
      startedNewSession(ctx, msg)
      return true
    case "NewSessionAnswered":
      newSessionAnswered(ctx, msg)
      return true
    case "NewSessionFailed":
      newSessionFailed(ctx, msg)
      return true
    case "NewSessionRetry":
      newSessionRetry(ctx, msg.request)
      return true
    default:
      return false
  }
}
