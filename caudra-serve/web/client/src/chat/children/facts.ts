import { thinkingText, tokensText, toolCountText } from "@/chat/children/words"
import { formatCost } from "@/chat/turn/facts"
import { transcriptKeys, type Turns, type UsageTotals } from "@/chat/turns"
import type { Subagent, Transcript } from "@/chat/types"

/** Both the configured level and a model's own report can say it does not think. Neither is a thinking fact to show. */
const NO_THINKING = new Set(["off", "none"])
const NO_STEPS: readonly string[] = []
/** Each conversation's calls by its turns, which are new whenever an item joins. */
const stepsByTurns = new WeakMap<Turns, readonly string[]>()

export function stepKeys(transcript: Transcript | undefined): readonly string[] {
  if (transcript === undefined) return NO_STEPS
  const known = stepsByTurns.get(transcript.turns)
  if (known !== undefined) return known
  const keys = transcriptKeys(transcript.turns).filter((key) => transcript.entities[key]?.type === "tool")
  stepsByTurns.set(transcript.turns, keys)
  return keys
}

export function childFacts(subagent: Subagent, steps: number) {
  const calls = Math.max(subagent.toolCalls ?? 0, steps)
  return [subagent.model, subagent.thinking === undefined || NO_THINKING.has(subagent.thinking) ? undefined : thinkingText(subagent.thinking), calls === 0 ? undefined : toolCountText(calls)]
}

export function childUsage(subagent: Subagent, totals: UsageTotals | undefined) {
  const tokens = Math.max(subagent.tokens ?? 0, totals === undefined ? 0 : totals.inputTokens + totals.outputTokens)
  return [tokens === 0 ? undefined : tokensText(tokens), totals !== undefined && totals.priced > 0 ? formatCost(totals.costUsd) : undefined]
}
