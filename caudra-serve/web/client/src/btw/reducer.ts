import type { BtwEnded, BtwStarted, BtwUpdate } from "@/acp/btw"
import { emptySession, reduce } from "@/chat/reducer"
import type { ChatEvent, ChatSession } from "@/chat/types"

export interface BtwExchange {
  key: string
  /** `null` for a question asked elsewhere before this tab heard it start. */
  question: string | null
  asideId: string | null
  /** Who asked it, for a question asked anywhere but this tab. */
  from?: string
  /** The run answering, which a stop names. */
  runId?: number
  /** The side conversation it continues. */
  threadId?: number
  /** The task it asks about, or none for the conversation. */
  taskId?: string
  /** It asks about a question form this page or the terminal shows. */
  clarifying?: boolean
  catchUp?: boolean
  answer: ChatSession
  outcome: "pending" | BtwEnded["outcome"]
  error?: string
}

export interface BtwThread {
  exchanges: BtwExchange[]
  /** The next question starts the side conversation again. */
  fresh: boolean
}

export type BtwAction =
  | { type: "asked"; key: string; question: string; taskId?: string; clarifying?: boolean; catchUp?: boolean }
  | { type: "accepted"; key: string; asideId: string; runId?: number }
  | { type: "refused"; key: string; error: string }
  | { type: "started"; started: BtwStarted }
  | { type: "update"; update: BtwUpdate; receivedAt?: number }
  | { type: "ended"; ended: BtwEnded; receivedAt?: number }
  | { type: "new-thread" }

/** A question that started before this tab heard of it. */
export const UNSEEN_QUESTION = "Asked before this tab joined"
/** Who asked a question the session's own terminal asked. */
export const TERMINAL_ASKER = "the terminal"
export { STOPPED_TEXT as BTW_STOPPED } from "@/chat/reducer"
/** Why a question typed while another is answered waits. */
/** What a catch-up shows until the server names it. */
export const CATCHUP_QUESTION = "Catch me up"
export const SIDE_FAILED = "The side question failed."
export const BTW_STILL_ANSWERING = "Still answering. Send this once it finishes."
export const EMPTY_THREAD: BtwThread = { exchanges: [], fresh: false }

export function btwRunning(thread: BtwThread): boolean {
  return thread.exchanges.some((exchange) => exchange.outcome === "pending")
}

/** The native run a stop names: the one still answering, if its owner named it. */
export function btwRunId(thread: BtwThread): number | undefined {
  return thread.exchanges.findLast((exchange) => exchange.outcome === "pending")?.runId
}

type Notice = BtwStarted | BtwUpdate | BtwEnded

/** Where a notification places its question: run, thread, task, form. */
function placed({ runId, threadId, taskId, clarifying }: Notice): Partial<BtwExchange> {
  return {
    ...(runId !== undefined && { runId }),
    ...(threadId !== undefined && { threadId }),
    ...(taskId !== undefined && { taskId }),
    ...(clarifying && { clarifying })
  }
}

function foreign(notice: Notice): BtwExchange {
  return {
    key: `aside:${notice.asideId}`,
    question: null,
    asideId: notice.asideId,
    from: notice.controller?.label ?? TERMINAL_ASKER,
    answer: startAnswer(notice.asideId),
    outcome: "pending"
  }
}

function withAside(
  thread: BtwThread,
  notice: Notice,
  change: (exchange: BtwExchange) => BtwExchange
): BtwThread {
  const known = thread.exchanges.some((exchange) => exchange.asideId === notice.asideId)
  const exchanges = known ? thread.exchanges : [...thread.exchanges, foreign(notice)]
  return {
    ...thread,
    exchanges: exchanges.map((exchange) =>
      exchange.asideId === notice.asideId ? change({ ...exchange, ...placed(notice) }) : exchange
    )
  }
}

function startAnswer(id: string): ChatSession {
  return reduce(emptySession(id, null), [{ type: "turn-started", promptId: null }])
}

function finish(exchange: BtwExchange, { outcome, error, answer }: Pick<BtwEnded, "outcome" | "error" | "answer">, now: number | null = null): BtwExchange {
  const events: ChatEvent[] = []
  if (answer && !Object.values(exchange.answer.entities).some((item) => item.type === "message" && item.role === "agent" && item.text)) {
    events.push({ type: "update", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: answer } } })
  }
  events.push({ type: "turn-ended", promptId: null,
    stopReason: outcome === "answered" ? "end_turn" : outcome === "cancelled" ? "cancelled" : null,
    error: outcome === "failed" ? error ?? SIDE_FAILED : null })
  return { ...exchange, answer: reduce(exchange.answer, events, now), outcome, error }
}

export function reduceBtw(thread: BtwThread, action: BtwAction): BtwThread {
  switch (action.type) {
    case "asked":
      return {
        exchanges: [
          ...thread.exchanges,
          {
            key: action.key,
            question: action.catchUp ? CATCHUP_QUESTION : action.question,
            ...(action.catchUp && { catchUp: true }),
            asideId: null,
            ...(action.taskId === undefined ? {} : { taskId: action.taskId }),
            ...(action.clarifying && { clarifying: true }),
            answer: startAnswer(action.key),
            outcome: "pending"
          }
        ],
        fresh: action.clarifying ? thread.fresh : false
      }
    case "accepted": {
      const early = thread.exchanges.find((exchange) => exchange.asideId === action.asideId)
      return {
        ...thread,
        exchanges: thread.exchanges
          .filter((exchange) => exchange !== early)
          .map((exchange) =>
            exchange.key === action.key
              ? {
                  ...exchange,
                  ...(early?.threadId !== undefined && { threadId: early.threadId }),
                  asideId: action.asideId,
                  ...(action.runId === undefined ? {} : { runId: action.runId }),
                  question: exchange.catchUp ? early?.question ?? exchange.question : exchange.question,
                  answer: early?.answer ?? exchange.answer,
                  outcome: early?.outcome ?? "pending",
                  error: early?.error
                }
              : exchange
          )
      }
    }
    case "refused":
      return {
        ...thread,
        exchanges: thread.exchanges.map((exchange) =>
          exchange.key === action.key
            ? finish(exchange, { outcome: "failed", error: action.error })
            : exchange
        )
      }
    case "started":
      return withAside(thread, action.started, (exchange) => ({
        ...exchange,
        question: exchange.catchUp ? action.started.question : exchange.question ?? action.started.question
      }))
    case "update": {
      const notice = action.update
      let event: ChatEvent
      switch (notice.type) {
        case "session": event = { type: "update", update: notice.update }; break
        case "event": event = { type: "structured", notification: notice.notification }; break
        default: return thread
      }
      return withAside(thread, notice, (exchange) => ({
        ...exchange,
        answer: reduce(exchange.answer, [event], action.receivedAt ?? null)
      }))
    }
    case "ended":
      return withAside(thread, action.ended, (exchange) => finish(exchange, action.ended, action.receivedAt ?? null))
    case "new-thread":
      return { exchanges: [], fresh: true }
  }
}
