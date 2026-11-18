import type { BtwEnded, BtwStarted, BtwToolStatus, BtwUpdate } from "@/acp/btw"

export type BtwStep =
  | { type: "text"; text: string }
  | { type: "thinking"; text: string }
  | { type: "tool"; toolCallId: string; tool: string; status: BtwToolStatus; summary?: string }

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
  steps: BtwStep[]
  outcome: "pending" | BtwEnded["outcome"]
  error?: string
}

export interface BtwThread {
  exchanges: BtwExchange[]
  /** The next question starts the side conversation again. */
  fresh: boolean
}

export type BtwAction =
  | { type: "asked"; key: string; question: string; taskId?: string; clarifying?: boolean }
  | { type: "accepted"; key: string; asideId: string; runId?: number }
  | { type: "refused"; key: string; error: string }
  | { type: "started"; started: BtwStarted }
  | { type: "update"; update: BtwUpdate }
  | { type: "ended"; ended: BtwEnded }
  | { type: "new-thread" }

/** A question that started before this tab heard of it. */
export const UNSEEN_QUESTION = "Asked before this tab joined"
/** Who asked a question the session's own terminal asked. */
export const TERMINAL_ASKER = "the terminal"
export const BTW_STOPPED = "Stopped."
/** Why a question typed while another is answered waits. */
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
    steps: [],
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

function step(steps: BtwStep[], update: BtwUpdate): BtwStep[] {
  if (update.type !== "tool") {
    const last = steps.at(-1)
    const text = last?.type === update.type ? last.text + update.text : update.text
    return [
      ...(last?.type === update.type ? steps.slice(0, -1) : steps),
      { type: update.type, text }
    ]
  }
  const { toolCallId, tool, status, summary } = update
  const index = steps.findIndex((entry) => entry.type === "tool" && entry.toolCallId === toolCallId)
  if (index < 0)
    return [...steps, { type: "tool", toolCallId, tool, status, ...(summary && { summary }) }]
  const earlier = steps[index] as Extract<BtwStep, { type: "tool" }>
  if (earlier.status !== "running") return steps
  return steps.with(index, { ...earlier, status, summary: summary ?? earlier.summary })
}

export function reduceBtw(thread: BtwThread, action: BtwAction): BtwThread {
  switch (action.type) {
    case "asked":
      return {
        exchanges: [
          ...thread.exchanges,
          {
            key: action.key,
            question: action.question,
            asideId: null,
            ...(action.taskId === undefined ? {} : { taskId: action.taskId }),
            ...(action.clarifying && { clarifying: true }),
            steps: [],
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
                  steps: early?.steps ?? [],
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
            ? { ...exchange, outcome: "failed", error: action.error }
            : exchange
        )
      }
    case "started":
      return withAside(thread, action.started, (exchange) => ({
        ...exchange,
        question: exchange.question ?? action.started.question
      }))
    case "update":
      return withAside(thread, action.update, (exchange) => ({
        ...exchange,
        steps: step(exchange.steps, action.update)
      }))
    case "ended": {
      const { outcome, answer, error } = action.ended
      return withAside(thread, action.ended, (exchange) => ({
        ...exchange,
        outcome,
        error,
        steps:
          answer !== undefined && !exchange.steps.some((entry) => entry.type === "text")
            ? [...exchange.steps, { type: "text", text: answer }]
            : exchange.steps
      }))
    }
    case "new-thread":
      return { exchanges: [], fresh: true }
  }
}
