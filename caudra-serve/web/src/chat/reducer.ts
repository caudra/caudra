import type {
  ContentBlock,
  ToolCall,
  ToolCallUpdate,
} from "@agentclientprotocol/sdk"

import { caudraMeta, omittedCount } from "@/acp/meta"
import { structuredTool, type StructuredNotification } from "@/acp/structured"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { mediaKey, promptMedia, type MediaItem } from "@/media/model"
import type {
  ChatEvent,
  ChatItem,
  ChatSession,
  MessageItem,
  Role,
  ToolCallState,
  ToolCardStatus,
  ToolItem,
} from "@/chat/types"

const STOPPED_TEXT = "Stopped."
export const UNSHOWN_TEXT = "Part of this turn was too long to show in the browser."
export const NOT_FOLLOWED_TEXT =
  "This shows what the session stored when it opened here: the server follows as many sessions as it can, so this one does not update as it runs."
const UNSETTLED: ReadonlySet<ToolCardStatus> = new Set(["pending", "in_progress"])
const STATUS_ORDER: Record<ToolCardStatus, number> = { pending: 0, in_progress: 1, completed: 2, failed: 2, interrupted: 2 }
const MAX_PROGRESS_ENTRIES = 1024
const SETTLED_CHILDREN = new Set(["Success", "Error", "Stopped", "success", "error"])
const THOUGHT_INFIX = ":thought:"
const CHUNK_ROLES = {
  user_message_chunk: "user",
  agent_message_chunk: "agent",
  agent_thought_chunk: "thought",
} as const satisfies Record<string, Role>

export function emptySession(id: string, cwd: string | null, node: NodeId = SELF_NODE): ChatSession {
  return {
    id,
    node,
    cwd,
    missing: false,
    catchingUp: false,
    readiness: "loading",
    heldBy: null,
    released: false,
    failure: null,
    closedFor: null,
    interrupted: null,
    title: null,
    items: [],
    positions: {},
    plan: [],
    configOptions: [],
    configOmitted: null,
    turn: null,
    asks: [],
    subagents: [],
    usage: null,
  }
}

/** What a session shows once a reload or another tab attaches: the same
 * session, with its transcript and live state to be fetched again. */
export function clearedSession(session: ChatSession): ChatSession {
  return {
    ...emptySession(session.id, session.cwd, session.node),
    instance: session.instance,
    title: session.title,
    configOptions: session.configOptions,
    configOmitted: session.configOmitted,
    readiness: session.readiness,
    heldBy: session.heldBy,
    interrupted: session.interrupted,
    released: session.released,
  }
}

/** The stored message a message item's key names: `<role>:<id>`, or `thought:<id>:thought:<n>`
 * for a run of its thinking. */
function storedMessage(key: string): string {
  const id = key.slice(key.indexOf(":") + 1)
  const thought = id.indexOf(THOUGHT_INFIX)
  return thought === -1 ? id : id.slice(0, thought)
}

/** Empties the messages storage now holds, keeping their places, so the stored chunks that follow
 * show each once. */
function retire(session: ChatSession, messageIds: readonly string[]) {
  const retired = new Set(messageIds)
  session.items.forEach((item, position) => {
    if (item.type === "message" && retired.has(storedMessage(item.key))) {
      session.items[position] = { ...item, text: "", ...(item.media ? { media: [] } : {}) }
    }
  })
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
 * Applies `events` in order. Each call copies the item list once and
 * replaces only the items that changed, so a batch of chunks costs one copy
 * and React re-renders only those items.
 */
export function reduce(session: ChatSession, events: readonly ChatEvent[]): ChatSession {
  let next: ChatSession = {
    ...session,
    items: session.items.slice(),
    positions: { ...session.positions },
  }
  for (const event of events) {
    if (event.type === "reset") {
      next = clearedSession(next)
    } else {
      apply(next, event)
    }
  }
  return next
}

function push(session: ChatSession, item: ChatItem) {
  session.positions[item.key] = session.items.length
  session.items.push(item)
}

function upsert(session: ChatSession, item: ChatItem) {
  const position = session.positions[item.key]
  if (position === undefined) push(session, item)
  else session.items[position] = item
}

function appendText(session: ChatSession, role: Role, messageId: string | null, text: string, media: MediaItem[] = []) {
  if (text === "" && media.length === 0) {
    return
  }
  const last = session.items.at(-1)
  const key =
    messageId === null
      ? last?.type === "message" && last.role === role
        ? last.key
        : `${role}:${session.items.length}`
      : `${role}:${messageId}`
  const position = session.positions[key]
  if (position === undefined) {
    push(session, { type: "message", key, role, text, ...(media.length ? { media } : {}) })
    return
  }
  const message = session.items[position] as MessageItem
  const merged = media.length ? { media: [...new Map([...(message.media ?? []), ...media].map(item => [mediaKey(item), item])).values()] } : {}
  session.items[position] = message.local === "pending"
    ? { ...message, local: "echoed", text, ...merged }
    : { ...message, text: message.text + text, ...merged }
}

function defined<T extends object>(fields: T): Partial<T> {
  return Object.fromEntries(
    Object.entries(fields).filter(([, value]) => value !== undefined && value !== null)
  ) as Partial<T>
}

function callFields(update: ToolCall | ToolCallUpdate, meta: unknown): Partial<ToolCallState> {
  const caudra = caudraMeta(meta)
  return defined({
    structured: structuredTool(meta),
    title: update.title ?? undefined,
    kind: update.kind ?? undefined,
    status: update.status ?? undefined,
    content: update.content ?? undefined,
    rawInput: update.rawInput,
    rawOutput: update.rawOutput,
    toolName: caudra.toolName ?? update.name ?? undefined,
    subagentId: caudra.subagentId ?? undefined,
  })
}

const UNANNOUNCED: ToolCallState = {
  title: "",
  toolName: null,
  kind: null,
  status: "pending",
  content: [],
  rawInput: undefined,
  rawOutput: undefined,
  subagentId: null,
}

/**
 * A `tool_call` names a call, and each `tool_call_update` moves it on. An
 * update can overtake its call, as when a session attaches mid-turn, so an
 * unknown id gets a card from the update, and the call arriving later sits
 * under what the updates already set.
 */
function applyTool(
  session: ChatSession,
  id: string,
  fields: Partial<ToolCallState>,
  announces: boolean
) {
  const key = `tool:${id}`
  const position = session.positions[key]
  if (position === undefined) {
    push(session, {
      type: "tool",
      key,
      id,
      early: announces ? null : fields,
      call: { ...UNANNOUNCED, ...fields },
    })
    return
  }
  const item = session.items[position] as ToolItem
  if (fields.status && STATUS_ORDER[fields.status] < STATUS_ORDER[item.call.status]) {
    fields = { ...fields, status: item.call.status }
  }
  if (fields.structured) fields = { ...fields, structured: { ...item.call.structured, ...fields.structured } }
  session.items[position] =
    announces && item.early !== null
      ? { ...item, early: null, call: { ...UNANNOUNCED, ...fields, ...item.early, structured: fields.structured ?? item.early.structured } }
      : {
          ...item,
          early: item.early === null ? null : { ...item.early, ...fields },
          call: { ...item.call, ...fields },
        }
}

function structured(session: ChatSession, notification: StructuredNotification) {
  const { event, runId } = notification
  const turnKey = String(runId ?? session.turn?.promptId ?? "replay")
  if ("deferred" in event) {
    upsert(session, { type: "deferred-event", key: `event:${notification.eventId ?? event.handle}`, notification })
    return
  }
  switch (event.type) {
    case "shellOutput":
      applyTool(session, event.toolCallId, { tail: event.tail }, false)
      return
    case "tool_annotation":
      applyTool(session, event.id, { structured: { annotation: event.annotation } }, false)
      return
    case "turnUsage": {
      const key = `usage:${turnKey}`
      const previous = session.positions[key]
      if (previous !== undefined) {
        session.items.splice(previous, 1)
        for (let index = previous; index < session.items.length; index++) session.positions[session.items[index].key] = index
      }
      push(session, { type: "usage", key, event })
      return
    }
    case "thinkingDuration":
      session.items.forEach((item, index) => {
        if (item.type === "message" && item.role === "thought" && storedMessage(item.key) === event.messageId) {
          session.items[index] = { ...item, durationMs: event.durationMs }
        }
      })
      return
    case "compacting":
    case "compaction_done":
      upsert(session, { type: "compaction", key: `compaction:${turnKey}`, complete: event.type === "compaction_done" })
      return
    case "decision":
    case "decision_pending":
    case "decision_settled": {
      if (!("tool" in event.anchor)) return
      const item = session.items[session.positions[`tool:${event.anchor.tool}`]]
      const decisions = item?.type === "tool" ? item.call.decisions ?? [] : []
      const next = decisions.filter((decision) => decision.feature !== event.feature)
      if (event.type !== "decision_settled") next.push(event)
      else next.push(...decisions.filter((decision) => decision.feature === event.feature && decision.type === "decision"))
      applyTool(session, event.anchor.tool, { decisions: next }, false)
      return
    }
    case "batch_progress":
    case "code_progress": {
      const item = session.items[session.positions[`tool:${event.id}`]]
      if (item?.type === "tool" && !UNSETTLED.has(item.call.status)) return
      if (event.index >= MAX_PROGRESS_ENTRIES) {
        applyTool(session, event.id, { structured: { annotation: "Additional live calls omitted. The completed output includes the full result." } }, false)
        return
      }
      const output = item?.type === "tool" ? item.call.structured?.output : undefined
      if (event.type === "batch_progress") {
        const entries = output && "Batch" in output ? output.Batch.entries.slice() : []
        if (entries[event.index] && SETTLED_CHILDREN.has(entries[event.index].status) && !SETTLED_CHILDREN.has(event.entry.status)) return
        entries[event.index] = event.entry
        applyTool(session, event.id, { structured: { output: { Batch: { entries, text: "" } } } }, false)
      } else {
        const code = output && "Code" in output ? output.Code : { code: "", outcome: { status: "running" as const } }
        const calls = code.calls?.slice() ?? []
        if (calls[event.index] && SETTLED_CHILDREN.has(calls[event.index].status) && !SETTLED_CHILDREN.has(event.call.status)) return
        calls[event.index] = event.call
        applyTool(session, event.id, { structured: { output: { Code: { ...code, calls } } } }, false)
      }
      return
    }
    case "task_guidance_queued":
      upsert(session, { type: "notice", key: `guidance:${event.task_id}:${event.id}`, text: `Guidance queued for ${event.task_id}.` })
      return
  }
}

/** Shows every call still pending or running whose maker `ended` names as
 * interrupted, so no card spins after the turn or subagent whose end it
 * missed. */
function interruptTools(session: ChatSession, ended: (subagentId: string | null) => boolean) {
  session.items.forEach((item, position) => {
    if (item.type === "tool" && UNSETTLED.has(item.call.status) && ended(item.call.subagentId)) {
      session.items[position] = { ...item, call: { ...item.call, status: "interrupted" } }
    }
  })
}

function apply(session: ChatSession, event: Exclude<ChatEvent, { type: "reset" }>) {
  switch (event.type) {
    case "background-task": {
      const key = `task:${event.report.taskId}`
      const previous = session.items[session.positions[key]]
      upsert(session, { type: "task", key, task: { ...(previous?.type === "task" ? previous.task : {}), ...event.report } })
      return
    }
    case "structured":
      structured(session, event.notification)
      return
    case "update": {
      const update = event.update
      switch (update.sessionUpdate) {
        case "user_message_chunk":
        case "agent_message_chunk":
        case "agent_thought_chunk":
          appendText(
            session,
            CHUNK_ROLES[update.sessionUpdate],
            update.messageId ?? null,
            blockText(update.content),
            update.sessionUpdate === "user_message_chunk" ? promptMedia(update.content, update._meta) : []
          )
          return
        case "tool_call":
          applyTool(session, update.toolCallId, callFields(update, update._meta), true)
          return
        case "tool_call_update":
          applyTool(session, update.toolCallId, callFields(update, update._meta), false)
          return
        case "plan":
          session.plan = update.entries
          upsert(session, { type: "plan", key: `plan:${session.turn?.promptId ?? "session"}`, entries: update.entries })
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
          return
        case "session_info_update":
          if (update.title) {
            session.title = update.title
          }
          return
        case "usage_update":
          session.usage = { used: update.used, size: update.size }
          return
        default:
          return
      }
    }
    case "prompt-sent": {
      const media = event.content?.flatMap(block => promptMedia(block)) ?? []
      push(session, {
        type: "message",
        key: event.messageId ? `user:${event.messageId}` : `prompt:${event.promptId}`,
        role: "user",
        local: "pending",
        text: event.text,
        ...(media.length ? { media } : {}),
      })
      if (!event.steer) {
        session.turn = { promptId: event.promptId }
        session.interrupted = null
      }
      return
    }
    case "turn-started":
      session.turn = { promptId: event.promptId }
      session.interrupted = null
      return
    case "turn-ended": {
      if (session.turn !== null && event.promptId !== null && session.turn.promptId !== event.promptId) {
        return
      }
      session.turn = null
      session.asks = []
      session.items.forEach((item, index) => {
        if (item.type === "ask" && !item.settled) session.items[index] = { ...item, settled: true }
      })
      const working = new Set(session.subagents.filter((row) => row.state === "working").map((row) => row.id))
      interruptTools(session, (subagentId) => subagentId === null || !working.has(subagentId))
      if (event.error !== null) {
        push(session, { type: "notice", key: `notice:${session.items.length}`, text: event.error })
      } else if (event.stopReason === "cancelled") {
        push(session, { type: "notice", key: `notice:${session.items.length}`, text: STOPPED_TEXT })
      }
      return
    }
    case "ask":
      session.asks = [...session.asks.filter((ask) => ask.requestId !== event.ask.requestId), event.ask]
      upsert(session, { type: "ask", key: `ask:${event.ask.requestId}`, ask: event.ask, settled: false })
      return
    case "ask-settled": {
      session.asks = session.asks.filter((ask) => ask.requestId !== event.requestId)
      const item = session.items[session.positions[`ask:${event.requestId}`]]
      if (item?.type === "ask") upsert(session, { ...item, settled: true })
      return
    }
    case "ask-refused": {
      const item = session.items[session.positions[`ask:${event.requestId}`]]
      if (item?.type !== "ask") return
      session.asks = [...session.asks.filter((ask) => ask.requestId !== event.requestId), item.ask]
      upsert(session, { ...item, settled: false })
      upsert(session, { type: "notice", key: `ask-refused:${event.requestId}`, text: event.message })
      return
    }
    case "subagent": {
      const { report } = event
      const known = session.subagents.find((row) => row.id === report.subagentId)
      const row = {
        ...known,
        id: report.subagentId,
        label: report.label ?? known?.label ?? report.subagentId,
        state: report.state ?? known?.state ?? "working",
        tokens: report.tokens ?? known?.tokens ?? null,
        activity: report.activity ?? known?.activity ?? null,
        error: report.error ?? known?.error ?? null,
        ...defined({ output: report.output, model: report.model, durationMs: report.durationMs, toolCalls: report.toolCalls, promptId: report.promptId }),
      }
      session.subagents = known
        ? session.subagents.map((existing) => (existing === known ? row : existing))
        : [...session.subagents, row]
      upsert(session, { type: "subagent", key: `subagent:${row.id}`, subagent: row })
      if (row.state !== "working") {
        interruptTools(session, (subagentId) => subagentId === row.id)
      }
      return
    }
    case "config":
      session.configOptions = event.configOptions
      session.configOmitted = event.omitted
      return
    case "ready":
      session.readiness = "ready"
      session.heldBy = null
      session.released = false
      return
    case "closed":
      session.readiness = "closed"
      session.closedFor = event.worktree
      session.interrupted = null
      return
    case "held":
      session.readiness = "held"
      session.heldBy = {
        ...event.holder,
        takeOver: event.holder.takeOver ?? (event.holder.pid !== null && session.heldBy?.pid === event.holder.pid && session.heldBy.takeOver),
      }
      session.interrupted = null
      session.released = false
      return
    case "retire":
      retire(session, event.messageIds)
      return
    case "released":
      session.released = true
      return
    case "notice":
      push(session, { type: "notice", key: `notice:${session.items.length}`, text: event.text })
      return
    case "interruption":
      session.interrupted = event.open ? (event.told ?? session.interrupted) : null
      return
    case "interruption-ended":
      session.interrupted = null
      return
  }
}
