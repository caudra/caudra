import { z } from "zod"

import type { AppRun, Paged } from "@/apps/api"

const UNKNOWN_OUTCOME = "unknown_outcome"
const UNKNOWN = "unknown"

const errorSchema = z.object({ kind: z.string(), message: z.string(), line: z.number().nullish(), column: z.number().nullish() })
const outcomeSchema = z.union([
  z.object({ error: errorSchema, logs: z.array(z.unknown()).optional() }),
  z.object({ result_bytes: z.number(), logs: z.array(z.unknown()).optional() }),
])
const effectSchema = z.looseObject({ kind: z.string(), outcome: z.string().optional() })

export type RunError = z.infer<typeof errorSchema>

/** What a run recorded of how it ended: its error, or the size of its result, and its logs. */
export interface RunOutcome {
  error: RunError | null
  resultBytes: number | null
  logs: unknown[]
}

export function runOutcome(run: Pick<AppRun, "outcome">): RunOutcome | null {
  const parsed = outcomeSchema.safeParse(run.outcome)
  if (!parsed.success) return null
  const outcome = parsed.data
  return "error" in outcome
    ? { error: outcome.error, resultBytes: null, logs: outcome.logs ?? [] }
    : { error: null, resultBytes: outcome.result_bytes, logs: outcome.logs ?? [] }
}

/** The effects a run recorded, each with its `kind`, in the order it made them. */
export function runEffects(run: Pick<AppRun, "effects">): z.infer<typeof effectSchema>[] {
  const parsed = z.array(effectSchema).safeParse(run.effects)
  return parsed.success ? parsed.data : []
}

/** Whether something the run did may or may not have taken effect, as the server's health reads it. */
export function outcomeUnknown(run: Pick<AppRun, "outcome" | "effects">): boolean {
  return runOutcome(run)?.error?.kind === UNKNOWN_OUTCOME || runEffects(run).some((effect) => effect.outcome === UNKNOWN)
}

/** `loaded` with the newest page `fresh` laid over its head: items it holds again are replaced, newer ones go in
 * front, and the older ones `loaded` reached stay with its cursor, so paging on goes on from where it was. A page
 * that shares nothing with `loaded` could leave a gap before it, so it starts the list over. */
export function withNewest<T, C>(loaded: Paged<T, C>, fresh: Paged<T, C>, key: (item: T) => string): Paged<T, C> {
  const updated = new Set(fresh.items.map(key))
  const kept = loaded.items.filter((item) => !updated.has(key(item)))
  if (kept.length === loaded.items.length) return fresh
  return { items: [...fresh.items, ...kept], next: loaded.next }
}

/** `loaded` with `older`, the page read from the cursor `from`, at its tail, or null when `loaded` no longer ends at
 * `from`: the list started over while the page was read, and adding it would leave a gap. */
export function withOlder<T, C>(loaded: Paged<T, C>, from: C, older: Paged<T, C>, key: (item: T) => string): Paged<T, C> | null {
  if (loaded.next !== from) return null
  const held = new Set(loaded.items.map(key))
  return { items: [...loaded.items, ...older.items.filter((item) => !held.has(key(item)))], next: older.next }
}
