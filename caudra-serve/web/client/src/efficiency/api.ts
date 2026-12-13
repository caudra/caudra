import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

const count = z.int().nonnegative()
const usd = z.number().nonnegative()

export const TASK_KINDS = ["main", "subagent"] as const
export const TASK_TYPES = ["bug_fix", "feature", "refactor", "question", "research", "review", "ops"] as const
/** What a task asked of its model, each a yes or no question the judge answers. */
export const CAPABILITIES = ["long_context", "recall", "multi_step", "tool_use", "writing", "code_changes"] as const
export const MIN_TASK_SIZE = 1
export const MAX_TASK_SIZE = 5
/** Newest tasks one answer carries. */
export const MAX_TASK_ROWS = 20_000

export const efficiencyTaskSchema = z.object({
  id: z.int(), session_id: z.string(), kind: z.enum(TASK_KINDS), started_at_ms: count, closed_at_ms: count,
  close_reason: z.enum(["new_request", "quiet", "run_ended"]), outcome: z.enum(["succeeded", "abandoned"]),
  outcome_source: z.enum(["signal", "judge", "assumed"]), confirmed: z.boolean(), uncertain: z.boolean(),
  turns: z.int().min(1), corrections: count, provider: z.string(), model: z.string(), effort: z.string(), mixed: z.boolean(),
  task_type: z.enum(TASK_TYPES).nullable(), size: z.int().min(MIN_TASK_SIZE).max(MAX_TASK_SIZE).nullable(),
  cwd: z.string(), project: z.string(), steps: count, tool_calls: count, tool_errors: count,
  input: count, cache_read: count, cache_write: count, output: count, reasoning: count, reasoning_estimated: z.boolean().nullable().default(null),
  cost: usd, unpriced: count, subscription: z.boolean(), subagent_cost: usd, compaction_cost: usd, duration_ms: count,
  capabilities: z.record(z.string(), z.boolean().nullable()).default({}), wrote_files: z.boolean().default(false),
})
export const judgeSpendSchema = z.object({ turns: count, cost: usd, tokens: count, unpriced: count, awaiting: count })
export const efficiencyReportSchema = z.object({
  version: z.literal(1), from: z.int().nullable(), to: z.int(), tasks: z.array(efficiencyTaskSchema).max(MAX_TASK_ROWS), truncated: z.boolean(), judge: judgeSpendSchema,
})

export type TaskKind = (typeof TASK_KINDS)[number]
export type TaskType = (typeof TASK_TYPES)[number]
export type Capability = (typeof CAPABILITIES)[number]
export type EfficiencyTask = z.infer<typeof efficiencyTaskSchema>
export type JudgeSpend = z.infer<typeof judgeSpendSchema>
export type EfficiencyReport = z.infer<typeof efficiencyReportSchema>

/** What one read asks a node: Unix seconds, as for usage, with `from` null for all time. */
export interface EfficiencyParams {
  from: number | null
  to: number
  kind: TaskKind
  project?: string
}

export const efficiencyPath = (node: NodeId) => `${nodePrefix(node)}/manage/efficiency`

export function efficiencyQuery({ from, to, kind, project }: EfficiencyParams) {
  const query = new URLSearchParams({ to: String(to), kind })
  if (from !== null) query.set("from", String(from))
  if (project !== undefined) query.set("project", project)
  return query
}

export function efficiencyClient(fetch: Fetch, storage: TokenStorage) {
  const send = signedIn(fetch, storage)
  return {
    report: async (node: NodeId, params: EfficiencyParams, signal?: AbortSignal) =>
      efficiencyReportSchema.parse(await (await send(`${efficiencyPath(node)}?${efficiencyQuery(params)}`, { signal })).json()),
  }
}
export type EfficiencyClient = ReturnType<typeof efficiencyClient>
