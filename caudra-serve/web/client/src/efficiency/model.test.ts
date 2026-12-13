import { expect, test } from "bun:test"

import type { EfficiencyTask } from "@/efficiency/api"
import { efficiencyTask } from "@/efficiency/fixture"
import {
  bootstrapMedian, capabilityTable, costOf, distribution, distributions, filterTasks, groupTasks, judgeTotal, LONG_CONTEXT_INPUT, MIN_STRATUM_TASKS, paretoFront, readCapabilities, signalOnly,
  sizeBucket, standardize, strataTable, summarize, tokensPerTask, wilson,
} from "@/efficiency/model"

const task = (change: Partial<EfficiencyTask> = {}): EfficiencyTask => ({ ...efficiencyTask, ...change })
const tasks = (n: number, change: Partial<EfficiencyTask>, succeededCount = n) =>
  Array.from({ length: n }, (_, i) => task({ ...change, outcome: i < succeededCount ? "succeeded" : "abandoned" }))

test("the Wilson interval stays inside 0 and 1 and narrows with more tasks", () => {
  const few = wilson(8, 10)!
  expect(few.low).toBeCloseTo(0.5408, 3)
  expect(few.high).toBeCloseTo(0.9314, 3)
  expect(wilson(0, 5)!.low).toBe(0)
  expect(wilson(5, 5)!.high).toBe(1)
  const many = wilson(80, 100)!
  expect(many.high - many.low).toBeLessThan(few.high - few.low)
  expect(wilson(0, 0)).toBeNull()
})

test("the bootstrap interval repeats for the same tasks and holds the median", () => {
  const values = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
  const interval = bootstrapMedian(values)!
  expect(bootstrapMedian(values)).toEqual(interval)
  expect(interval.low).toBeLessThanOrEqual(5.5)
  expect(interval.high).toBeGreaterThanOrEqual(5.5)
  expect(interval.low).toBeGreaterThanOrEqual(1)
  expect(interval.high).toBeLessThanOrEqual(10)
  expect(bootstrapMedian([4, 4, 4])).toEqual({ low: 4, high: 4 })
  expect(bootstrapMedian([])).toBeNull()
})

test("distributions give the median and p90 and skip missing values", () => {
  const shown = distribution([10, null, 1, 2, 3, 4, 5, 6, 7, 8, 9])!
  expect([shown.median, shown.p90]).toEqual([5.5, 9.1])
  expect(distribution([null])).toBeNull()
})

test("first try needs success with no correction, and cost leaves out tasks without a price", () => {
  const summary = summarize([
    task({ corrections: 0, cost: 1 }),
    task({ corrections: 2, cost: 3, confirmed: false }),
    task({ outcome: "abandoned", cost: 2 }),
    task({ unpriced: 1, cost: 50, subscription: true }),
  ])
  expect([summary.n, summary.succeeded, summary.confirmed, summary.unpriced, summary.subscription]).toEqual([4, 3, 2, 1, true])
  expect(summary.success?.value).toBe(0.75)
  expect(summary.firstTry?.value).toBe(0.5)
  expect(summary.correctionsPerTask).toBe(0.5)
  expect(summary.cost).toEqual({ priced: 3, total: 6, perTask: 2, perSucceeded: 3, tasksPerDollar: 0.5 })
  expect(costOf([task({ outcome: "abandoned" })]).perSucceeded).toBeNull()
})

test("reasoning leaves out tasks stored before it was estimated, and counts the estimated ones", () => {
  const older = task({ reasoning: 0, reasoning_estimated: null })
  const reported = task({ reasoning: 400, reasoning_estimated: null })
  const estimated = task({ reasoning: 600, output: 800, reasoning_estimated: true })
  const spread = distributions([older, reported, estimated])
  expect([spread.reasoning?.median, spread.reasoning_share?.median]).toEqual([500, 0.625])
  expect(distributions([older]).reasoning).toBeNull()
  const summary = summarize([older, reported, estimated])
  expect([summary.reasoningEstimated, summary.reasoningUnknown]).toEqual([1, 1])
})

test("tasks group by model and effort, largest first, and mixed tasks stay out unless asked", () => {
  const all = [task({ effort: "low" }), task(), task(), task({ mixed: true }), task({ size: 1, task_type: "bug_fix" })]
  expect(groupTasks(all).map((g) => [g.effort, g.tasks.length])).toEqual([["high", 4], ["low", 1]])
  expect(filterTasks(all, { type: null, size: null, capability: null, includeMixed: false })).toHaveLength(4)
  expect(filterTasks(all, { type: null, size: null, capability: null, includeMixed: true })).toHaveLength(5)
  expect(filterTasks(all, { type: "bug_fix", size: "small", capability: null, includeMixed: false })).toHaveLength(1)
  expect([1, 2, 3, 4, 5, null].map(sizeBucket)).toEqual(["small", "small", "medium", "large", "large", null])
})

const unsure = { long_context: null, recall: null, multi_step: null, tool_use: null, writing: null, code_changes: null }

test("a capability the judge was sure of on most tasks keeps its labels, and only a yes counts", () => {
  const all = [
    task(), task({ capabilities: { ...efficiencyTask.capabilities, multi_step: false, code_changes: false } }),
    task({ capabilities: unsure, input: LONG_CONTEXT_INPUT, wrote_files: false }),
  ]
  const { has, measured } = readCapabilities(all)
  expect(measured).toEqual([])
  expect(all.map((t) => has(t, "code_changes"))).toEqual([true, false, null])
  expect(filterTasks(all, { type: null, size: null, capability: "multi_step", includeMixed: false }, has)).toHaveLength(1)
  expect(filterTasks(all, { type: null, size: null, capability: "recall", includeMixed: false }, has)).toHaveLength(0)
})

test("where the judge was mostly unsure, long context comes from uncached input and code changes from file writes", () => {
  const all = [task(), task({ capabilities: unsure, input: LONG_CONTEXT_INPUT, wrote_files: false }), task({ capabilities: unsure })]
  const { has, measured } = readCapabilities(all)
  expect(measured).toEqual(["long_context", "code_changes"])
  expect(all.map((t) => has(t, "long_context"))).toEqual([false, true, false])
  expect(all.map((t) => has(t, "code_changes"))).toEqual([true, false, true])
  expect(all.map((t) => has(t, "recall"))).toEqual([null, null, null])
})

test("the capability table counts the tasks that needed each one, their success, and their cost per success", () => {
  const all = [task({ cost: 1 }), task({ cost: 3, outcome: "abandoned" }), task({ capabilities: unsure })]
  const rows = Object.fromEntries(capabilityTable(all).map((row) => [row.capability, row]))
  expect(rows.code_changes).toMatchObject({ n: 2, unknown: 1, costPerSucceeded: 4 })
  expect(rows.code_changes!.success!.value).toBe(0.5)
  expect(rows.writing).toMatchObject({ n: 0, unknown: 1, success: null, costPerSucceeded: null })
})

test("on similar work weighs each group by the pooled mix of strata every group covers", () => {
  const feature = { task_type: "feature", size: 3 } as const
  const bugFix = { task_type: "bug_fix", size: 1 } as const
  const review = { task_type: "review", size: 5 } as const
  const first = [...tasks(3, feature), ...tasks(MIN_STRATUM_TASKS, bugFix, 0), ...tasks(MIN_STRATUM_TASKS - 1, review), task({ task_type: null, size: null })]
  const second = [...tasks(3, feature, 1), ...tasks(9, bugFix, 3), ...tasks(5, review)]
  const result = standardize([{ key: "first", tasks: first }, { key: "second", tasks: second }])
  const a = result.get("first")!
  const b = result.get("second")!
  expect(a.success).toBeCloseTo(1 / 3)
  expect(b.success).toBeCloseTo(1 / 3)
  expect(a.coverage).toBeCloseTo(6 / 9)
  expect(b.coverage).toBeCloseTo(12 / 17)
  expect(a.costPerTask).toBeCloseTo(efficiencyTask.cost)
  expect(a.costPerSucceeded).toBeCloseTo(efficiencyTask.cost * 3)
  expect(standardize([{ key: "first", tasks: first }, { key: "few", tasks: tasks(2, feature) }]).get("few")).toBeNull()
})

test("on similar work prices a success only when a priced task succeeded", () => {
  const feature = { task_type: "feature", size: 3 } as const
  const unpricedSuccess = task({ ...feature, outcome: "succeeded", unpriced: 1 })
  const result = standardize([{ key: "only", tasks: [...tasks(2, feature, 0), unpricedSuccess] }]).get("only")!
  expect(result.success).toBeCloseTo(1 / 3)
  expect(result.costPerTask).toBeCloseTo(efficiencyTask.cost)
  expect(result.costPerSucceeded).toBeNull()
})

test("the Pareto front keeps only points no other beats on both success and cost", () => {
  const points = [{ success: 0.9, cost: 2 }, { success: 0.8, cost: 1 }, { success: 0.7, cost: 1.5 }, { success: 0.9, cost: 3 }]
  expect(paretoFront(points)).toEqual([points[1]!, points[0]!])
})

test("the type and size table counts tasks and success per cell, leaving unlabelled tasks out", () => {
  const table = strataTable([task(), task({ outcome: "abandoned" }), task({ size: 5 }), task({ task_type: null })])
  expect(table).toEqual([{ type: "feature", cells: [{ bucket: "small", n: 0, success: null }, { bucket: "medium", n: 2, success: 0.5 }, { bucket: "large", n: 1, success: 1 }] }])
})

test("tokens per task average each type, and signal-only labels show when no task was judged or typed", () => {
  expect(tokensPerTask([task({ input: 10 }), task({ input: 30 })]).input).toBe(20)
  expect(signalOnly([task({ outcome_source: "signal", task_type: null, size: null })])).toBe(true)
  expect(signalOnly([task()])).toBe(false)
  expect(signalOnly([])).toBe(false)
  const spend = { turns: 1, cost: 0.5, tokens: 10, unpriced: 0, awaiting: 2 }
  expect(judgeTotal([spend, spend])).toEqual({ turns: 2, cost: 1, tokens: 20, unpriced: 0, awaiting: 4 })
})
