import { formatElapsed } from "@/chat/clock"
import type { CountFact } from "@/chat/count-facts"
import { turnUsage, type Turn, type UsageTotals } from "@/chat/turns"
import type { Transcript } from "@/chat/types"

/** What a turn's footer says, each part absent where nothing reported it. */
export interface TurnFacts {
  running: boolean
  model?: string
  thinking?: string
  /** What the provider billed for the turn's requests. */
  tokens?: BilledTokens
  costUsd?: number
  durationMs?: number
  /** When this page saw the turn start. */
  sentAt?: number
}

export type BilledTokens = Pick<UsageTotals, "inputTokens" | "outputTokens" | "reasoningTokens" | "cacheReadTokens" | "cacheWriteTokens">

interface Writer {
  model?: string
  thinking?: string
}

const COMPACT = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 })
const CENT = 0.01
const REPLY_SEPARATOR = "\n\n"
/** The model and thinking level of each turn, read once per turn object: an
 * item is added to a turn by replacing it, and a message names its writer
 * from its first chunk, so a turn that is the same object has the same writer. */
const writers = new WeakMap<Turn, Writer>()

function writerOf(turn: Turn, entities: Transcript["entities"]): Writer {
  const known = writers.get(turn)
  if (known !== undefined) return known
  let writer: Writer = {}
  for (let index = turn.items.length - 1; index >= 0; index--) {
    const item = entities[turn.items[index]]
    if (item?.type === "message" && item.role !== "user" && item.model) {
      writer = { model: item.model, ...(item.thinking ? { thinking: item.thinking } : {}) }
      break
    }
    if (item?.type === "usage" && writer.model === undefined) writer = { model: item.event.model }
  }
  if (writer.model === undefined && turn.replayed) writer = { model: turn.replayed.model }
  writers.set(turn, writer)
  return writer
}

/** The facts of the turn the prompt `promptKey` started, or null where it started none. */
export function turnFacts(transcript: Pick<Transcript, "turns" | "entities">, promptKey: string): TurnFacts | null {
  const id = transcript.turns.owner[promptKey]
  const turn = id === undefined ? undefined : transcript.turns.byId[id]
  if (turn === undefined || turn.prompt !== promptKey) return null
  const { startedAt, endedAt, replayed } = turn
  const usage = turnUsage(turn)
  const durationMs = startedAt !== null && endedAt !== null ? endedAt - startedAt : (replayed?.durationMs ?? null)
  return {
    running: turn.state === "running",
    ...writerOf(turn, transcript.entities),
    ...(usage.reports > 0
      ? { tokens: { inputTokens: usage.inputTokens, outputTokens: usage.outputTokens, reasoningTokens: usage.reasoningTokens, cacheReadTokens: usage.cacheReadTokens, cacheWriteTokens: usage.cacheWriteTokens } }
      : {}),
    ...(usage.priced > 0 ? { costUsd: usage.costUsd } : {}),
    ...(durationMs === null ? {} : { durationMs }),
    ...(startedAt !== null ? { sentAt: startedAt } : {}),
  }
}

function sameTokens(one: BilledTokens | undefined, other: BilledTokens | undefined): boolean {
  if (one === undefined || other === undefined) return one === other
  return (
    one.inputTokens === other.inputTokens &&
    one.outputTokens === other.outputTokens &&
    one.reasoningTokens === other.reasoningTokens &&
    one.cacheReadTokens === other.cacheReadTokens &&
    one.cacheWriteTokens === other.cacheWriteTokens
  )
}

export function sameFacts(one: TurnFacts | null, other: TurnFacts | null): boolean {
  if (one === null || other === null) return one === other
  const keys = Object.keys(one) as (keyof TurnFacts)[]
  return keys.length === Object.keys(other).length && keys.every((key) => (key === "tokens" ? sameTokens(one.tokens, other.tokens) : one[key] === other[key]))
}

export const TURN_DETAILS = "This turn"
export const COPY_PROMPT = "Copy prompt"
export const COPY_RESPONSE = "Copy response"
export const TURN_LABELS = {
  model: "Model",
  thinking: "Thinking",
  input: "Input",
  cacheRead: "Cache read",
  cacheWrite: "Cache write",
  output: "Output",
  reasoning: "Reasoning (included in output)",
  cost: "Cost",
}

/** What a finished turn's footer says inline: how long it ran, or else who answered. */
export function turnSummary(facts: TurnFacts): string | null {
  if (facts.durationMs !== undefined) return formatElapsed(facts.durationMs)
  return facts.model ?? null
}

/** The rest of a turn's facts, behind its summary: who answered, unless the
 * summary says it, at what thinking level, and the exact tokens and price
 * the provider billed. */
export function turnDetails(facts: TurnFacts): CountFact[] {
  const { model, thinking, tokens, costUsd, durationMs } = facts
  return [
    ...(model === undefined || durationMs === undefined ? [] : [{ label: TURN_LABELS.model, value: model }]),
    ...(thinking === undefined ? [] : [{ label: TURN_LABELS.thinking, value: thinking }]),
    ...(tokens === undefined
      ? []
      : [
          { label: TURN_LABELS.input, value: tokens.inputTokens.toLocaleString() },
          { label: TURN_LABELS.cacheRead, value: tokens.cacheReadTokens.toLocaleString() },
          { label: TURN_LABELS.cacheWrite, value: tokens.cacheWriteTokens.toLocaleString() },
          { label: TURN_LABELS.output, value: tokens.outputTokens.toLocaleString() },
          ...(tokens.reasoningTokens ? [{ label: TURN_LABELS.reasoning, value: tokens.reasoningTokens.toLocaleString() }] : []),
        ]),
    ...(costUsd === undefined ? [] : [{ label: TURN_LABELS.cost, value: formatCost(costUsd) }]),
  ]
}

/** What the agent answered in the turn the prompt `promptKey` started, its replies joined. */
export function turnReply(transcript: Pick<Transcript, "turns" | "entities">, promptKey: string): string {
  const id = transcript.turns.owner[promptKey]
  const turn = id === undefined ? undefined : transcript.turns.byId[id]
  if (turn === undefined) return ""
  return turn.items
    .flatMap((key) => {
      const item = transcript.entities[key]
      return item?.type === "message" && item.role === "agent" && item.text.trim() !== "" ? [item.text] : []
    })
    .join(REPLY_SEPARATOR)
}

/** A token count at a glance, with the TUI's unit letters: `820`, `12.4k`, `1.2m`. */
export function formatTokens(count: number): string {
  return COMPACT.format(count).toLowerCase()
}

/** A price at a glance, which never rounds a real charge down to nothing. */
export function formatCost(usd: number): string {
  return usd > 0 && usd < CENT ? "<$0.01" : `$${usd.toFixed(2)}`
}
