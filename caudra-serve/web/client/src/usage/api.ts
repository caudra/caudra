import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

const USAGE_PATH = "/manage/usage"
const SESSIONS_SEGMENT = "/sessions"
const MERGE_SEGMENT = "/merge"
const TARGETS_SEGMENT = "/targets"
/** The shape of every answer under `manage/usage`, and of a report from a node that does not nest endpoints. */
export const USAGE_VERSION = 2
/** A report whose endpoint rows nest under the provider they count under, which a node sends only when asked. */
export const NESTED_USAGE_VERSION = 3
/** A report whose account breakdown has a `provider/` row per provider for its usage with no account recorded. */
export const NO_ACCOUNT_USAGE_VERSION = 4
/** Between the provider and the account in a provider account key, as in `anthropic/work`, or `anthropic/` for a
 * provider's usage with no account recorded. */
export const ACCOUNT_SEPARATOR = "/"
const VERSION_HEADER = "X-Caudra-Usage-Version"
export class OlderUsageVersion extends Error {}
export const STEPS = ["hour", "day", "week", "month"] as const
/** What the ledger splits spend by, as `split` names it. `token_type` splits tokens alone. */
export const SPLITS = ["provider", "provider_account", "model", "project", "worktree", "purpose", "token_type"] as const
/** The ledger's breakdowns, each a filter of the same name. */
export const DIMENSIONS = ["provider", "provider_account", "model", "project", "worktree", "purpose"] as const
export type Step = (typeof STEPS)[number]
export type Split = (typeof SPLITS)[number]
export type Dimension = (typeof DIMENSIONS)[number]
/** Exact-match filters, each a breakdown row's label. */
export type UsageFilters = Partial<Record<Dimension, string>>

export const usagePath = (node: NodeId) => `${nodePrefix(node)}${USAGE_PATH}`
export const usageSessionsPath = (node: NodeId) => `${usagePath(node)}${SESSIONS_SEGMENT}`
export const usageSessionPath = (node: NodeId, id: string) => `${usageSessionsPath(node)}/${encodeURIComponent(id)}`
export const usageMergePath = (node: NodeId) => `${usagePath(node)}${MERGE_SEGMENT}`
export const usageMergeTargetsPath = (node: NodeId) => `${usageMergePath(node)}${TARGETS_SEGMENT}`

const count = z.number()
const cost = z.number()

const totalsSchema = z.object({
  input: count,
  output: count,
  cache_creation: count,
  cache_read: count,
  /** Billed USD. */
  cost,
  /** USD a subscription covered, at API prices. Never added to `cost`. */
  subscription_cost: cost,
  /** Already inside `cost` or `subscription_cost`. */
  ephemeral_cost: cost,
  priced_turns: count,
  unpriced_turns: count,
})

const sliceSchema = z.object({
  label: z.string(),
  cost,
  subscription_cost: cost,
  input: count,
  output: count,
  cache_creation: count,
  cache_read: count,
  turns: count,
})

const breakdownSchema = z.object({ rows: z.array(sliceSchema), other: sliceSchema.nullable() })
/** Each provider row's numbers include the endpoints it nests, dearest first. */
const providerBreakdownSchema = breakdownSchema.extend({ rows: z.array(sliceSchema.extend({ endpoints: z.array(sliceSchema).optional() })) })
const worktreeBreakdownSchema = breakdownSchema.extend({ rows: z.array(sliceSchema.extend({ project: z.string() })) })
const version = z.literal(USAGE_VERSION)
const reportVersion = z.union([version, z.literal(NESTED_USAGE_VERSION), z.literal(NO_ACCOUNT_USAGE_VERSION)])

const partSchema = z.object({ cost, subscription_cost: cost, tokens: count, turns: count })

export const OUTCOMES = ["saved", "marginal", "unneeded", "missed", "lapsed", "unused", "wrote"] as const
export type Outcome = (typeof OUTCOMES)[number]

const warmingSchema = z.object({
  /** `shadow`: what warming would have done while it was off. */
  kind: z.enum(["real", "shadow"]),
  mode: z.string(),
  episodes: count,
  warms: count,
  warm_cost: cost,
  saved_cost: cost,
  uncalibrated_cost: cost,
  outcomes: z.record(z.string(), count),
})

const amountsSchema = z.object({ tokens: count, cost_micros: count })

/** What one computer spent on the node's models. */
const computerUsageSchema = z.object({
  host: z.string(),
  computer: z.string(),
  attempts: count,
  active: count,
  unresolved: count,
  settled: amountsSchema,
  /** The part of the settled cost that a subscription covered. */
  subscription_micros: count,
  /** The most that requests without a known cost may have spent. */
  held: amountsSchema,
})

export const usageReportSchema = z.object({
  version: reportVersion,
  /** The zone the node used, UTC when it did not know the one asked for. */
  tz: z.string(),
  from: z.number().nullable(),
  to: z.number(),
  /** The oldest bucket the filters match, whatever the range. */
  since: z.number().nullable(),
  totals: totalsSchema,
  /** The equally long period before `from`, null for all time. */
  previous: totalsSchema.nullable(),
  breakdowns: z.object({ provider: providerBreakdownSchema, provider_account: breakdownSchema, model: breakdownSchema, project: breakdownSchema, worktree: worktreeBreakdownSchema, purpose: breakdownSchema }),
  series: z.object({
    step: z.enum(STEPS),
    split: z.enum(SPLITS),
    points: z.array(z.object({ start: z.number(), parts: z.record(z.string(), partSchema), other: partSchema.nullable() })),
  }),
  warming: z.array(warmingSchema),
  /** What each computer spent, which the totals count too. Absent when none did, under filters, and from an older node. */
  computers: z.array(computerUsageSchema).optional(),
  /** Every project and worktree with usage in the range under the other filters. */
  places: z.array(z.object({ project: z.string(), worktree: z.string() })),
  /** The name the node shows each provider its rows name by, keyed by slug. Absent from an older node. */
  provider_names: z.record(z.string(), z.string()).optional(),
  /** The provider, provider account and endpoint rows whose name the node no longer has, by label, with the name a
   * merge takes for each. Absent from an older node. */
  stale: z.record(z.string(), z.string()).optional(),
})

const sessionRowSchema = z.object({
  id: z.string(),
  title: z.string().nullable(),
  cwd: z.string().nullable(),
  project: z.string(),
  worktree: z.string(),
  model: z.string().nullable(),
  updated_at: z.number(),
  /** Null when no row of the session was priced. */
  cost: cost.nullable(),
  subscription_cost: cost.nullable(),
  input: count,
  output: count,
  cache_creation: count,
  cache_read: count,
})

export const sessionsReplySchema = z.object({ version, sessions: z.array(sessionRowSchema) })

const sessionSliceSchema = z.object({
  label: z.string(),
  cost: cost.nullable(),
  subscription_cost: cost.nullable(),
  input: count,
  output: count,
  cache_creation: count,
  cache_read: count,
})

export const sessionDetailSchema = z.object({
  version,
  id: z.string(),
  title: z.string().nullable(),
  cwd: z.string().nullable(),
  project: z.string(),
  worktree: z.string(),
  model: z.string().nullable(),
  updated_at: z.number(),
  totals: z.object({ input: count, output: count, cache_creation: count, cache_read: count, cost: cost.nullable(), subscription_cost: cost.nullable() }),
  by_model: z.array(sessionSliceSchema),
  by_purpose: z.array(sessionSliceSchema),
  warming: z.array(warmingSchema),
})

export const mergeTargetsSchema = z.object({
  version,
  from: z.string(),
  /** Such as `provider account` or `decision model`. */
  kind: z.string(),
  /** The likeliest first. */
  targets: z.array(z.object({ name: z.string(), suggested: z.boolean() })),
})

const tableMovedSchema = z.object({ table: z.string(), rows: count, tokens: count, cost, turns: count })

export const usageMergedSchema = z.object({
  version,
  dry_run: z.boolean(),
  from: z.string(),
  into: z.string(),
  model: z.string().nullable(),
  /** Whether only the provider's usage with no account recorded moved. Absent from an older node. */
  no_account: z.boolean().optional(),
  /** The RFC 3339 time the merge moved only the usage recorded before. Absent from an older node. */
  before: z.string().nullable().optional(),
  tables: z.array(tableMovedSchema),
  /** Where the node copied every row it changed, null for a dry run. */
  backup: z.string().nullable(),
})

export type Totals = z.infer<typeof totalsSchema>
export type Slice = z.infer<typeof sliceSchema>
export type Breakdown = z.infer<typeof breakdownSchema>
export type Part = z.infer<typeof partSchema>
export type Warming = z.infer<typeof warmingSchema>
export type ComputerUsage = z.infer<typeof computerUsageSchema>
export type UsageReport = z.infer<typeof usageReportSchema>
/** Provider names keyed by slug. */
export type ProviderNames = Record<string, string>
export type SessionRow = z.infer<typeof sessionRowSchema>
export type SessionsReply = z.infer<typeof sessionsReplySchema>
export type SessionSlice = z.infer<typeof sessionSliceSchema>
export type SessionDetail = z.infer<typeof sessionDetailSchema>
export type MergeTargets = z.infer<typeof mergeTargetsSchema>
export type MergeTarget = MergeTargets["targets"][number]
export type TableMoved = z.infer<typeof tableMovedSchema>
export type UsageMerged = z.infer<typeof usageMergedSchema>

/** A move of the usage recorded under `from` into `into`, of the models the glob `model` matches when it is set, and
 * only of the usage recorded before `before`, RFC 3339 or a date meaning its midnight UTC, when that is set. An older
 * node refuses `before`. */
export interface UsageMergeRequest {
  from: string
  into: string
  model: string | null
  before?: string
  dry_run: boolean
}

/** What one read of the ledger asks a node: a range, the zone and step its buckets follow, what its series splits
 * by, and the filters. A null `from` reads all time. */
export interface UsageParams {
  from: number | null
  to: number
  tz: string
  step: Step
  split: Split
  filters: UsageFilters
}

/** The sessions whose last activity falls in a range, costliest first. */
export interface SessionsParams {
  from: number | null
  to: number
  project?: string
  worktree?: string
  limit: number
}

export interface UsageClient {
  report: (node: NodeId, params: UsageParams, signal?: AbortSignal) => Promise<UsageReport>
  sessions: (node: NodeId, params: SessionsParams, signal?: AbortSignal) => Promise<SessionsReply>
  session: (node: NodeId, id: string, signal?: AbortSignal) => Promise<SessionDetail>
  mergeTargets: (node: NodeId, from: string, signal?: AbortSignal) => Promise<MergeTargets>
  merge: (node: NodeId, request: UsageMergeRequest, signal?: AbortSignal) => Promise<UsageMerged>
}

function query(entries: Record<string, string | number | null | undefined>): string {
  const search = new URLSearchParams()
  for (const [key, value] of Object.entries(entries)) if (value !== null && value !== undefined) search.set(key, String(value))
  return search.toString()
}

export const reportQuery = ({ from, to, tz, step, split, filters }: UsageParams) => query({ from, to, tz, step, split, ...filters })
export const sessionsQuery = (params: SessionsParams) => query({ ...params })

export function usageClient(fetch: Fetch, storage: TokenStorage): UsageClient {
  const send = signedIn(fetch, storage)
  const read = async <T>(path: string, schema: z.ZodType<T>, signal?: AbortSignal, init: RequestInit = {}) => {
    const body = await (await send(path, { ...init, signal })).json()
    if (typeof body?.version === "number" && body.version < USAGE_VERSION) throw new OlderUsageVersion()
    return schema.parse(body)
  }
  return {
    report: (node, params, signal) =>
      read(`${usagePath(node)}?${reportQuery(params)}`, usageReportSchema, signal, { headers: { [VERSION_HEADER]: String(NO_ACCOUNT_USAGE_VERSION) } }),
    sessions: (node, params, signal) => read(`${usageSessionsPath(node)}?${sessionsQuery(params)}`, sessionsReplySchema, signal),
    session: (node, id, signal) => read(usageSessionPath(node, id), sessionDetailSchema, signal),
    mergeTargets: (node, from, signal) => read(`${usageMergeTargetsPath(node)}?${query({ from })}`, mergeTargetsSchema, signal),
    merge: (node, request, signal) =>
      read(usageMergePath(node), usageMergedSchema, signal, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(request) }),
  }
}
