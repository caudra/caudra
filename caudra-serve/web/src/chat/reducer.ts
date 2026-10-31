import type {
  ContentBlock,
  ToolCall,
  ToolCallUpdate,
} from "@agentclientprotocol/sdk"

import { caudraMeta, omittedCount } from "@/acp/meta"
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
const THOUGHT_INFIX = ":thought:"
const CHUNK_ROLES = {
  user_message_chunk: "user",
  agent_message_chunk: "agent",
  agent_thought_chunk: "thought",
} as const satisfies Record<string, Role>

export function emptySession(id: string, cwd: string | null): ChatSession {
  return {
    id,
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
    ...emptySession(session.id, session.cwd),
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
    if (item.type === "message" && item.text !== "" && retired.has(storedMessage(item.key))) {
      session.items[position] = { ...item, text: "" }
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

function appendText(session: ChatSession, role: Role, messageId: string | null, text: string) {
  if (text === "") {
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
    push(session, { type: "message", key, role, text })
    return
  }
  const message = session.items[position] as MessageItem
  session.items[position] = { ...message, text: message.text + text }
}

function defined<T extends object>(fields: T): Partial<T> {
  return Object.fromEntries(
    Object.entries(fields).filter(([, value]) => value !== undefined && value !== null)
  ) as Partial<T>
}

function callFields(update: ToolCall | ToolCallUpdate, meta: unknown): Partial<ToolCallState> {
  const caudra = caudraMeta(meta)
  return defined({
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
  session.items[position] =
    announces && item.early !== null
      ? { ...item, early: null, call: { ...UNANNOUNCED, ...fields, ...item.early } }
      : {
          ...item,
          early: item.early === null ? null : { ...item.early, ...fields },
          call: { ...item.call, ...fields },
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
            blockText(update.content)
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
    case "prompt-sent":
      push(session, {
        type: "message",
        key: `prompt:${event.promptId}`,
        role: "user",
        text: event.text,
      })
      if (!event.steer) {
        session.turn = { promptId: event.promptId }
        session.interrupted = null
      }
      return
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
      return
    case "ask-settled":
      session.asks = session.asks.filter((ask) => ask.requestId !== event.requestId)
      return
    case "subagent": {
      const { report } = event
      const known = session.subagents.find((row) => row.id === report.subagentId)
      const row = {
        id: report.subagentId,
        label: report.label ?? known?.label ?? report.subagentId,
        state: report.state ?? known?.state ?? "working",
        tokens: report.tokens ?? known?.tokens ?? null,
        activity: report.activity ?? known?.activity ?? null,
        error: report.error ?? known?.error ?? null,
      }
      session.subagents = known
        ? session.subagents.map((existing) => (existing === known ? row : existing))
        : [...session.subagents, row]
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
