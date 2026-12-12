import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

const USAGE_PATH = "/manage/usage"
const SESSIONS_SEGMENT = "/sessions"
export const USAGE_VERSION = 2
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
const worktreeBreakdownSchema = breakdownSchema.extend({ rows: z.array(sliceSchema.extend({ project: z.string() })) })
const version = z.literal(USAGE_VERSION)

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

export const usageReportSchema = z.object({
  version,
  /** The zone the node used, UTC when it did not know the one asked for. */
  tz: z.string(),
  from: z.number().nullable(),
  to: z.number(),
  /** The oldest bucket the filters match, whatever the range. */
  since: z.number().nullable(),
  totals: totalsSchema,
  /** The equally long period before `from`, null for all time. */
  previous: totalsSchema.nullable(),
  breakdowns: z.object({ provider: breakdownSchema, provider_account: breakdownSchema, model: breakdownSchema, project: breakdownSchema, worktree: worktreeBreakdownSchema, purpose: breakdownSchema }),
  series: z.object({
    step: z.enum(STEPS),
    split: z.enum(SPLITS),
    points: z.array(z.object({ start: z.number(), parts: z.record(z.string(), partSchema), other: partSchema.nullable() })),
  }),
  warming: z.array(warmingSchema),
  /** Every project and worktree with usage in the range under the other filters. */
  places: z.array(z.object({ project: z.string(), worktree: z.string() })),
  /** The name the node shows each provider its rows name by, keyed by slug. Absent from an older node. */
  provider_names: z.record(z.string(), z.string()).optional(),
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

export type Totals = z.infer<typeof totalsSchema>
export type Slice = z.infer<typeof sliceSchema>
export type Breakdown = z.infer<typeof breakdownSchema>
export type Part = z.infer<typeof partSchema>
export type Warming = z.infer<typeof warmingSchema>
export type UsageReport = z.infer<typeof usageReportSchema>
/** Provider names keyed by slug. */
export type ProviderNames = Record<string, string>
export type SessionRow = z.infer<typeof sessionRowSchema>
export type SessionsReply = z.infer<typeof sessionsReplySchema>
export type SessionSlice = z.infer<typeof sessionSliceSchema>
export type SessionDetail = z.infer<typeof sessionDetailSchema>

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
  const read = async <T>(path: string, schema: z.ZodType<T>, signal?: AbortSignal) => {
    const body = await (await send(path, { signal })).json()
    if (typeof body?.version === "number" && body.version < USAGE_VERSION) throw new OlderUsageVersion()
    return schema.parse(body)
  }
  return {
    report: (node, params, signal) => read(`${usagePath(node)}?${reportQuery(params)}`, usageReportSchema, signal),
    sessions: (node, params, signal) => read(`${usageSessionsPath(node)}?${sessionsQuery(params)}`, sessionsReplySchema, signal),
    session: (node, id, signal) => read(usageSessionPath(node, id), sessionDetailSchema, signal),
  }
}
