import { USAGE_VERSION, type Breakdown, type Part, type Slice, type Totals, type UsageReport } from "@/usage/api"

export const TOTALS: Totals = { input: 0, output: 0, cache_creation: 0, cache_read: 0, cost: 0, subscription_cost: 0, ephemeral_cost: 0, priced_turns: 0, unpriced_turns: 0 }
const EMPTY: Breakdown = { rows: [], other: null }

export const slice = (label: string, cost: number, changes: Partial<Slice> = {}): Slice => ({ label, cost, subscription_cost: 0, input: 0, output: 0, cache_creation: 0, cache_read: 0, turns: 1, ...changes })
export const worktreeSlice = (project: string, path: string, cost: number) => ({ ...slice(path, cost), project })
export const part = (cost: number, changes: Partial<Part> = {}): Part => ({ cost, subscription_cost: 0, tokens: 0, turns: 1, ...changes })

/** A node's answer to a usage read, empty but for `changes`. */
export function report(changes: Partial<UsageReport> = {}): UsageReport {
  return {
    version: USAGE_VERSION, tz: "UTC", from: null, to: 0, since: null, totals: TOTALS, previous: null,
    breakdowns: { provider: EMPTY, provider_account: EMPTY, model: EMPTY, project: EMPTY, worktree: { rows: [], other: null }, purpose: EMPTY },
    places: [],
    series: { step: "day", split: "model", points: [] },
    warming: [],
    ...changes,
  }
}
