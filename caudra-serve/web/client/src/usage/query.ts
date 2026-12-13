import { z } from "zod"

import { nodeIdSchema, type NodeId } from "@/lib/node"
import { ACCOUNT_SEPARATOR, DIMENSIONS, SPLITS, type Split, type Step, type UsageFilters, type UsageParams } from "@/usage/api"
import { addSteps, monthsBefore, MS_PER_SECOND, startOf } from "@/usage/calendar"

const MONTHS_PER_YEAR = 12

/** The page's views: spend, model speed, and task efficiency. */
export const VIEWS = ["spend", "speed", "efficiency"] as const
export const RANGES = ["24h", "7d", "30d", "90d", "12m", "all"] as const
export const MEASURES = ["cost", "tokens", "turns"] as const
/** Who paid the spend Cost shows. Caudra never adds the two together. */
export const PAYERS = ["billed", "covered"] as const
/** How the time chart's bars stack: each period's amounts, or each key's share of its period, to 100%. */
export const SCALES = ["amount", "share"] as const
/** What the time chart splits by: the ledger's splits, and on the server page each node. */
export const CHART_SPLITS = [...SPLITS, "node"] as const
/** The breakdowns the page shows: the ledger's, and across nodes one by node. */
export const BREAKDOWNS = [...DIMENSIONS, "node"] as const
export type BreakdownKey = (typeof BREAKDOWNS)[number]
export type View = (typeof VIEWS)[number]
export type Range = (typeof RANGES)[number]
export type Measure = (typeof MEASURES)[number]
export type Payer = (typeof PAYERS)[number]
export type Scale = (typeof SCALES)[number]
export type ChartSplit = (typeof CHART_SPLITS)[number]

export const DEFAULT_VIEW: View = "spend"
export const DEFAULT_RANGE: Range = "30d"
export const DEFAULT_MEASURE: Measure = "cost"
export const DEFAULT_SPLIT: ChartSplit = "model"
export const DEFAULT_SCALE: Scale = "amount"
export const DEFAULT_TAB: BreakdownKey = "model"

/** How each range steps, and how many steps back from the current one it starts. */
const RANGE_STEPS: Record<Exclude<Range, "all" | "12m">, { step: Step; back: number }> = {
  "24h": { step: "hour", back: 23 },
  "7d": { step: "day", back: 6 },
  "30d": { step: "day", back: 29 },
  "90d": { step: "day", back: 89 },
}

const text = z.string().min(1)
const optional = <T extends z.ZodType>(schema: T) => schema.optional().catch(undefined)

/** What a usage page's address holds. A field left out takes its default, so the address holds only what was
 * changed, and an unreadable field reads as left out. */
export const usageSearchSchema = z.object({
  view: optional(z.enum(VIEWS)),
  range: optional(z.enum(RANGES)),
  measure: optional(z.enum(MEASURES)),
  payer: optional(z.enum(PAYERS)),
  split: optional(z.enum(CHART_SPLITS)),
  scale: optional(z.enum(SCALES)),
  /** The breakdown shown. */
  tab: optional(z.enum(BREAKDOWNS)),
  provider: optional(text),
  provider_account: optional(text),
  model: optional(text),
  project: optional(text),
  worktree: optional(text),
  purpose: optional(text),
  /** The nodes the server page reads, every node when left out. */
  node: optional(z.array(nodeIdSchema).min(1)),
  /** The session whose sheet is open, and the node that holds it. */
  session: optional(text),
  sessionNode: optional(nodeIdSchema),
})
export type UsageSearch = z.infer<typeof usageSearchSchema>

export function scopedSearch(search: Record<string, unknown>) {
  if (search.project) return search
  const { worktree, tab, split, ...rest } = search
  return { ...rest, ...(tab !== "worktree" && { tab }), ...(split !== "worktree" && { split }) }
}

/** The address's search, as a route validates it. */
export function validateUsageSearch(search: Record<string, unknown>): UsageSearch {
  const parsed = scopedSearch(usageSearchSchema.parse(search))
  return Object.fromEntries(Object.entries(parsed).filter(([, value]) => value !== undefined)) as UsageSearch
}

/** The filters the address sets. */
export function filtersOf(search: UsageSearch): UsageFilters {
  return Object.fromEntries(DIMENSIONS.flatMap((dimension) => (search[dimension] === undefined ? [] : [[dimension, search[dimension]]]))) as UsageFilters
}

/** The step a range's chart and buckets take. */
export function stepOf(range: Range): Step {
  if (range === "all") return "month"
  if (range === "12m") return "week"
  return RANGE_STEPS[range].step
}

/** Where `range` starts at `now`, on a step boundary in `tz`, so its first bar is whole. Null for all time. */
export function rangeStart(range: Range, now: number, tz: string): number | null {
  if (range === "all") return null
  if (range === "12m") return startOf("week", monthsBefore(now, MONTHS_PER_YEAR, tz), tz)
  const { step, back } = RANGE_STEPS[range]
  return addSteps(step, startOf(step, now, tz), -back, tz)
}

/** The ledger split a chart split reads. A node split reads any split and sums each node's parts. */
export function ledgerSplit(split: ChartSplit): Split {
  return split === "node" ? "provider" : split
}

/** What one load asks every node, at `now` in epoch milliseconds. */
export function usageParams(search: UsageSearch, now: number, tz: string): UsageParams {
  const range = search.range ?? DEFAULT_RANGE
  const to = Math.floor(now / MS_PER_SECOND)
  return { from: rangeStart(range, to, tz), to, tz, step: stepOf(range), split: ledgerSplit(search.split ?? DEFAULT_SPLIT), filters: filtersOf(search) }
}

/** What makes a load ask again: everything but how the page shows what it read. */
export function loadKey(search: UsageSearch): string {
  const { range, split, node, ...rest } = search
  return JSON.stringify([range ?? DEFAULT_RANGE, split ?? DEFAULT_SPLIT, node ?? null, filtersOf(rest)])
}

/** The nodes a load reads: those the address names, or `all`. */
export function chosenNodes<T extends { node: NodeId }>(all: readonly T[], search: Pick<UsageSearch, "node">): T[] {
  return search.node === undefined ? [...all] : all.filter((source) => search.node!.includes(source.node))
}

/** The zone the browser shows time in. */
export function browserZone(): string {
  return new Intl.DateTimeFormat().resolvedOptions().timeZone
}

export function available(dimension: ChartSplit, aggregate: boolean, project?: string): boolean {
  return (aggregate || dimension !== "node") && (project !== undefined || dimension !== "worktree")
}

/** The change of the address that filters by a breakdown row or a series key of `dimension`: its label, and on the
 * server page a project's own node too. Null where nothing filters by it: a key with no label, or a provider's
 * account row of usage with no account recorded, `provider/`. */
export function pickFilter(dimension: ChartSplit, key: { label: string; node: NodeId | null; project?: string }, aggregate: boolean): Partial<UsageSearch> | null {
  if (dimension === "token_type" || !available(dimension, aggregate, key.project)) return null
  if (dimension === "node") return key.node === null ? null : { node: [key.node] }
  if (key.label === "" || (dimension === "provider_account" && key.label.endsWith(ACCOUNT_SEPARATOR))) return null
  const node = aggregate && key.node !== null ? { node: [key.node] } : {}
  if (dimension === "project") return { project: key.label, worktree: undefined, ...node }
  if (dimension === "worktree") return key.project ? { project: key.project, worktree: key.label, ...node } : null
  return { [dimension]: key.label }
}

/** The payer Cost shows: the address's, else billed unless only subscriptions spent in the range. */
export function shownPayer(search: Pick<UsageSearch, "payer">, totals: { cost: number; subscription_cost: number } | null): Payer {
  if (search.payer !== undefined) return search.payer
  return totals !== null && totals.cost === 0 && totals.subscription_cost > 0 ? "covered" : "billed"
}

/** The measure the chart shows: a split by token type shows tokens whatever the address says. */
export function shownMeasure(search: Pick<UsageSearch, "measure" | "split">): Measure {
  return search.split === "token_type" ? "tokens" : (search.measure ?? DEFAULT_MEASURE)
}
