import { CAPABILITIES, type Capability, type EfficiencyTask, type JudgeSpend, type TaskType } from "@/efficiency/api"

/** The standard normal's 95th percentile: a 90% interval reaches this many standard deviations each side. */
const Z90 = 1.6448536269514722
/** Each tail a 90% interval leaves out. */
const TAIL = 0.05
const P90 = 0.9
const MS_PER_SECOND = 1_000
export const BOOTSTRAP_RESAMPLES = 200
const BOOTSTRAP_SEED = 0x2545f491
/** A stratum counts toward "on similar work" only where every compared group has this many tasks in it. */
export const MIN_STRATUM_TASKS = 3
const SMALL_MAX = 2
const MEDIUM_MAX = 3
/** Labels the judge gave a lower probability than this are unsure, as in the agent. */
export const CONFIDENT = 0.85
/** Uncached input from which a task counts as long-context reading, when the judge's answers do not decide. */
export const LONG_CONTEXT_INPUT = 100_000
/** The share of tasks the judge was unsure about past which a capability with a measured stand-in uses it. */
const MOSTLY_UNSURE = 0.5
const MEASURED: Partial<Record<Capability, (task: EfficiencyTask) => boolean>> = {
  long_context: (task) => task.input >= LONG_CONTEXT_INPUT,
  code_changes: (task) => task.wrote_files,
}

export const SIZE_BUCKETS = ["small", "medium", "large"] as const
export type SizeBucket = (typeof SIZE_BUCKETS)[number]

export interface Interval { low: number; high: number }
export interface Rate { value: number; interval: Interval }
export interface Distribution { median: number; p90: number; interval: Interval }

export const sizeBucket = (size: number | null): SizeBucket | null =>
  size === null ? null : size <= SMALL_MAX ? "small" : size <= MEDIUM_MAX ? "medium" : "large"

/** The task's type and size bucket, null when either is unlabelled, which keeps it out of every stratum. */
export const stratumOf = (task: EfficiencyTask) => task.task_type === null || task.size === null ? null : `${task.task_type}/${sizeBucket(task.size)}`

export const succeeded = (task: EfficiencyTask) => task.outcome === "succeeded"
export const firstTry = (task: EfficiencyTask) => succeeded(task) && task.corrections === 0
const priced = (task: EfficiencyTask) => task.unpriced === 0
const sum = (values: Iterable<number>) => { let total = 0; for (const value of values) total += value; return total }
const ratio = (part: number, whole: number) => whole > 0 ? part / whole : null

/** The Wilson score interval of `successes` out of `n`, at 90%. */
export function wilson(successes: number, n: number): Interval | null {
  if (n === 0) return null
  const share = successes / n
  const z2 = Z90 * Z90
  const scale = 1 + z2 / n
  const center = (share + z2 / (2 * n)) / scale
  const reach = Z90 / scale * Math.sqrt(share * (1 - share) / n + z2 / (4 * n * n))
  return { low: Math.max(0, center - reach), high: Math.min(1, center + reach) }
}

const rate = (successes: number, n: number): Rate | null => {
  const interval = wilson(successes, n)
  return interval && { value: successes / n, interval }
}

/** Linear interpolation between the order statistics of ascending `sorted`. */
export function quantile(sorted: ArrayLike<number>, fraction: number) {
  const index = (sorted.length - 1) * fraction
  const low = sorted[Math.floor(index)]!
  return low + (sorted[Math.ceil(index)]! - low) * (index % 1)
}

/** Mulberry32: a small seeded generator, so the same tasks always give the same interval. */
function seeded(seed: number) {
  let state = seed >>> 0
  return () => {
    state = (state + 0x6d2b79f5) >>> 0
    let t = state
    t = Math.imul(t ^ (t >>> 15), t | 1)
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

/** The 90% percentile bootstrap interval of the median of ascending `sorted`. Each resample is drawn as counts per
 * index, so its median is read off in one pass without sorting. */
export function bootstrapMedian(sorted: readonly number[], resamples = BOOTSTRAP_RESAMPLES, seed = BOOTSTRAP_SEED): Interval | null {
  const n = sorted.length
  if (!n) return null
  const random = seeded(seed)
  const counts = new Uint32Array(n)
  const medians = new Float64Array(resamples)
  const lower = Math.floor((n - 1) / 2)
  const upper = Math.ceil((n - 1) / 2)
  for (let r = 0; r < resamples; r++) {
    counts.fill(0)
    for (let i = 0; i < n; i++) counts[Math.floor(random() * n)]!++
    let seen = 0
    let low: number | null = null
    for (let k = 0; k < n; k++) {
      seen += counts[k]!
      if (low === null && seen > lower) low = sorted[k]!
      if (seen > upper) { medians[r] = (low! + sorted[k]!) / 2; break }
    }
  }
  medians.sort()
  return { low: quantile(medians, TAIL), high: quantile(medians, 1 - TAIL) }
}

export function distribution(values: readonly (number | null)[]): Distribution | null {
  const sorted = values.filter((value) => value !== null).sort((a, b) => a - b)
  const interval = bootstrapMedian(sorted)
  return interval && { median: quantile(sorted, 0.5), p90: quantile(sorted, P90), interval }
}

/** A task stored before Caudra estimated the reasoning a provider counts only as output, whose 0 says nothing. */
export const reasoningKnown = (t: EfficiencyTask) => t.reasoning_estimated !== null || t.reasoning > 0

export const METRICS = {
  turns: (t: EfficiencyTask) => t.turns,
  steps: (t: EfficiencyTask) => t.steps,
  tool_calls: (t: EfficiencyTask) => t.tool_calls,
  input: (t: EfficiencyTask) => t.input,
  cache_read: (t: EfficiencyTask) => t.cache_read,
  cache_write: (t: EfficiencyTask) => t.cache_write,
  output: (t: EfficiencyTask) => t.output,
  reasoning: (t: EfficiencyTask) => reasoningKnown(t) ? t.reasoning : null,
  reasoning_share: (t: EfficiencyTask) => reasoningKnown(t) ? ratio(t.reasoning, t.output) : null,
  duration: (t: EfficiencyTask) => t.duration_ms / MS_PER_SECOND,
} satisfies Record<string, (task: EfficiencyTask) => number | null>
export type Metric = keyof typeof METRICS

export const distributions = (tasks: readonly EfficiencyTask[]) =>
  Object.fromEntries(Object.entries(METRICS).map(([metric, of]) => [metric, distribution(tasks.map(of))])) as Record<Metric, Distribution | null>

/** Cost counts only tasks whose every request had a price. Subscription use counts at its API price. */
export function costOf(tasks: readonly EfficiencyTask[]) {
  const counted = tasks.filter(priced)
  const total = sum(counted.map((t) => t.cost))
  return {
    priced: counted.length,
    total,
    perTask: ratio(total, counted.length),
    perSucceeded: ratio(total, counted.filter(succeeded).length),
    tasksPerDollar: ratio(counted.length, total),
  }
}

export interface Group<T extends EfficiencyTask = EfficiencyTask> {
  key: string
  provider: string
  model: string
  effort: string
  tasks: T[]
}

export const groupKey = (task: EfficiencyTask) => JSON.stringify([task.provider, task.model, task.effort])

/** Tasks by model and effort, the largest group first. */
export function groupTasks<T extends EfficiencyTask>(tasks: readonly T[]): Group<T>[] {
  const groups = new Map<string, Group<T>>()
  for (const task of tasks) {
    const key = groupKey(task)
    const group = groups.get(key) ?? { key, provider: task.provider, model: task.model, effort: task.effort, tasks: [] }
    group.tasks.push(task)
    groups.set(key, group)
  }
  return [...groups.values()].sort((a, b) => b.tasks.length - a.tasks.length || a.key.localeCompare(b.key))
}

export function summarize(tasks: readonly EfficiencyTask[]) {
  const n = tasks.length
  const successes = tasks.filter(succeeded)
  return {
    n,
    succeeded: successes.length,
    confirmed: successes.filter((t) => t.confirmed).length,
    success: rate(successes.length, n),
    firstTry: rate(tasks.filter(firstTry).length, n),
    correctionsPerTask: ratio(sum(tasks.map((t) => t.corrections)), n),
    unpriced: tasks.filter((t) => !priced(t)).length,
    reasoningEstimated: tasks.filter((t) => t.reasoning_estimated).length,
    reasoningUnknown: tasks.filter((t) => !reasoningKnown(t)).length,
    subscription: tasks.some((t) => t.subscription),
    cost: costOf(tasks),
  }
}
export type Summary = ReturnType<typeof summarize>

/** Whether a task needed a capability, null when that is unknown. */
export type HasCapability = (task: EfficiencyTask, capability: Capability) => boolean | null

const judged: HasCapability = (task, capability) => task.capabilities[capability] ?? null

/** How to read capabilities across `tasks`: as the judge labelled them, except where it was unsure on most tasks
 * about a capability that something measured stands in for. */
export function readCapabilities(tasks: readonly EfficiencyTask[]): { has: HasCapability; measured: Capability[] } {
  const measured = CAPABILITIES.filter((capability) =>
    MEASURED[capability] !== undefined && tasks.filter((t) => judged(t, capability) === null).length > MOSTLY_UNSURE * tasks.length)
  return { measured, has: (task, capability) => measured.includes(capability) ? MEASURED[capability]!(task) : judged(task, capability) }
}

export interface TaskFilters {
  type: TaskType | null
  size: SizeBucket | null
  capability: Capability | null
  includeMixed: boolean
}

export const filterTasks = <T extends EfficiencyTask>(tasks: readonly T[], { type, size, capability, includeMixed }: TaskFilters, has = judged) =>
  tasks.filter((t) => (includeMixed || !t.mixed) && (type === null || t.task_type === type) && (size === null || sizeBucket(t.size) === size)
    && (capability === null || has(t, capability) === true))

/** For each capability, the tasks that needed it, how many succeeded, and the cost per success; and how many tasks
 * are unknown. */
export const capabilityTable = (tasks: readonly EfficiencyTask[], has = judged) => CAPABILITIES.map((capability) => {
  const held = tasks.filter((t) => has(t, capability) === true)
  return {
    capability,
    n: held.length,
    unknown: tasks.filter((t) => has(t, capability) === null).length,
    success: rate(held.filter(succeeded).length, held.length),
    costPerSucceeded: costOf(held).perSucceeded,
  }
})

export interface Standardized {
  /** Share of the group's tasks in the strata every group covers. */
  coverage: number
  success: number
  firstTry: number
  correctionsPerTask: number
  costPerTask: number | null
  costPerSucceeded: number | null
}

const mean = (values: readonly number[]) => ratio(sum(values), values.length)

function byStratum(tasks: readonly EfficiencyTask[]) {
  const strata = new Map<string, EfficiencyTask[]>()
  for (const task of tasks) {
    const stratum = stratumOf(task)
    if (stratum === null) continue
    const held = strata.get(stratum) ?? []
    strata.set(stratum, held)
    held.push(task)
  }
  return strata
}

/** Each group's figures on the pooled task mix of the compared groups, over only the strata where every group has at
 * least {@link MIN_STRATUM_TASKS} tasks. Null for a group when no stratum qualifies. */
export function standardize(groups: readonly Pick<Group, "key" | "tasks">[]): Map<string, Standardized | null> {
  const strata = groups.map((group) => byStratum(group.tasks))
  const covered = [...new Set(strata.flatMap((held) => [...held.keys()]))]
    .filter((stratum) => strata.every((held) => (held.get(stratum)?.length ?? 0) >= MIN_STRATUM_TASKS))
  const sizes = covered.map((stratum) => sum(strata.map((held) => held.get(stratum)!.length)))
  const pooled = sum(sizes)
  return new Map(groups.map((group, g): [string, Standardized | null] => {
    if (!covered.length) return [group.key, null]
    const weighted = (of: (tasks: EfficiencyTask[]) => number | null) => {
      let total = 0
      for (const [i, stratum] of covered.entries()) {
        const value = of(strata[g]!.get(stratum)!)
        if (value === null) return null
        total += sizes[i]! / pooled * value
      }
      return total
    }
    const success = weighted((tasks) => tasks.filter(succeeded).length / tasks.length)!
    const costPerTask = weighted((tasks) => mean(tasks.filter(priced).map((t) => t.cost)))
    const pricedSuccess = weighted((tasks) => {
      const held = tasks.filter(priced)
      return ratio(held.filter(succeeded).length, held.length)
    })
    return [group.key, {
      coverage: sum(covered.map((stratum) => strata[g]!.get(stratum)!.length)) / group.tasks.length,
      success,
      firstTry: weighted((tasks) => tasks.filter(firstTry).length / tasks.length)!,
      correctionsPerTask: weighted((tasks) => mean(tasks.map((t) => t.corrections)))!,
      costPerTask,
      costPerSucceeded: costPerTask === null || pricedSuccess === null ? null : ratio(costPerTask, pricedSuccess),
    }]
  }))
}

/** The points no other point beats on both success (higher) and cost (lower), cheapest first. */
export function paretoFront<T extends { success: number; cost: number }>(points: readonly T[]): T[] {
  const dominated = (p: T) => points.some((q) => q.success >= p.success && q.cost <= p.cost && (q.success > p.success || q.cost < p.cost))
  return points.filter((p) => !dominated(p)).sort((a, b) => a.cost - b.cost || a.success - b.success)
}

export const TOKEN_PARTS = ["input", "cache_read", "cache_write", "output"] as const
export type TokenPart = (typeof TOKEN_PARTS)[number]

/** Average tokens per task, by type. Reasoning counts within output. */
export const tokensPerTask = (tasks: readonly EfficiencyTask[]) =>
  Object.fromEntries(TOKEN_PARTS.map((part) => [part, mean(tasks.map((t) => t[part])) ?? 0])) as Record<TokenPart, number>

/** Tasks and success by type and size bucket, for the types the tasks hold. */
export function strataTable(tasks: readonly EfficiencyTask[]) {
  const cells = byStratum(tasks)
  const types = [...new Set(tasks.flatMap((t) => t.task_type ?? []))].sort()
  return types.map((type) => ({
    type,
    cells: SIZE_BUCKETS.map((bucket) => {
      const held = cells.get(`${type}/${bucket}`) ?? []
      return { bucket, n: held.length, success: ratio(held.filter(succeeded).length, held.length) }
    }),
  }))
}

/** No task carries a judge's label: outcomes come from signals alone, and type and size are unknown. */
export const signalOnly = (tasks: readonly EfficiencyTask[]) => tasks.length > 0 && tasks.every((t) => t.outcome_source !== "judge" && t.task_type === null)

export function judgeTotal(spends: readonly JudgeSpend[]): JudgeSpend {
  return {
    turns: sum(spends.map((s) => s.turns)),
    cost: sum(spends.map((s) => s.cost)),
    tokens: sum(spends.map((s) => s.tokens)),
    unpriced: sum(spends.map((s) => s.unpriced)),
    awaiting: sum(spends.map((s) => s.awaiting)),
  }
}
