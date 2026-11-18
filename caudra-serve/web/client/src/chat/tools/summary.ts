import { isOpen } from "@/chat/calls"
import { formatElapsed } from "@/chat/clock"
import { PROBLEM_LABELS, problemOf, STATE_LABELS, type Problem } from "@/chat/tools/model"
import { toolEntry, type WorkKind } from "@/chat/tools/registry"
import type { Execution, ToolItem } from "@/chat/types"

/** What a run of calls says of itself in one line, and the state its slot draws. */
export interface WorkSummary {
  text: string
  /** Calls still open, which keep the run showing. */
  open: number
  failed: number
  /** Calls that finished but went wrong, which a folded run still shows. */
  problems: number
  state: { execution: Execution; label: string; problem: boolean; abandoned: boolean }
}

/** The open states a run counts apart, most pressing first, and how its sentence says each. */
const OPEN_STATES: readonly [Execution, (count: number) => string][] = [
  ["awaitingApproval", (count) => `${count} waiting for approval`],
  ["running", (count) => `${count} running`],
  ["drafting", (count) => `${count} being written`],
  ["queued", (count) => `${count} queued`],
]
export const SOME_FAILED = "Some failed"
export const SOME_WENT_WRONG = "Some went wrong"
export const ALL_ABANDONED = "All abandoned"

const OTHER = "other"
const ORDER: readonly (WorkKind | typeof OTHER)[] = ["read", "search", "fetch", "command", "lookup", OTHER]
const PHRASES: Record<WorkKind | typeof OTHER, (count: number) => string> = {
  read: (count) => `read ${plural(count, "file", "files")}`,
  search: (count) => `searched ${times(count)}`,
  fetch: (count) => `fetched ${plural(count, "page", "pages")}`,
  command: (count) => `ran ${plural(count, "command", "commands")}`,
  lookup: (count) => `looked up ${plural(count, "source", "sources")}`,
  other: (count) => `made ${plural(count, "other call", "other calls")}`,
}

function plural(count: number, one: string, many: string): string {
  return `${count} ${count === 1 ? one : many}`
}

function times(count: number): string {
  return count === 1 ? "once" : count === 2 ? "twice" : `${count} times`
}

/** `a`, `a and b`, `a, b and c`. */
function listed(parts: readonly string[]): string {
  return parts.length < 2 ? (parts[0] ?? "") : `${parts.slice(0, -1).join(", ")} and ${parts.at(-1)}`
}

/** Calls still running count as running whether or not this page asked them to stop. */
function stateOf(execution: Execution): Execution {
  return execution === "cancelling" ? "running" : execution
}

/** The state a run's slot draws: the most pressing open state, else how the
 * worst call ended, else the dash of a run whose every call was left behind. */
function runState(states: ReadonlyMap<Execution, number>, failed: number, problems: number, abandoned: number): WorkSummary["state"] {
  const pressing = OPEN_STATES.find(([execution]) => states.has(execution))?.[0]
  if (pressing !== undefined) return { execution: pressing, label: STATE_LABELS[pressing], problem: false, abandoned: false }
  if (failed > 0) return { execution: "failed", label: SOME_FAILED, problem: false, abandoned: false }
  if (problems > 0) return { execution: "succeeded", label: SOME_WENT_WRONG, problem: true, abandoned: false }
  if (states.size === 0 && abandoned > 0) return { execution: "succeeded", label: ALL_ABANDONED, problem: false, abandoned: true }
  return { execution: "succeeded", label: STATE_LABELS.succeeded, problem: false, abandoned: false }
}

/** A sentence for a run of calls from what each kind of call did, how many
 * still wait, run or are written, how many failed, went wrong or were left
 * behind, and the time the finished timed ones took, e.g. "Read 3 files and
 * ran 2 commands · 18s · 1 failed · 1 exited non-zero · 1 abandoned". */
export function workSummary(tools: readonly ToolItem[]): WorkSummary {
  const counts = new Map<WorkKind | typeof OTHER, number>()
  const states = new Map<Execution, number>()
  const problems = new Map<Problem, number>()
  let open = 0
  let abandoned = 0
  let took: number | null = null
  for (const { call } of tools) {
    const entry = toolEntry(call.structured?.card?.family, call.toolName)
    const kind = entry.work ?? OTHER
    counts.set(kind, (counts.get(kind) ?? 0) + 1)
    if (isOpen(call.execution)) open++
    else if (entry.timed && call.durationMs !== undefined) took = (took ?? 0) + call.durationMs
    if (call.provenance === "abandoned") {
      abandoned++
      continue
    }
    const state = stateOf(call.execution)
    states.set(state, (states.get(state) ?? 0) + 1)
    const problem = problemOf(call)
    if (problem !== null) problems.set(problem, (problems.get(problem) ?? 0) + 1)
  }
  const said = listed(ORDER.flatMap((kind) => (counts.has(kind) ? [PHRASES[kind](counts.get(kind)!)] : [])))
  const failed = states.get("failed") ?? 0
  const cancelled = states.get("cancelled") ?? 0
  const wentWrong = [...problems.values()].reduce((sum, count) => sum + count, 0)
  const facts = [
    said === "" ? "" : said[0].toUpperCase() + said.slice(1),
    took === null ? "" : formatElapsed(took),
    ...OPEN_STATES.map(([execution, say]) => (states.has(execution) ? say(states.get(execution)!) : "")),
    failed > 0 ? `${failed} failed` : "",
    ...[...problems].map(([problem, count]) => `${count} ${PROBLEM_LABELS[problem].counted}`),
    cancelled > 0 ? `${cancelled} cancelled` : "",
    abandoned > 0 ? `${abandoned} abandoned` : "",
  ]
  return {
    text: facts.filter((fact) => fact !== "").join(" · "),
    open,
    failed,
    problems: wentWrong,
    state: runState(states, failed, wentWrong, abandoned),
  }
}
