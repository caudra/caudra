import type { BtwEnded, BtwToolStatus, BtwUpdate } from "@/acp/btw"

export type BtwStep =
  | { type: "text"; text: string }
  | { type: "thinking"; text: string }
  | { type: "tool"; toolCallId: string; tool: string; status: BtwToolStatus; summary?: string }

export interface BtwExchange {
  key: string
  /** `null` for a question another tab asked. */
  question: string | null
  asideId: string | null
  /** The native run answering, which a stop names. */
  runId?: number
  /** The task it asks about, or none for the conversation. */
  taskId?: string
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
  | { type: "asked"; key: string; question: string; taskId?: string }
  | { type: "accepted"; key: string; asideId: string; runId?: number }
  | { type: "refused"; key: string; error: string }
  | { type: "update"; update: BtwUpdate }
  | { type: "ended"; ended: BtwEnded }
  | { type: "new-thread" }

export const OTHER_TAB_QUESTION = "Asked in another tab"
export const BTW_STOPPED = "Stopped."
export const EMPTY_THREAD: BtwThread = { exchanges: [], fresh: false }

export function btwRunning(thread: BtwThread): boolean {
  return thread.exchanges.some((exchange) => exchange.outcome === "pending")
}

/** The native run a stop names: the one still answering, if its owner named it. */
export function btwRunId(thread: BtwThread): number | undefined {
  return thread.exchanges.findLast((exchange) => exchange.outcome === "pending")?.runId
}

function foreign(asideId: string): BtwExchange {
  return { key: `aside:${asideId}`, question: null, asideId, steps: [], outcome: "pending" }
}

function withAside(
  thread: BtwThread,
  asideId: string,
  change: (exchange: BtwExchange) => BtwExchange
): BtwThread {
  const known = thread.exchanges.some((exchange) => exchange.asideId === asideId)
  const exchanges = known ? thread.exchanges : [...thread.exchanges, foreign(asideId)]
  return {
    ...thread,
    exchanges: exchanges.map((exchange) =>
      exchange.asideId === asideId ? change(exchange) : exchange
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
            steps: [],
            outcome: "pending"
          }
        ],
        fresh: false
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
    case "update":
      return withAside(thread, action.update.asideId, (exchange) => ({
        ...exchange,
        steps: step(exchange.steps, action.update)
      }))
    case "ended": {
      const { asideId, outcome, answer, error } = action.ended
      return withAside(thread, asideId, (exchange) => ({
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
