import type { ContentBlock } from "@agentclientprotocol/sdk"

import { CANCEL_FEATURE, cancelText, CONTINUE_PROMPT, offeredCd, offersContinuation, OPTION_APPLIED, OPTION_UNAVAILABLE, PLAN_CHOICE_CODE, PLAN_CHOICE_FEATURE, PLAN_CHOICE_KIND, STOP_FAILED_KIND, stopFailedText } from "@/acp/controls"
import { omittedCount } from "@/acp/meta"
import { defined } from "@/chat/draft"
import { emptySession, withoutPrompt } from "@/chat/reducer"
import { PROMPT_KEY } from "@/chat/turns"
import type { Draft } from "@/composer/draft"
import { promptDefers } from "@/composer/lanes"
import type { OutboxEntry } from "@/chat/outbox"
import type { Msg } from "@/chat/machine/messages"
import type { HeldPrompt, Outgoing } from "@/chat/machine/model"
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
import { certain, changeHeld, sendsAlone, settleOutbox, turnTaken } from "@/chat/machine/outbox"
import { TRY_AGAIN, TRY_AGAIN_ATTEMPTS, tryAgainDelay } from "@/chat/machine/loads"

export const notSentText = (reason: string) => `Your edits did not save, so the message was not sent: ${reason}. Send it again to retry.`

/** The socket to a session that takes prompts, or null while it takes none. */
function readyOver(ctx: Ctx, sessionId: string): { key: string; channel: number } | null {
  if (ctx.m.sessions[sessionId]?.readiness !== "ready") return null
  const key = sessionKey(ctx.m, sessionId)
  const channel = openChannel(ctx.m, key)
  return channel === null ? null : { key, channel }
}

/** Stops the session's run: the one the page last saw, where the session
 * fences a cancel. False when no cancel went out. */
export function stopRun(ctx: Ctx, sessionId: string): boolean {
  const over = readyOver(ctx, sessionId)
  if (over === null) return false
  if (!supports(ctx, sessionId, CANCEL_FEATURE)) emit(ctx, { type: "CancelTurn", ...over, sessionId })
  else emit(ctx, { type: "CancelRun", ...over, sessionId, runId: ctx.world.sessionControls[sessionId]?.runId ?? null })
  enqueue(ctx, sessionId, { type: "stop-requested" })
  return true
}

export function sendStart(ctx: Ctx, request: string) {
  const start = ctx.m.starts[request]!
  const channel = openChannel(ctx.m, start.key)!
  ctx.m.starts = { ...ctx.m.starts, [request]: { ...start, sentOn: channel } }
  emit(ctx, { type: "NewSession", key: start.key, channel, request, cwd: start.cwd, ...defined({ model: start.model, mode: start.mode, space: start.space }) })
}

export function failStart(ctx: Ctx, request: string, failure: string | null) {
  ctx.m.starts = without(ctx.m.starts, request)
  ctx.m.chatError = failure
  emit(ctx, { type: "Done", request })
}

/** Asks for a fresh session in `cwd`, again after a wait while the node
 * cannot start one yet, on the next socket when this one drops meanwhile. */
function startedNewSession(ctx: Ctx, msg: Extract<Msg, { type: "StartedNewSession" }>) {
  const target = { node: msg.node }
  const key = keyOf(target)
  ctx.m.starts = {
    ...ctx.m.starts,
    [msg.request]: { key, target, node: msg.node, cwd: msg.cwd, placement: msg.placement, attempt: 1, sentOn: null, waiting: false, ...defined({ model: msg.model, mode: msg.mode, space: msg.space }) },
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
      configOptions: msg.configOptions,
      configOmitted: omittedCount(msg.meta),
      readiness: "ready",
    },
  }
  if (start.placement !== "background") ctx.m.activeSessionId = msg.sessionId
  ctx.m.chatError = null
  emit(ctx, { type: "ShowSession", sessionId: msg.sessionId, placement: start.placement })
  emit(ctx, { type: "RefreshProjects", cwd: start.cwd, node: start.node })
  emit(ctx, { type: "Done", request: msg.request, session: msg.sessionId })
}

function newSessionFailed(ctx: Ctx, msg: Extract<Msg, { type: "NewSessionFailed" }>) {
  const start = ctx.m.starts[msg.request]
  if (start === undefined || start.sentOn !== msg.channel) return
  if (msg.error.confirmProject !== undefined) {
    ctx.m.starts = { ...ctx.m.starts, [msg.request]: { ...start, sentOn: null, waiting: true, question: msg.error.confirmProject } }
    return
  }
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

/** Sends again a start that waited. One whose folder the person decided asks for no space, as the session opens in the
 * space of that folder. */
function newSessionRetry(ctx: Ctx, request: string) {
  const start = ctx.m.starts[request]
  if (start === undefined || !start.waiting) return
  const decided = start.question !== undefined && { question: undefined, space: undefined }
  ctx.m.starts = { ...ctx.m.starts, [request]: { ...start, ...decided, waiting: false, attempt: start.attempt + 1 } }
  if (openChannel(ctx.m, start.key) !== null) sendStart(ctx, request)
  else kick(ctx, start.key, start.target)
}

/** Prompts a session, or steers its running turn. A steer waits in the
 * queue's steer lane until a turn takes it in, and the server's echo shows
 * it then. A prompt goes through the outbox, which sends it now where the
 * session takes it, and keeps it until the server takes it. */
function sentPrompt(ctx: Ctx, msg: Extract<Msg, { type: "SentPrompt" }>) {
  const session = ctx.m.sessions[msg.sessionId]
  if (session === undefined) return
  const draft = msg.draft ?? { text: msg.text, attachments: [] }
  const over = readyOver(ctx, msg.sessionId)
  if (over !== null && session.turn !== null) {
    ctx.m.sent = { ...ctx.m.sent, [msg.messageId]: true }
    hold(ctx, msg.sessionId, msg.promptId, { messageId: msg.messageId, prompt: { content: msg.content, steer: true, draft } })
    emit(ctx, { type: "Send", ...over, sessionId: msg.sessionId, promptId: msg.promptId, messageId: msg.messageId, content: msg.content, steer: true, draft })
    return
  }
  const entry: OutboxEntry = {
    sessionId: msg.sessionId,
    promptId: msg.promptId,
    messageId: msg.messageId,
    text: msg.text,
    content: msg.content,
    draft,
    createdAt: ctx.now ?? 0,
    sentOn: null,
    cwd: session.cwd,
    node: session.node,
  }
  const first = !ctx.m.outbox.some((held) => held.sessionId === msg.sessionId)
  ctx.m.outbox = [...ctx.m.outbox, entry]
  if (over !== null && first) sendHeld(ctx, entry, over)
}

/** Sends a prompt the outbox holds, as the session's next prompt. */
function sendHeld(ctx: Ctx, entry: OutboxEntry, over: { key: string; channel: number }) {
  const { sessionId, promptId, messageId, text, content, draft } = entry
  ctx.m.outbox = ctx.m.outbox.map((held) => (held === entry ? { ...certain(held), sentOn: over.channel } : held))
  ctx.m.sent = { ...ctx.m.sent, [messageId]: true }
  hold(ctx, sessionId, promptId, { messageId, prompt: { content, steer: false, draft } })
  const commands = ctx.world.commands[sessionId]
  if ((text.trimEnd() === CONTINUE_PROMPT && offersContinuation(commands)) || offeredCd(text, commands)) {
    enqueue(ctx, sessionId, { type: "turn-started", promptId })
  } else {
    enqueue(ctx, sessionId, { type: "prompt-sent", promptId, messageId, text, content })
  }
  flush(ctx)
  emit(ctx, { type: "Send", ...over, sessionId, promptId, messageId, content, steer: false, draft })
}

/** Sends each session's oldest held prompt, once the session takes prompts,
 * runs nothing, and none of its prompts is out unanswered. One that may have
 * reached a session that could run it twice waits for the person, and those
 * after it with it. */
export function drainOutbox(ctx: Ctx) {
  const seen = new Set<string>()
  for (const entry of ctx.m.outbox) {
    if (seen.has(entry.sessionId)) continue
    seen.add(entry.sessionId)
    const session = ctx.m.sessions[entry.sessionId]
    const over = entry.sentOn === null && session !== undefined ? readyOver(ctx, entry.sessionId) : null
    if (over === null || !sendsAlone(ctx, entry) || promptDefers(session!.turn !== null, ctx.world.sessionControls[entry.sessionId]?.queue ?? null)) continue
    sendHeld(ctx, entry, over)
  }
}

/** A held prompt the person takes back before it goes out: Edit puts its draft back in the composer. */
function takeBack(ctx: Ctx, messageId: string, edit: boolean) {
  const entry = ctx.m.outbox.find((held) => held.messageId === messageId && held.sentOn === null)
  if (entry === undefined) return
  settleOutbox(ctx, (held) => held === entry)
  if (edit) emit(ctx, { type: "ReturnDraft", sessionId: entry.sessionId, draft: entry.draft })
}

/** Keeps what `promptId` sent, where its session may refuse it for a Plan choice. */
function hold(ctx: Ctx, sessionId: string, promptId: string, outgoing: Omit<Outgoing, "sessionId">) {
  if (supports(ctx, sessionId, PLAN_CHOICE_FEATURE)) ctx.m.outgoing = { ...ctx.m.outgoing, [promptId]: { sessionId, ...outgoing } }
}

/** The draft of a prompt sent without one: its text alone. */
function plainDraft(content: ContentBlock[]): Draft {
  return { text: content.flatMap((block) => (block.type === "text" ? [block.text] : [])).join("\n"), attachments: [] }
}

/** The session's Plan choices once its oldest one is answered. */
function answered(ctx: Ctx, sessionId: string): HeldPrompt | undefined {
  const [oldest, ...rest] = ctx.m.planChoices[sessionId] ?? []
  ctx.m.planChoices = rest.length > 0 ? { ...ctx.m.planChoices, [sessionId]: rest } : without(ctx.m.planChoices, sessionId)
  return oldest
}

/** A prompt the server refused until the person says how it runs in Plan:
 * nothing of it was queued, so the prompt this page showed for it goes, its
 * draft goes back to the composer, and the session asks the person, after any
 * choice it asks already. */
function askPlanChoice(ctx: Ctx, msg: Extract<Msg, { type: "PromptFailed" }>, { messageId, prompt }: Outgoing) {
  ctx.m.planChoices = { ...ctx.m.planChoices, [msg.sessionId]: [...(ctx.m.planChoices[msg.sessionId] ?? []), prompt] }
  emit(ctx, { type: "ReturnDraft", sessionId: msg.sessionId, draft: prompt.draft })
  withdrawShown(ctx, msg, messageId)
}

/** Takes back the prompt this page showed for a send the server did not take. */
function withdrawShown(ctx: Ctx, msg: Extract<Msg, { type: "PromptFailed" | "PromptPreparationFailed" }>, messageId: string) {
  const session = ctx.m.sessions[msg.sessionId]
  if (msg.steer || msg.queued || session === undefined) return
  const withdrawn = withoutPrompt(session, `${PROMPT_KEY}${messageId}`, msg.promptId, ctx.now)
  if (withdrawn !== null) ctx.m.sessions = { ...ctx.m.sessions, [msg.sessionId]: withdrawn }
}

/** A Plan prompt whose start could not stop the work outside Plan: the
 * server queued nothing of it, so its draft goes back to the composer and the
 * conversation says why in place of the prompt it showed. */
function stopFailed(ctx: Ctx, msg: Extract<Msg, { type: "PromptFailed" }>, { messageId, prompt }: Outgoing) {
  emit(ctx, { type: "ReturnDraft", sessionId: msg.sessionId, draft: prompt.draft })
  if (!live(ctx.m, msg.key, msg.channel)) return
  withdrawShown(ctx, msg, messageId)
  enqueue(ctx, msg.sessionId, { type: "notice", text: stopFailedText(msg.error.details ?? msg.error.message), ended: "error" })
}

/** A prompt that never went out because a save it waited for failed. Its
 * draft goes back to the composer, and a notice that says why replaces the
 * prompt the conversation showed. Nothing changes for a held prompt the person
 * already took back, or one sent again on a newer channel. */
function preparationFailed(ctx: Ctx, msg: Extract<Msg, { type: "PromptPreparationFailed" }>) {
  const held = ctx.m.outbox.find((entry) => entry.promptId === msg.promptId)
  if (!msg.steer && !msg.queued && (held === undefined || (held.sentOn !== null && held.sentOn !== msg.channel))) return
  settleOutbox(ctx, (entry) => entry === held)
  ctx.m.outgoing = without(ctx.m.outgoing, msg.promptId)
  emit(ctx, { type: "ReturnDraft", sessionId: msg.sessionId, draft: msg.draft })
  withdrawShown(ctx, msg, msg.messageId)
  deliverSession(ctx, msg.sessionId, { type: "notice", text: notSentText(msg.reason), ended: "error" })
}

/** Sends the oldest prompt the session holds for a Plan choice again, with the
 * choice, under a new message id, takes its draft out of the composer, and
 * lets the server's echo show it. */
function chosePlan(ctx: Ctx, msg: Extract<Msg, { type: "ChosePlan" }>) {
  const over = readyOver(ctx, msg.sessionId)
  if (over === null) return
  const held = answered(ctx, msg.sessionId)
  if (held === undefined) return
  ctx.m.sent = { ...ctx.m.sent, [msg.messageId]: true }
  hold(ctx, msg.sessionId, msg.promptId, { messageId: msg.messageId, prompt: held, chosen: true })
  emit(ctx, { type: "TakeDraft", sessionId: msg.sessionId, draft: held.draft })
  const { content, steer, delivery, draft } = held
  emit(ctx, { type: "Send", ...over, sessionId: msg.sessionId, promptId: msg.promptId, messageId: msg.messageId, content, steer, draft, ...defined({ delivery }), planChoice: msg.choice })
}

/** Lets go of a prompt held for a refusal once its echo shows the server took it. */
export function promptEchoed(ctx: Ctx, sessionId: string, messageId: string) {
  settleOutbox(ctx, (entry) => entry.sessionId === sessionId && entry.messageId === messageId)
  const promptId = Object.keys(ctx.m.outgoing).find((id) => ctx.m.outgoing[id]!.sessionId === sessionId && ctx.m.outgoing[id]!.messageId === messageId)
  if (promptId !== undefined) ctx.m.outgoing = without(ctx.m.outgoing, promptId)
}

export function handlePrompt(ctx: Ctx, msg: Msg): boolean {
  switch (msg.type) {
    case "SentPrompt":
      sentPrompt(ctx, msg)
      return true
    case "QueuedPrompt": {
      const over = readyOver(ctx, msg.sessionId)
      if (over === null) return true
      const draft = msg.draft ?? plainDraft(msg.content)
      ctx.m.sent = { ...ctx.m.sent, [msg.messageId]: true }
      hold(ctx, msg.sessionId, msg.messageId, {
        messageId: msg.messageId,
        prompt: { content: msg.content, steer: false, delivery: msg.delivery, draft },
      })
      emit(ctx, {
        type: "Send",
        ...over,
        sessionId: msg.sessionId,
        promptId: msg.messageId,
        messageId: msg.messageId,
        content: msg.content,
        steer: false,
        draft,
        delivery: msg.delivery,
      })
      return true
    }
    case "ChosePlan":
      chosePlan(ctx, msg)
      return true
    case "EditedHeld":
      takeBack(ctx, msg.messageId, true)
      return true
    case "CancelledHeld":
      takeBack(ctx, msg.messageId, false)
      return true
    case "ResentHeld":
      changeHeld(ctx, msg.messageId, certain)
      return true
    case "PromptPreparationFailed":
      preparationFailed(ctx, msg)
      return true
    case "PromptUnsent": {
      const unsent = (entry: OutboxEntry) => entry.promptId === msg.promptId && (entry.sentOn === null || entry.sentOn === msg.channel)
      if (ctx.m.outbox.some(unsent)) ctx.m.outbox = ctx.m.outbox.map((entry) => (unsent(entry) ? { ...certain(entry), sentOn: null } : entry))
      return true
    }
    case "KeptEditing":
      answered(ctx, msg.sessionId)
      return true
    case "PromptAnswered":
      ctx.m.outgoing = without(ctx.m.outgoing, msg.promptId)
      turnTaken(ctx, msg.promptId)
      if (!msg.steer && !msg.queued) enqueue(ctx, msg.sessionId, { type: "turn-ended", promptId: msg.promptId, stopReason: msg.stopReason, error: null })
      return true
    case "PromptFailed": {
      if (live(ctx.m, msg.key, msg.channel)) settleOutbox(ctx, (entry) => entry.promptId === msg.promptId && entry.sentOn === msg.channel)
      const held = ctx.m.outgoing[msg.promptId]
      ctx.m.outgoing = without(ctx.m.outgoing, msg.promptId)
      if (held !== undefined && msg.error.kind === STOP_FAILED_KIND) {
        stopFailed(ctx, msg, held)
        return true
      }
      const planChoice = held !== undefined && msg.error.code === PLAN_CHOICE_CODE && msg.error.kind === PLAN_CHOICE_KIND
      if (held?.chosen && !planChoice) emit(ctx, { type: "ReturnDraft", sessionId: msg.sessionId, draft: held.prompt.draft })
      if (!live(ctx.m, msg.key, msg.channel)) return true
      if (planChoice) {
        askPlanChoice(ctx, msg, held)
        return true
      }
      if (msg.queued) ctx.m.chatError = shown(ctx, msg.error)
      else enqueue(ctx, msg.sessionId, { type: "turn-ended", promptId: msg.promptId, stopReason: null, error: msg.error.message, signInRefused: msg.error.signInRefused, limitRefused: msg.error.limitRefused })
      return true
    }
    case "ClickedStop":
      stopRun(ctx, msg.sessionId)
      return true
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
      if (over === null) emit(ctx, { type: "Done", request: msg.request, option: OPTION_UNAVAILABLE })
      else emit(ctx, { type: "SetOption", ...over, request: msg.request, sessionId: msg.sessionId, configId: msg.configId, value: msg.value })
      return true
    }
    case "OptionAnswered":
      enqueue(ctx, msg.sessionId, { type: "config", configOptions: msg.configOptions, omitted: omittedCount(msg.meta) })
      ctx.urgent = true
      emit(ctx, { type: "Done", request: msg.request, option: OPTION_APPLIED })
      return true
    case "OptionFailed":
      ctx.m.chatError = shown(ctx, msg.error)
      emit(ctx, { type: "Done", request: msg.request, option: { status: "refused", reason: ctx.m.chatError ?? msg.error.message } })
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
    case "CancelledStart":
      if (ctx.m.starts[msg.request]?.question === undefined) return true
      ctx.m.starts = without(ctx.m.starts, msg.request)
      emit(ctx, { type: "Done", request: msg.request, cancelled: true })
      return true
    default:
      return false
  }
}
