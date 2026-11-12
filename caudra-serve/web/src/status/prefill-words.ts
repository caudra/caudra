import { percentOf, type PrefillProgress } from "@/chat/prefill"

export const PROCESSING_PROMPT = "Processing prompt"
export const PREFILL_FACTS = { processed: "Processed", total: "Total", cached: "From cache", rate: "Rate" } as const

/** What a screen reader hears, in whole percent so it changes only as often as the percent does. */
export function prefillText({ processed, total, cache }: PrefillProgress): string {
  const read = `${percentOf(processed, total)}% of ${total.toLocaleString()} tokens`
  return cache > 0 ? `${read}, ${cache.toLocaleString()} from cache` : read
}
