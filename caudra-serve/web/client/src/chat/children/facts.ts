import { thinkingText, tokensText, toolCountText } from "@/chat/children/words"
import { formatCost } from "@/chat/turn/facts"
import type { UsageTotals } from "@/chat/turns"
import type { Subagent } from "@/chat/types"

/** Both the configured level and a model's own report can say it does not think. Neither is a thinking fact to show. */
const NO_THINKING = new Set(["off", "none"])

export function childFacts(subagent: Subagent, steps: number) {
  const calls = Math.max(subagent.toolCalls ?? 0, steps)
  return [subagent.model, subagent.thinking === undefined || NO_THINKING.has(subagent.thinking) ? undefined : thinkingText(subagent.thinking), calls === 0 ? undefined : toolCountText(calls)]
}

export function childUsage(subagent: Subagent, totals: UsageTotals | undefined) {
  const tokens = Math.max(subagent.tokens ?? 0, totals === undefined ? 0 : totals.inputTokens + totals.outputTokens)
  return [tokens === 0 ? undefined : tokensText(tokens), totals !== undefined && totals.priced > 0 ? formatCost(totals.costUsd) : undefined]
}
