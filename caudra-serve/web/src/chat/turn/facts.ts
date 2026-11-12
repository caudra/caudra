import { cut } from "@/chat/budget"
import { turnUsage, type Turn } from "@/chat/turns"
import type { Transcript } from "@/chat/types"

/** What a turn's footer says, each part absent where nothing reported it. */
export interface TurnFacts {
  running: boolean
  model?: string
  thinking?: string
  inputTokens?: number
  outputTokens?: number
  costUsd?: number
  durationMs?: number
  /** When this page saw the turn start. */
  sentAt?: number
}

interface Writer {
  model?: string
  thinking?: string
}

export const TURN_ACTIONS = "Turn actions"
export const MENU_PROMPT_CHARS = 60
const COMPACT = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 })
const CENT = 0.01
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
    ...(usage.reports > 0 ? { inputTokens: usage.inputTokens, outputTokens: usage.outputTokens } : {}),
    ...(usage.priced > 0 ? { costUsd: usage.costUsd } : {}),
    ...(durationMs === null ? {} : { durationMs }),
    ...(startedAt !== null ? { sentAt: startedAt } : {}),
  }
}

/** The name of a turn's menu, which says whose turn it is: a page lists many. */
export function turnActionsLabel(prompt: string): string {
  return `${TURN_ACTIONS} · ${cut(prompt.replace(/\s+/g, " ").trim(), MENU_PROMPT_CHARS)}`
}

export function sameFacts(one: TurnFacts | null, other: TurnFacts | null): boolean {
  if (one === null || other === null) return one === other
  const keys = Object.keys(one) as (keyof TurnFacts)[]
  return keys.length === Object.keys(other).length && keys.every((key) => one[key] === other[key])
}

/** A token count at a glance: `820`, `12.4K`, `1.2M`. */
export function formatTokens(count: number): string {
  return COMPACT.format(count)
}

/** A price at a glance, which never rounds a real charge down to nothing. */
export function formatCost(usd: number): string {
  return usd > 0 && usd < CENT ? "<$0.01" : `$${usd.toFixed(2)}`
}
