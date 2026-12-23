import { ZodError } from "zod"

import { eachAtMost, managementRefusal, NODES_AT_ONCE, type ProviderAccountsProblem, type ProviderAccountsSource } from "@/provider-accounts/fleet"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { DIMENSIONS, OlderUsageVersion, type ComputerUsage, type Dimension, type Part, type ProviderNames, type SessionRow, type Slice, type Step, type Totals, type UsageClient, type UsageParams, type UsageReport, type Warming } from "@/usage/api"
import { stepStarts } from "@/usage/calendar"
import type { BreakdownKey, ChartSplit, Measure, Payer } from "@/usage/query"

const NOT_FOUND = 404
const BAD_REQUEST = 400
/** A v1 node can reject a drill-down before it sends its version. */
const UNKNOWN_WORKTREE = /unknown (?:field|variant) `worktree`/
/** How many sessions the page lists, and asks each node for. */
export const SESSIONS_LIMIT = 20
/** How many keys the chart shows before it folds the rest into Other. */
export const CHART_KEYS = 7
/** The most buckets a chart fills in, which only an odd node answer could reach. */
const MAX_BUCKETS = 1000
/** Splits a node-scoped key, as a project's, into its node and the node's own key. */
const KEY_SEPARATOR = "\n"

export const USAGE_OFFLINE = "Offline. Its usage shows once it links again."
export const OLDER_NODE = "This node runs an older Caudra that cannot report usage. Update Caudra on it."
export const USAGE_UNREADABLE = "The node returned unreadable usage data."
export const UNKNOWN_ZONE = "This node does not know your time zone, so its usage stays out of these numbers."
export const nodesUnlisted = (message: string) => `Could not list the linked nodes, so some may be missing: ${message}`
export const SESSION_GONE = "This session no longer exists on its node."
export const usageFailed = (message: string) => `Could not load usage: ${message}`
const UNKNOWN_SESSION_KIND = "unknown_session"

/** One machine's ledger as one load read it. */
export interface NodeUsage {
  node: NodeId
  label: string
  report: UsageReport
  sessions: SessionRow[]
}

/** Whether a load counted a machine: `problem` says why it did not. */
export interface Coverage {
  node: NodeId
  label: string
  problem: ProviderAccountsProblem | null
}

/** A node that recorded a row under a name it no longer has, with the name a merge on it takes. */
export interface StaleOn {
  node: NodeId
  nodeLabel: string
  subject: string
}

export type UsageRow = SeriesKey & Slice & {
  /** Each node whose row this is under a name it no longer has. */
  staleOn?: StaleOn[]
  /** The endpoints a provider row nests, already in its numbers, dearest first. */
  endpoints?: UsageRow[]
}

export interface MergedBreakdown {
  rows: UsageRow[]
  other: Omit<Slice, "label"> | null
}

/** What a series key stands for, as its legend names it. */
export interface SeriesKey {
  key: string
  label: string
  project?: string
  node: NodeId | null
  nodeLabel: string | null
}

export interface SeriesPoint {
  start: number
  parts: Record<string, Part>
  other: Part | null
}

/** The series of every machine on the same buckets, each bucket of the range present. */
export interface MergedSeries {
  step: Step
  split: ChartSplit
  keys: SeriesKey[]
  points: SeriesPoint[]
}

/** A project and worktree a machine spent in, which the pickers offer whatever the filters chose. */
export interface FleetPlace {
  node: NodeId
  nodeLabel: string
  project: string
  worktree: string
}

export interface FleetSession extends SessionRow {
  node: NodeId
  nodeLabel: string
}

/** What a computer spent on the models of `node`, whose ledger recorded it. */
export interface FleetComputer extends ComputerUsage {
  node: NodeId
  nodeLabel: string
}

/** What the page shows of every machine a load counted. */
export interface FleetUsage {
  tz: string
  from: number | null
  to: number
  since: number | null
  totals: Totals
  previous: Totals | null
  breakdowns: Record<BreakdownKey, MergedBreakdown>
  series: MergedSeries
  warming: Warming[]
  computers: FleetComputer[]
  sessions: FleetSession[]
  places: FleetPlace[]
  providerNames: ProviderNames
  coverage: Coverage[]
  /** Why the server could not list its nodes, which may leave some out of `coverage`. */
  unlisted: string | null
}

/** What a failed read of a machine's usage tells the user. */
export function usageProblem(cause: unknown): ProviderAccountsProblem {
  const refused = managementRefusal(cause, USAGE_OFFLINE)
  if (refused !== null) return refused
  if (cause instanceof OlderUsageVersion || (cause instanceof Refused && (cause.status === NOT_FOUND || (cause.status === BAD_REQUEST && UNKNOWN_WORKTREE.test(cause.message))))) return { text: OLDER_NODE, failed: false }
  if (cause instanceof ZodError || cause instanceof SyntaxError) return { text: USAGE_UNREADABLE, failed: true }
  return { text: usageFailed(errorMessage(cause)), failed: true }
}

/** What a failed read of one session's usage tells the user. */
export function sessionProblem(cause: unknown): string {
  const details = cause instanceof Refused ? cause.details : undefined
  const kind = typeof details === "object" && details !== null && "kind" in details ? details.kind : undefined
  return kind === UNKNOWN_SESSION_KIND ? SESSION_GONE : usageProblem(cause).text
}

/** Reads the ledger and the costliest sessions of every source not skipped, [`NODES_AT_ONCE`] at a time. */
export async function readUsage(client: UsageClient, sources: readonly ProviderAccountsSource[], params: UsageParams, signal?: AbortSignal): Promise<{ read: NodeUsage[]; coverage: Coverage[] }> {
  const { project, worktree } = params.filters
  const answers = await eachAtMost(sources, NODES_AT_ONCE, async ({ node, label, skipped }): Promise<NodeUsage | Coverage> => {
    if (skipped !== null) return { node, label, problem: { text: skipped, failed: false } }
    try {
      const [report, listed] = await Promise.all([
        client.report(node, params, signal),
        client.sessions(node, { from: params.from, to: params.to, project, worktree, limit: SESSIONS_LIMIT }, signal),
      ])
      if (report.tz.toLowerCase() !== params.tz.toLowerCase()) return { node, label, problem: { text: UNKNOWN_ZONE, failed: false } }
      return { node, label, report, sessions: listed.sessions }
    } catch (cause) {
      if (signal?.aborted) throw cause
      return { node, label, problem: usageProblem(cause) }
    }
  }, signal)
  return {
    read: answers.filter((answer): answer is NodeUsage => "report" in answer),
    coverage: answers.map((answer) => ("report" in answer ? { node: answer.node, label: answer.label, problem: null } : answer)),
  }
}

const emptyTotals = (): Totals => ({ input: 0, output: 0, cache_creation: 0, cache_read: 0, cost: 0, subscription_cost: 0, ephemeral_cost: 0, priced_turns: 0, unpriced_turns: 0 })
const emptySlice = (): Omit<Slice, "label"> => ({ cost: 0, subscription_cost: 0, input: 0, output: 0, cache_creation: 0, cache_read: 0, turns: 0 })
const emptyPart = (): Part => ({ cost: 0, subscription_cost: 0, tokens: 0, turns: 0 })

/** Adds every number of `from` to the same field of `into`. */
function add<T extends object>(into: T, from: object): T {
  const target = into as Record<string, number>
  for (const [key, value] of Object.entries(from)) if (typeof value === "number") target[key] = (target[key] ?? 0) + value
  return into
}

export const sliceTokens = (slice: Pick<Slice, "input" | "output" | "cache_creation" | "cache_read">) => slice.input + slice.output + slice.cache_creation + slice.cache_read
const pricedSpend = (slice: Pick<Slice, "cost" | "subscription_cost">) => slice.cost + slice.subscription_cost

/** Ranked as the ledger ranks: priced spend, then tokens, then label. */
function byRank(left: UsageRow, right: UsageRow): number {
  return pricedSpend(right) - pricedSpend(left) || sliceTokens(right) - sliceTokens(left) || left.label.localeCompare(right.label)
}

const scoped = (node: NodeId, key: string) => `${node}${KEY_SEPARATOR}${key}`

/** Adds `slice`, read in `usage`, into the row of `rows` its key names, and each endpoint it nests into that row's. */
function mergeRow(rows: Map<string, UsageRow>, slice: Slice & { endpoints?: Slice[] }, key: string, local: boolean, usage: NodeUsage) {
  const { node, label: nodeLabel, report } = usage
  const { endpoints, ...numbers } = slice
  let row = rows.get(key)
  if (row) add(row, numbers)
  else rows.set(key, (row = { ...numbers, key, node: local ? node : null, nodeLabel: local ? nodeLabel : null }))
  const subject = report.stale?.[slice.label]
  if (subject !== undefined) row.staleOn = [...(row.staleOn ?? []), { node, nodeLabel, subject }]
  if (endpoints === undefined || endpoints.length === 0) return
  const nested = new Map((row.endpoints ?? []).map((endpoint) => [endpoint.key, endpoint]))
  for (const endpoint of endpoints) mergeRow(nested, endpoint, endpoint.label, false, usage)
  row.endpoints = [...nested.values()].sort(byRank)
}

function mergeBreakdown(read: readonly NodeUsage[], dimension: Dimension): MergedBreakdown {
  const rows = new Map<string, UsageRow>()
  let other: Omit<Slice, "label"> | null = null
  for (const usage of read) {
    const { node, report } = usage
    const breakdown = report.breakdowns[dimension]
    const local = dimension === "project" || dimension === "worktree"
    for (const slice of breakdown.rows) mergeRow(rows, slice, local ? scoped(node, slice.label) : slice.label, local, usage)
    if (breakdown.other !== null) {
      const { label: _, ...numbers } = breakdown.other
      other = add(other ?? emptySlice(), numbers)
    }
  }
  return { rows: [...rows.values()].sort(byRank), other }
}

function nodeBreakdown(read: readonly NodeUsage[]): MergedBreakdown {
  const rows = read.map(({ node, label, report: { totals } }): UsageRow => ({
    key: node, label, node, nodeLabel: label,
    cost: totals.cost, subscription_cost: totals.subscription_cost,
    input: totals.input, output: totals.output, cache_creation: totals.cache_creation, cache_read: totals.cache_read,
    turns: totals.priced_turns + totals.unpriced_turns,
  }))
  return { rows: rows.sort(byRank), other: null }
}

/** Every machine's series on one list of buckets: a node split sums each machine's parts into one key, a project
 * split keeps each machine's projects apart, and every step from the range's start, or the oldest bucket for all
 * time, to its end is present, with nothing in it when no machine spent. */
export function mergeSeries(read: readonly NodeUsage[], split: ChartSplit, step: Step, from: number | null, to: number, since: number | null, tz: string, project?: string): MergedSeries {
  const keys = new Map<string, SeriesKey>()
  const points = new Map<number, SeriesPoint>()
  const pointAt = (start: number) => {
    const point = points.get(start) ?? { start, parts: {}, other: null }
    points.set(start, point)
    return point
  }
  const addPart = (point: SeriesPoint, key: string, part: Part) => {
    point.parts[key] = add(point.parts[key] ?? emptyPart(), part)
  }
  for (const { node, label: nodeLabel, report } of read) {
    for (const { start, parts, other } of report.series.points) {
      const point = pointAt(start)
      if (split === "node") {
        keys.set(node, { key: node, label: nodeLabel, node, nodeLabel })
        for (const part of [...Object.values(parts), ...(other === null ? [] : [other])]) addPart(point, node, part)
        continue
      }
      for (const [label, part] of Object.entries(parts)) {
        const local = split === "project" || split === "worktree"
        const key = local ? scoped(node, label) : label
        if (!keys.has(key)) keys.set(key, { key, label, node: local ? node : null, nodeLabel: local ? nodeLabel : null, ...(split === "worktree" && { project }) })
        addPart(point, key, part)
      }
      if (other !== null) point.other = add(point.other ?? emptyPart(), other)
    }
  }
  const first = from ?? since
  if (first !== null) for (const start of stepStarts(step, first, to, tz, MAX_BUCKETS)) pointAt(start)
  return { step, split, keys: [...keys.values()], points: [...points.values()].sort((left, right) => left.start - right.start) }
}

/** Warming summed by kind and mode across machines. */
function mergeWarming(read: readonly NodeUsage[]): Warming[] {
  const merged = new Map<string, Warming>()
  for (const warming of read.flatMap(({ report }) => report.warming)) {
    const key = `${warming.kind}${KEY_SEPARATOR}${warming.mode}`
    const held = merged.get(key)
    if (held === undefined) {
      merged.set(key, { ...warming, outcomes: { ...warming.outcomes } })
      continue
    }
    const { kind: _, mode: __, outcomes, ...numbers } = warming
    add(held, numbers)
    for (const [outcome, count] of Object.entries(outcomes)) held.outcomes[outcome] = (held.outcomes[outcome] ?? 0) + count
  }
  return [...merged.values()]
}

/** Each provider's name across machines: this server's own where it uses the provider, else the name most machines
 * give it, the alphabetically first on a tie. */
export function mergeProviderNames(read: readonly NodeUsage[]): ProviderNames {
  const own = read.find(({ node }) => node === SELF_NODE)?.report.provider_names ?? {}
  const votes = new Map<string, Map<string, number>>()
  for (const { report } of read) {
    for (const [slug, name] of Object.entries(report.provider_names ?? {})) {
      const names = votes.get(slug) ?? new Map<string, number>()
      votes.set(slug, names.set(name, (names.get(name) ?? 0) + 1))
    }
  }
  return Object.fromEntries([...votes].map(([slug, names]) => [slug, own[slug] ?? [...names].sort(([left, many], [right, more]) => more - many || left.localeCompare(right))[0]![0]]))
}

const sessionPriced = (session: SessionRow) => (session.cost ?? 0) + (session.subscription_cost ?? 0)

/** The costliest sessions across machines, ordered as each machine orders its own. */
function mergeSessions(read: readonly NodeUsage[]): FleetSession[] {
  return read
    .flatMap(({ node, label, sessions }) => sessions.map((session) => ({ ...session, node, nodeLabel: label })))
    .sort((left, right) => sessionPriced(right) - sessionPriced(left) || sliceTokens(right) - sliceTokens(left) || right.updated_at - left.updated_at || left.id.localeCompare(right.id))
    .slice(0, SESSIONS_LIMIT)
}

/** What each computer spent, the costliest first. */
function mergeComputers(read: readonly NodeUsage[]): FleetComputer[] {
  return read
    .flatMap(({ node, label, report }) => (report.computers ?? []).map((row) => ({ ...row, node, nodeLabel: label })))
    .sort((left, right) => right.settled.cost_micros - left.settled.cost_micros || right.settled.tokens - left.settled.tokens || left.computer.localeCompare(right.computer))
}

/** Every machine a load counted as one: totals summed, rows of the same label summed, each project kept to its
 * machine, a breakdown by node, and the series on one list of buckets. */
export function mergeUsage(read: readonly NodeUsage[], coverage: Coverage[], params: UsageParams, split: ChartSplit, unlisted: string | null = null): FleetUsage {
  const totals = read.reduce((sum, { report }) => add(sum, report.totals), emptyTotals())
  const previous = read.length === 0 || read.some(({ report }) => report.previous === null) ? null : read.reduce((sum, { report }) => add(sum, report.previous!), emptyTotals())
  const sinces = read.flatMap(({ report }) => (report.since === null ? [] : [report.since]))
  const since = sinces.length === 0 ? null : Math.min(...sinces)
  const breakdowns = Object.fromEntries([...DIMENSIONS.map((dimension) => [dimension, mergeBreakdown(read, dimension)]), ["node", nodeBreakdown(read)]]) as Record<BreakdownKey, MergedBreakdown>
  return {
    tz: params.tz,
    from: params.from,
    to: params.to,
    since,
    totals,
    previous,
    breakdowns,
    series: mergeSeries(read, split, params.step, params.from, params.to, since, params.tz, params.filters.project),
    warming: mergeWarming(read),
    computers: mergeComputers(read),
    sessions: mergeSessions(read),
    places: read.flatMap(({ node, label, report }) => report.places.map((place) => ({ ...place, node, nodeLabel: label }))),
    providerNames: mergeProviderNames(read),
    coverage,
    unlisted,
  }
}

/** The number a part stands for under `measure`, paid by `payer` for cost. */
export function partValue(measure: Measure, payer: Payer): (part: Part) => number {
  if (measure === "tokens") return (part) => part.tokens
  if (measure === "turns") return (part) => part.turns
  return payer === "billed" ? (part) => part.cost : (part) => part.subscription_cost
}

/** The number a breakdown row stands for under `measure`, paid by `payer` for cost. */
export function rowValue(measure: Measure, payer: Payer): (row: Omit<Slice, "label">) => number {
  if (measure === "tokens") return sliceTokens
  if (measure === "turns") return (row) => row.turns
  return payer === "billed" ? (row) => row.cost : (row) => row.subscription_cost
}

/** Why a chart of `measure` paid by `payer` has nothing to draw: no turn at all, no turn with a price, or priced
 * turns another payer paid for. */
export type EmptyChart = "nothing" | "unpriced" | "unbilled" | "uncovered"

export function emptyChart(totals: Totals, measure: Measure, payer: Payer): EmptyChart {
  if (measure !== "cost" || totals.priced_turns + totals.unpriced_turns === 0) return "nothing"
  if (totals.priced_turns === 0) return "unpriced"
  return payer === "billed" ? "unbilled" : "uncovered"
}

/** One bucket as the chart draws it: each shown key's value, and the rest folded into `other`. */
export interface ChartRow {
  start: number
  values: Record<string, number>
  other: number
  total: number
}

export interface ChartSeries {
  keys: SeriesKey[]
  /** Whether any bucket folds keys into Other. */
  folded: boolean
  rows: ChartRow[]
}

/** The series as the chart draws it: the `keep` keys with the most of `value` over the range on their own, and
 * every other key with each node's own remainder folded into Other. Keys with nothing to show stay out. */
export function foldSeries(series: MergedSeries, value: (part: Part) => number, keep = CHART_KEYS): ChartSeries {
  const sums = new Map<string, number>()
  for (const point of series.points) for (const [key, part] of Object.entries(point.parts)) sums.set(key, (sums.get(key) ?? 0) + value(part))
  const ranked = series.keys.filter((key) => (sums.get(key.key) ?? 0) > 0).sort((left, right) => sums.get(right.key)! - sums.get(left.key)! || left.label.localeCompare(right.label))
  const shown = ranked.slice(0, keep)
  const kept = new Set(shown.map((key) => key.key))
  let folded = false
  const rows = series.points.map(({ start, parts, other }) => {
    const values: Record<string, number> = {}
    let rest = other === null ? 0 : value(other)
    for (const [key, part] of Object.entries(parts)) {
      if (kept.has(key)) values[key] = (values[key] ?? 0) + value(part)
      else rest += value(part)
    }
    if (rest > 0) folded = true
    const total = Object.values(values).reduce((sum, shownValue) => sum + shownValue, rest)
    return { start, values, other: rest, total }
  })
  return { keys: shown, folded, rows }
}
