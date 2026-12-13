import { MAX_TASK_ROWS, type Capability, type TaskKind, type TaskType } from "@/efficiency/api"
import { CONFIDENT, LONG_CONTEXT_INPUT, MIN_STRATUM_TASKS, type Metric, type SizeBucket, type TokenPart } from "@/efficiency/model"
import { formatCost, formatCount } from "@/usage/format"

export const LOADING_TASKS = "Loading tasks…"
export const NO_TASKS = "No tasks closed in this range. A task closes when the next request starts, the session goes quiet, or the run ends."
export const NO_MATCHING_TASKS = "No tasks match these filters."
export const SIGNAL_ONLY = "Outcomes come only from corrections, cancellations, and errors. To label task types and sizes, set task_outcome = \"enforce\" under [decisions.features] in caudra.toml."
export const API_PRICES = "Subscription use counts at API prices."
export const API_PRICE = "API price"
export const BY_MODEL = "Efficiency by model"
export const NODE_UNAVAILABLE = "Node unavailable."
export const INTERVAL = "90% interval"
export const SIMILAR_WORK = "On similar work"
export const SIMILAR_DETAIL = `Each model's figures use the same mix of task types and sizes, counting only the type and size pairs where every model shown has at least ${MIN_STRATUM_TASKS} tasks. Coverage is the share of a model's tasks in those pairs.`
export const NO_SIMILAR_WORK = `No type and size pair has ${MIN_STRATUM_TASKS} tasks for every model shown.`
export const INCLUDE_MIXED = "Include mixed"
export const INCLUDE_MIXED_DETAIL = "Counts tasks where no single model wrote most of the output."
export const ALL_TYPES = "All types"
export const ALL_SIZES = "All sizes"
export const ALL_CAPABILITIES = "All capabilities"
export const CAPABILITY = "Capability"
export const BY_CAPABILITY = "By capability"
export const BY_CAPABILITY_NOTE = `A task needed a capability when the judge was at least ${CONFIDENT * 100}% sure of it for one of its turns. Unknown counts the tasks it was unsure about.`
export const UNKNOWN = "Unknown"
export const SCOPE = "Scope"
export const TYPE = "Type"
export const SIZE = "Size"
export const MODEL = "Model"
export const TASKS = "Tasks"
export const SUCCESS = "Success"
export const FIRST_TRY = "First try"
export const CORRECTIONS = "Corrections per task"
export const TURNS = "Turns (median)"
export const COST_PER_TASK = "Cost per task"
export const COST_PER_SUCCESS = "Cost per success"
export const TASKS_PER_DOLLAR = "Tasks per $"
export const COVERAGE = "Coverage"
export const TABLE_NOTE = "Success is the share of tasks that succeeded. First try is the share that succeeded with no correction. The range under a value is its 90% interval. Cost per success divides all cost by the successful tasks."
export const SUCCESS_VS_COST = "Success vs. cost per success"
export const SUCCESS_VS_COST_NOTE = "Each dot is one model and effort. The dashed line joins the dots that no other dot beats on both success and cost."
export const TOKENS_PER_TASK = "Tokens per task"
export const TOKENS_PER_TASK_NOTE = "Average tokens per task. Reasoning counts within output."
export const DISTRIBUTIONS = "Per task"
export const BY_TYPE_AND_SIZE = "By type and size"
export const RECENT_TASKS = "Recent tasks"
export const UNCERTAIN = "Uncertain"
export const UNCERTAIN_DETAIL = "The judge was not confident in a label this outcome rests on."
export const OPEN_SESSION = "Open session"
export const METRIC = "Measure"
export const MEDIAN = "Median"
export const P90 = "p90"

export const KIND_LABELS: Record<TaskKind, string> = { main: "Tasks", subagent: "Subagent tasks" }
export const TYPE_LABELS: Record<TaskType, string> = {
  bug_fix: "Bug fix", feature: "Feature", refactor: "Refactor", question: "Question", research: "Research", review: "Review", ops: "Ops",
}
export const SIZE_LABELS: Record<SizeBucket, string> = { small: "Small (1–2)", medium: "Medium (3)", large: "Large (4–5)" }
export const TOKEN_LABELS: Record<TokenPart, string> = { input: "Input", cache_read: "Cache read", cache_write: "Cache write", output: "Output" }
export const METRIC_LABELS: Record<Metric, string> = {
  turns: "Turns", steps: "Steps", tool_calls: "Tool calls", input: "Uncached input", cache_read: "Cache read", cache_write: "Cache write",
  output: "Output", reasoning: "Reasoning", reasoning_share: "Reasoning share", duration: "Duration",
}
export const CAPABILITY_LABELS: Record<Capability, string> = {
  long_context: "Long-context reading", recall: "Recall of facts", multi_step: "Multi-step reasoning or math", tool_use: "Work across tools or apps",
  writing: "Writing a deliverable", code_changes: "Code changes",
}
export const MEASURED_CAPABILITY: Partial<Record<Capability, string>> = {
  long_context: `The judge was unsure about long-context reading on most tasks, so a task counts as reading a long context when it had at least ${LONG_CONTEXT_INPUT.toLocaleString("en")} uncached input tokens.`,
  code_changes: "The judge was unsure about code changes on most tasks, so a task counts as changing code when it called a tool that writes files.",
}
export const OUTCOME_LABELS = { confirmed: "Succeeded", silent: "Succeeded (silent)", abandoned: "Abandoned" } as const

const plural = (n: number, one: string, many: string) => `${formatCount(n)} ${n === 1 ? one : many}`

export const unpricedTasks = (n: number) => `${plural(n, "task has", "tasks have")} a request with no known price and ${n === 1 ? "is" : "are"} left out of cost.`
export const reasoningEstimated = (n: number) => `For ${plural(n, "task", "tasks")}, the provider counted reasoning as output, so reasoning is estimated as the output beyond the visible text and tool calls.`
export const reasoningUnknown = (n: number) => `${plural(n, "task", "tasks")} recorded before reasoning was estimated ${n === 1 ? "is" : "are"} left out of reasoning.`
export const mixedLeftOut = (n: number) => `${plural(n, "task", "tasks")} used several models and ${n === 1 ? "is" : "are"} left out.`
export const truncated = (label: string) => `${label} had more than ${MAX_TASK_ROWS.toLocaleString("en")} tasks in this range. Only the newest count.`
export const succeededSplit = (confirmed: number, silent: number) => `${formatCount(confirmed)} confirmed, ${formatCount(silent)} silent`
export const judgeSpend = (turns: number, cost: number, tokens: number) =>
  `The judge labelled ${plural(turns, "turn", "turns")} in this range for ${formatCost(cost)} and ${plural(tokens, "token", "tokens")}. Task costs leave this out.`
export const judgeUnpriced = (n: number) => `${plural(n, "judged turn has", "judged turns have")} no known price.`
export const awaitingJudge = (n: number) => `${plural(n, "turn waits", "turns wait")} for labels.`
export const groupLabel = ({ provider, model, effort }: { provider: string; model: string; effort: string }) => `${provider}/${model}${effort ? ` · ${effort}` : ""}`
