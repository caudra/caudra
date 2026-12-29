import type { ContentBlock } from "@agentclientprotocol/sdk"

import { modeInForce, omittedCount, peerCommission, thinkingProgress, transcriptSeam } from "@/acp/meta"
import { ACTIVE_TASKS } from "@/acp/tasks"
import { attribution, type Attribution, type BatchEntry, type DeferredOutput, type StructuredEvent, type StructuredNotification, type ToolOutput } from "@/acp/structured"
import { executionOf, isOpen } from "@/chat/calls"
import { childCallId, childPath } from "@/chat/child-calls"
import { recordDecision, type DecisionEvent } from "@/chat/decisions"
import { applyTool, callFields, defined, draftOf, markOpen, mint, nestedChild, notice, put, removeItem, settled, tool, type Draft } from "@/chat/draft"
import { NO_PREFILL, prefillAfter } from "@/chat/prefill"
import { isDeferred } from "@/chat/question"
import { withoutTaskOutput, withTaskOutput } from "@/chat/task-output"
import { addUsage, lastKey, lastTurn, NO_TURNS, NO_USAGE, transcriptKeys, turnKeys, turnsBefore, turnsWithout, turnUsage, type UsageTotals } from "@/chat/turns"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { mediaKey, promptMedia, type MediaItem } from "@/media/model"
import type { ChatEvent, ChatItem, ChatSession, MessageItem, Role, Subagent, Transcript } from "@/chat/types"

export const STOPPED_TEXT = "Stopped."
export const UNSHOWN_TEXT = "Part of this turn was too long to show in the browser."
const MAX_PROGRESS_ENTRIES = 1024
const SETTLED_CHILDREN = new Set(["Success", "Error", "Stopped", "success", "error"])
const THOUGHT_INFIX = ":thought:"
const CHUNK_ROLES = {
  user_message_chunk: "user",
  agent_message_chunk: "agent",
  agent_thought_chunk: "thought",
} as const satisfies Record<string, Role>

export const EMPTY_TRANSCRIPT: Transcript = { entities: {}, turns: NO_TURNS, openCalls: [], revision: 0 }

export function unreadGuidanceText(label: string): string {
  return `${label} ended before reading the guidance.`
}

export function emptySession(id: string, cwd: string | null, node: NodeId = SELF_NODE): ChatSession {
  return {
    ...EMPTY_TRANSCRIPT,
    id,
    node,
    cwd,
    missing: false,
    catchingUp: false,
    readiness: "loading",
    blockedBy: null,
    failure: null,
    closedFor: null,
    interrupted: null,
    title: null,
    minted: 0,
    totals: NO_USAGE,
    plan: [],
    configOptions: [],
    configOmitted: null,
    inForce: null,
    turn: null,
    asks: [],
    subagents: [],
    usage: null,
    childConversations: {},
    delegations: {},
    prefill: NO_PREFILL,
    childPrefill: {},
  }
}

/** What a session shows once a reload or another tab attaches: the same
 * session, with its transcript and live state to be fetched again. */
export function clearedSession(session: ChatSession): ChatSession {
  return {
    ...emptySession(session.id, session.cwd, session.node),
    title: session.title,
    configOptions: session.configOptions,
    configOmitted: session.configOmitted,
    inForce: session.inForce,
    readiness: session.readiness,
    blockedBy: session.blockedBy,
    interrupted: session.interrupted,
  }
}

/** Every item of the transcript in order. It walks the whole transcript, so
 * nothing that draws a frame calls it. */
export function itemsOf(transcript: Pick<Transcript, "entities" | "turns">): ChatItem[] {
  return transcriptKeys(transcript.turns).map((key) => transcript.entities[key])
}

/** The session as it was before the prompt `key` and all that followed it. */
export function sessionBefore(session: ChatSession, key: string): ChatSession | null {
  const turns = turnsBefore(session.turns, key)
  if (turns === null) return null
  const entities: Record<string, ChatItem> = {}
  let totals = NO_USAGE
  for (const id of turns.order) {
    totals = addUsage(totals, turnUsage(turns.byId[id]))
    for (const kept of turnKeys(turns.byId[id])) entities[kept] = session.entities[kept]
  }
  const openCalls = session.openCalls.filter((key) => key in entities)
  return { ...session, entities, turns, openCalls, totals, revision: session.revision + 1 }
}

/** The session without the prompt `key` this page showed for `promptId`,
 * keeping what arrived after it. A turn the prompt still holds ends at `now`. */
export function withoutPrompt(session: ChatSession, key: string, promptId: string, now: number | null): ChatSession | null {
  const ours = session.turn?.promptId === promptId
  const turns = turnsWithout(session.turns, key, ours ? now : undefined)
  if (turns === null) return null
  const entities = { ...session.entities }
  delete entities[key]
  return { ...session, entities, turns, turn: ours ? null : session.turn, revision: session.revision + 1 }
}

/** The stored message a message item's key names: `<role>:<id>`, or `thought:<id>:thought:<n>`
 * for a run of its thinking. */
function storedMessage(key: string): string {
  const id = key.slice(key.indexOf(":") + 1)
  const thought = id.indexOf(THOUGHT_INFIX)
  return thought === -1 ? id : id.slice(0, thought)
}

function blockText(block: ContentBlock): string {
  switch (block.type) {
    case "text":
      return block.text
    case "resource_link":
      return `@${block.name}`
    case "image":
      return "[image]"
    default:
      return ""
  }
}

/**
 * Applies `events` in order, as they happened at `now`: null for events a
 * load replays, whose times nobody knows. Each call copies what it writes
 * once and replaces only the items that changed, so a batch of chunks costs
 * one copy and React re-renders only those items. A reset starts a replay,
 * which runs until the session is ready.
 */
export function reduce(session: ChatSession, events: readonly ChatEvent[], now: number | null = null): ChatSession {
  let draft = draftOf(session, now, now)
  for (const event of events) {
    if (event.type === "reset") draft = draftOf(clearedSession(settled(draft)), null, now)
    else apply(draft, event)
  }
  return settled(draft)
}

/** Who wrote the stored message `messageId`, where the thinking just before
 * its text said: only the first chunk of a message names its writer. */
function writerOf(draft: Draft, messageId: string): Attribution {
  const items = lastTurn(draft.turns.done())?.items ?? []
  for (let index = items.length - 1; index >= 0; index--) {
    const item = draft.entities[items[index]]
    if (item.type !== "message" || item.role !== "thought" || storedMessage(item.key) !== messageId) return {}
    if (item.model !== undefined) return { model: item.model, ...(item.thinking === undefined ? {} : { thinking: item.thinking }) }
  }
  return {}
}

function appendText(draft: Draft, role: Role, messageId: string | null, text: string, media: MediaItem[], by: Attribution, commission: string | null = null) {
  if (text === "" && media.length === 0) {
    return
  }
  const reported = commission === null ? {} : { commission }
  const last = messageId === null ? draft.entities[lastKey(draft.turns.done()) ?? ""] : undefined
  const key =
    messageId === null
      ? last?.type === "message" && last.role === role
        ? last.key
        : mint(draft, role)
      : `${role}:${messageId}`
  const message = draft.entities[key] as MessageItem | undefined
  if (message === undefined) {
    const writer = role === "agent" && messageId !== null && by.model === undefined ? writerOf(draft, messageId) : by
    put(draft, { type: "message", key, role, text, ...(media.length ? { media } : {}), ...(role === "user" ? reported : writer) })
    return
  }
  const merged = media.length ? { media: [...new Map([...(message.media ?? []), ...media].map(item => [mediaKey(item), item])).values()] } : {}
  put(draft, message.local === "pending" || message.local === "accepted"
    ? { ...message, local: "echoed", text, ...merged }
    : { ...message, text: message.text + text, ...merged, ...(role === "user" ? reported : by) })
}

function finishThought(draft: Draft, item: MessageItem, durationMs?: number) {
  if (item.durationMs !== undefined) return
  if (item.text.trim() === "") return removeItem(draft, item.key)
  const { thinkingProgress: _progress, ...thought } = item
  put(draft, durationMs === undefined ? { ...thought, thinkingProgress: "done" } : { ...thought, durationMs })
}

export function finishOpenThoughts(draft: Draft) {
  for (const key of lastTurn(draft.turns.done())?.items ?? []) {
    const item = draft.entities[key]
    if (item.type === "message" && item.thinkingProgress && item.thinkingProgress !== "done") finishThought(draft, item)
  }
}

function updateThought(draft: Draft, messageId: string, meta: unknown) {
  const progress = thinkingProgress(meta)
  if (progress === null) return
  const key = `thought:${messageId}`
  const item = draft.entities[key] as MessageItem | undefined
  if (item?.durationMs !== undefined || item?.thinkingProgress === "done") return
  if (progress === "done") {
    if (item) finishThought(draft, item)
    return
  }
  if (draft.now === null) return
  const startedAt = item?.thinkingProgress?.startedAt ?? draft.now
  const thought: MessageItem = item ?? { type: "message", key, role: "thought", text: "", ...attribution(meta) }
  put(draft, { ...thought, thinkingProgress: { startedAt, ...progress } })
}

/** Shows every open call whose maker `ended` names as one the server never
 * settled, so no card spins after the turn or subagent whose end it missed. */
function unsettle(draft: Draft, ended: (subagentId: string | null) => boolean) {
  markOpen(draft, (item) => ended(item.call.subagentId), (run) => ({ ...run, execution: "unknown" }))
}

function usageOf(event: Extract<StructuredEvent, { type: "turnUsage" | "turnTotals" }>): UsageTotals {
  return {
    inputTokens: event.usage.input_tokens,
    outputTokens: event.usage.output_tokens,
    ...(event.usage.reasoning_output_tokens ? { reasoningTokens: event.usage.reasoning_output_tokens } : {}),
    cacheReadTokens: event.usage.cache_read_input_tokens,
    cacheWriteTokens: event.usage.cache_creation_input_tokens,
    costUsd: event.costUsd ?? 0,
    priced: event.costUsd === null ? 0 : 1,
    reports: 1,
  }
}

/** A run reports each model request it completes, which its turn and the
 * session add up. The run's item keeps the latest, which names its model. */
function reportUsage(draft: Draft, key: string, event: Extract<StructuredEvent, { type: "turnUsage" }>) {
  put(draft, { type: "usage", key, event })
  draft.session.totals = addUsage(draft.session.totals, draft.turns.addUsage(key, usageOf(event)))
}

function hostsDecisions(item: ChatItem): boolean {
  if (item.type === "message") return item.role !== "thought"
  if (item.type === "notice") return !item.observation
  return item.type === "tool" || item.type === "compaction" || item.type === "task"
}

function lastDecisionHost(draft: Draft) {
  const turns = draft.turns.done()
  for (let i = turns.order.length - 1; i >= 0; i--) {
    const turn = turns.byId[turns.order[i]]
    for (let j = turn.items.length - 1; j >= 0; j--) {
      const item = draft.entities[turn.items[j]]
      if (hostsDecisions(item)) return item
    }
    if (turn.prompt !== null) return draft.entities[turn.prompt]
  }
}

function placeDecision(draft: Draft, event: DecisionEvent) {
  const { anchor, feature } = event
  const waits = draft.session.decisionWaits
  let host: ChatItem | undefined
  if ("tool" in anchor) {
    const root = nestedChild(draft.entities, anchor.tool)?.root
    host = (root && tool(draft, root)) || tool(draft, anchor.tool)
    if (!host && event.type !== "decision") return
  } else {
    host = draft.entities[waits?.[feature] ?? ""] ?? lastDecisionHost(draft)
  }
  const held = host?.decisions ?? []
  const decisions = recordDecision(held, event, draft.now)
  if (decisions === held) return
  host ??= { type: "decision", key: mint(draft, "decision") }
  put(draft, { ...host, decisions })
  if ("history" in anchor) {
    if (event.type === "decision_pending") draft.session.decisionWaits = { ...waits, [feature]: host.key }
    else if (waits && Object.hasOwn(waits, feature)) {
      const { [feature]: _finished, ...rest } = waits
      draft.session.decisionWaits = rest
    }
  }
}

function structured(draft: Draft, notification: StructuredNotification) {
  const { event, runId } = notification
  const turnKey = String(runId ?? draft.session.turn?.promptId ?? "replay")
  if ("deferred" in event) {
    put(draft, { type: "deferred-event", key: `event:${notification.eventId ?? event.handle}`, notification })
    return
  }
  switch (event.type) {
    case "shellOutput":
      applyTool(draft, event.toolCallId, defined({ tail: event.tail, printedLines: event.lines }), false)
      return
    case "taskOutput": {
      const { type: _type, ...output } = event
      draft.session.taskOutputs = withTaskOutput(draft.session.taskOutputs, output)
      return
    }
    case "tool_annotation":
      applyTool(draft, event.id, { structured: { annotation: event.annotation } }, false)
      return
    case "turnUsage":
      reportUsage(draft, `usage:${turnKey}`, event)
      return
    case "turnTotals": {
      const delta = draft.turns.replay(`user:${event.messageId}`, { usage: usageOf(event), durationMs: event.durationMs, model: event.model })
      draft.session.totals = addUsage(draft.session.totals, delta)
      return
    }
    case "thinkingDuration": {
      const ended = thoughtsOf(draft, event.messageId).at(-1)
      if (ended !== undefined) finishThought(draft, ended, event.durationMs)
      return
    }
    case "stream_reset":
    case "retry":
      finishOpenThoughts(draft)
      return
    case "compacting":
    case "compaction_done":
      put(draft, { type: "compaction", key: `compaction:${turnKey}`, complete: event.type === "compaction_done" })
      return
    case "decision":
    case "decision_pending":
    case "decision_settled":
      placeDecision(draft, event)
      return
    case "batch_progress":
    case "code_progress": {
      const nested = tool(draft, event.id) === undefined ? nestedChild(draft.entities, event.id) : null
      const rowId = nested?.root ?? event.id
      const item = tool(draft, rowId)
      if (item !== undefined && !isOpen(item.call.execution)) return
      if (event.index >= MAX_PROGRESS_ENTRIES) {
        applyTool(draft, rowId, { structured: { annotation: "Additional live calls omitted. The completed output includes the full result." } }, false)
        return
      }
      const path = nested === null ? [] : childPath(rowId, event.id)
      const output = withProgress(item?.call.structured?.output, path, event)
      if (output === null) return
      const status = event.type === "batch_progress" ? event.entry.status : event.call.status
      const settledChild = SETTLED_CHILDREN.has(status) ? childCallId(event.id, event.index) : null
      const tails = settledChild === null ? undefined : withoutChild(item?.call.childTails, settledChild)
      const lines = settledChild === null ? undefined : withoutChild(item?.call.childLines, settledChild)
      applyTool(draft, rowId, { structured: { output }, ...defined({ childTails: tails, childLines: lines }) }, false)
      return
    }
    case "notice":
      put(draft, { type: "notice", key: `notice:${event.slot ?? notification.eventId}`, text: event.text, tone: event.tone, observation: event.observation })
      return
  }
}

type Progress = Extract<StructuredEvent, { type: "batch_progress" | "code_progress" }>
type NestedOutput = BatchEntry["output"]

/** `output` with `progress` applied to the call `path` leads down to, or null
 * where it would move a settled call back or no such call is known yet. */
function withProgress(output: ToolOutput | DeferredOutput | undefined, path: readonly number[], progress: Progress): ToolOutput | null {
  const [index, ...rest] = path
  if (index === undefined) return progressed(output, progress)
  if (output && "Batch" in output) {
    const entry = output.Batch.entries[index]
    const inner = entry && withProgress(entry.output as ToolOutput | undefined, rest, progress)
    return inner ? { Batch: { ...output.Batch, entries: output.Batch.entries.with(index, { ...entry, output: inner as NestedOutput }) } } : null
  }
  if (output && "Code" in output) {
    const calls = output.Code.calls ?? []
    const hosted = calls[index]?.hosted
    const inner = hosted && withProgress(hosted.output as ToolOutput | undefined, rest, progress)
    return inner ? { Code: { ...output.Code, calls: calls.with(index, { ...calls[index], hosted: { ...hosted, output: inner as NestedOutput } }) } } : null
  }
  return null
}

/** The output of the batch or snippet `output` with the call `progress` names started or settled. */
function progressed(output: ToolOutput | DeferredOutput | undefined, progress: Progress): ToolOutput | null {
  const status = progress.type === "batch_progress" ? progress.entry.status : progress.call.status
  const backwards = (previous: { status: string } | undefined) => previous !== undefined && SETTLED_CHILDREN.has(previous.status) && !SETTLED_CHILDREN.has(status)
  if (progress.type === "batch_progress") {
    const entries = output && "Batch" in output ? output.Batch.entries.slice() : []
    if (backwards(entries[progress.index])) return null
    entries[progress.index] = progress.entry
    return { Batch: { entries, text: "" } }
  }
  const code = output && "Code" in output ? output.Code : { code: "", outcome: { status: "running" as const } }
  const calls = code.calls?.slice() ?? []
  if (backwards(calls[progress.index])) return null
  calls[progress.index] = progress.call
  return { Code: { ...code, calls } }
}

/** `byChild` without what it holds of the call `id`, or undefined where it holds none of it. */
function withoutChild<T>(byChild: Readonly<Record<string, T>> | undefined, id: string): Readonly<Record<string, T>> | undefined {
  if (byChild === undefined || !Object.hasOwn(byChild, id)) return undefined
  const { [id]: _settled, ...rest } = byChild
  return rest
}

/** A child that ended, with nothing left that waits on it running. */
function settledChild(row: Subagent): Subagent {
  const { stopping: _stopping, queuedGuidance: _queued, backgrounding: _backgrounding, ...settled } = row
  return settled
}

/** The runs of thinking the stored message `messageId` holds, found in the latest turn that has any. */
function thoughtsOf(draft: Draft, messageId: string): MessageItem[] {
  const turns = draft.turns.done()
  for (let index = turns.order.length - 1; index >= 0; index--) {
    const found = turns.byId[turns.order[index]].items.flatMap((key) => {
      const item = draft.entities[key]
      return item.type === "message" && item.role === "thought" && storedMessage(key) === messageId ? [item] : []
    })
    if (found.length > 0) return found
  }
  return []
}

/** Whether `event` ends a turn other than the one under way. */
function endsAnother(session: ChatSession, event: ChatEvent): boolean {
  return event.type === "turn-ended" && session.turn !== null && event.promptId !== null && session.turn.promptId !== event.promptId
}

function apply(draft: Draft, event: Exclude<ChatEvent, { type: "reset" }>) {
  const { session } = draft
  if (endsAnother(session, event)) return
  session.prefill = prefillAfter(session.prefill, event)
  switch (event.type) {
    case "background-task": {
      const key = `task:${event.report.taskId}`
      const previous = draft.entities[key]
      put(draft, { type: "task", key, task: { ...(previous?.type === "task" ? previous.task : {}), ...event.report } })
      if (event.report.state !== undefined && !ACTIVE_TASKS.has(event.report.state)) {
        draft.session.taskOutputs = withoutTaskOutput(draft.session.taskOutputs, event.report.taskId)
      }
      return
    }
    case "structured":
      structured(draft, event.notification)
      return
    case "update": {
      const update = event.update
      switch (update.sessionUpdate) {
        case "user_message_chunk":
        case "agent_message_chunk":
        case "agent_thought_chunk":
          if (update.sessionUpdate === "agent_thought_chunk" && update.messageId && update.content.type === "text" && update.content.text === "") {
            return updateThought(draft, update.messageId, update._meta)
          }
          appendText(
            draft,
            CHUNK_ROLES[update.sessionUpdate],
            update.messageId ?? null,
            blockText(update.content),
            update.sessionUpdate === "user_message_chunk" ? promptMedia(update.content, update._meta) : [],
            attribution(update._meta),
            update.sessionUpdate === "user_message_chunk" ? peerCommission(update._meta) : null
          )
          return
        case "tool_call":
        case "tool_call_update": {
          const { detail, said } = callFields(update, update._meta)
          applyTool(draft, update.toolCallId, detail, update.sessionUpdate === "tool_call", said)
          return
        }
        case "plan":
          session.plan = update.entries
          return
        case "config_option_update":
          session.configOptions = update.configOptions
          session.configOmitted = omittedCount(update._meta)
          return
        case "current_mode_update":
          session.configOptions = session.configOptions.map((option) =>
            option.id === "mode" && option.type === "select"
              ? { ...option, currentValue: update.currentModeId }
              : option
          )
          session.inForce = modeInForce(update._meta)
          return
        case "session_info_update":
          if (update.title) {
            session.title = update.title
          }
          return
        case "usage_update":
          session.usage = { used: update.used, size: update.size }
          return
        case "compaction_update":
          if (transcriptSeam(update._meta)) put(draft, { type: "compaction", key: `compaction:${update.compactionId}`, complete: true })
          return
        default:
          return
      }
    }
    case "prompt-sent": {
      const media = event.content?.flatMap(block => promptMedia(block)) ?? []
      session.turn = { promptId: event.promptId }
      session.interrupted = null
      put(draft, {
        type: "message",
        key: event.messageId ? `user:${event.messageId}` : `prompt:${event.promptId}`,
        role: "user",
        local: "pending",
        text: event.text,
        ...(media.length ? { media } : {}),
      })
      return
    }
    case "turn-started":
      session.turn = { promptId: event.promptId }
      session.interrupted = null
      draft.turns.run(draft.now)
      return
    case "stop-requested":
      if (session.turn !== null) session.turn = { ...session.turn, stopping: true }
      markOpen(draft, () => true, (run) => ({ ...run, execution: "cancelling" }))
      return
    case "stop-refused":
      if (session.turn !== null) session.turn = { promptId: session.turn.promptId }
      markOpen(draft, (item) => item.call.execution === "cancelling", (run) => ({ ...run, execution: executionOf(run.wire) }))
      return
    case "turn-ended": {
      finishOpenThoughts(draft)
      // A normal send is answered without echoing its prompt to the sender.
      if (event.error === null && session.turn?.promptId === event.promptId) {
        const prompt = draft.entities[lastTurn(draft.turns.done())?.prompt ?? ""]
        if (prompt?.type === "message" && prompt.local === "pending") put(draft, { ...prompt, local: "accepted" })
      }
      session.turn = null
      for (const ask of session.asks) {
        const item = draft.entities[`ask:${ask.requestId}`]
        if (item?.type === "ask" && !isDeferred(ask)) put(draft, { ...item, settled: true })
      }
      session.asks = session.asks.filter(isDeferred)
      const working = new Set(session.subagents.filter((row) => row.state === "working").map((row) => row.id))
      unsettle(draft, (subagentId) => subagentId === null || !working.has(subagentId))
      if (event.error !== null) notice(draft, event.error, "error", { signInRefused: event.signInRefused, limitRefused: event.limitRefused })
      else if (event.stopReason === "cancelled") notice(draft, STOPPED_TEXT, "stopped")
      draft.turns.end(event.error !== null || event.stopReason === "refusal" ? "failed" : event.stopReason === "cancelled" ? "cancelled" : "finished", draft.now)
      return
    }
    case "ask": {
      const previous = session.asks.find((ask) => ask.requestId === event.ask.requestId)
      const ask = event.ask.kind === "permission" && previous?.kind === "permission" && previous.policyDenied !== undefined
        ? { ...event.ask, policyDenied: previous.policyDenied }
        : event.ask
      session.asks = [...session.asks.filter((pending) => pending.requestId !== ask.requestId), ask]
      if (ask.childSessionId === undefined) put(draft, { type: "ask", key: `ask:${ask.requestId}`, ask, settled: false })
      return
    }
    case "ask-settled": {
      session.asks = session.asks.filter((ask) => ask.requestId !== event.requestId)
      const item = draft.entities[`ask:${event.requestId}`]
      if (item?.type === "ask") put(draft, { ...item, settled: true, ...(event.answer === undefined ? {} : { answer: event.answer }) })
      return
    }
    case "ask-refused": {
      const item = draft.entities[`ask:${event.requestId}`]
      if (item?.type !== "ask") return
      const ask = event.kind === "policy_denied" && item.ask.kind === "permission"
        ? { ...item.ask, policyDenied: event.message }
        : item.ask
      session.asks = [...session.asks.filter((pending) => pending.requestId !== event.requestId), ask]
      put(draft, { ...item, ask, settled: false })
      put(draft, { type: "notice", key: `ask-refused:${event.requestId}`, text: event.message })
      return
    }
    case "subagent": {
      const { report } = event
      const known = session.subagents.find((row) => row.id === report.subagentId)
      const row: Subagent = {
        ...(report.state === undefined || report.state === "working" ? known : known && settledChild(known)),
        id: report.subagentId,
        label: report.label ?? known?.label ?? report.subagentId,
        state: report.state ?? known?.state ?? "working",
        tokens: report.tokens ?? known?.tokens ?? null,
        activity: report.activity ?? known?.activity ?? null,
        error: report.error ?? known?.error ?? null,
        ...defined({
          output: report.output, model: report.model, durationMs: report.durationMs, toolCalls: report.toolCalls, promptId: report.promptId,
          childSessionId: report.childSessionId, parentToolCallId: report.parentToolCallId, parentSessionId: report.parentSessionId, prompt: report.prompt, thinking: report.thinking,
          startedAt: report.startedAt ?? known?.startedAt ?? (draft.now === null ? undefined : draft.now - (report.durationMs ?? 0)),
        }),
      }
      session.subagents = known
        ? session.subagents.map((existing) => (existing === known ? row : existing))
        : [...session.subagents, row]
      if (row.state !== "working") {
        unsettle(draft, (subagentId) => subagentId === row.id)
      }
      return
    }
    case "config":
      session.configOptions = event.configOptions
      session.configOmitted = event.omitted
      return
    case "ready":
      session.readiness = "ready"
      session.blockedBy = null
      draft.now = draft.live
      return
    case "closed":
      finishOpenThoughts(draft)
      session.readiness = "closed"
      session.closedFor = event.worktree
      session.interrupted = null
      return
    case "child-page":
    case "guidance-unread": {
      const taskId = event.type === "child-page" ? event.subagentId : event.taskId
      if (event.type === "child-page" && (!event.page.unreadGuidance || event.page.taskId !== taskId || event.read.run)) return
      const label = session.subagents.find((row) => row.id === taskId)?.label || taskId
      put(draft, { type: "notice", key: `guidance-unread:${taskId}`, text: unreadGuidanceText(label), tone: "warning" })
      return
    }
    case "notice":
      notice(draft, event.text, event.ended)
      return
    case "mode-in-force":
      session.inForce = event.mode
      return
    case "interruption":
      session.interrupted = event.open ? (event.told ?? session.interrupted) : null
      return
    case "interruption-ended":
      session.interrupted = null
      return
  }
}
