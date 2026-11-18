import { pathDiagnostics, type IntelHostState } from "@/store/intel"
import type { Diagnostic, Diagnostics, Position } from "@/intel/schema"

export const SEVERITIES = { error: "Error", warning: "Warning", information: "Information", hint: "Hint" } as const
export type Problem = { path: string; diagnostic: Diagnostic }
export type ProblemFilter = { scope: "active" | "open" | "worktree"; text: string; path: string; severities: Diagnostic["severity"][] }
export const DEFAULT_FILTER: ProblemFilter = { scope: "worktree", text: "", path: "", severities: ["error", "warning", "information", "hint"] }
export const comparePosition = (a: Position, b: Position) => a.line - b.line || a.character - b.character
const EMPTY: Problem[] = []
const rows = new WeakMap<Diagnostics, Problem[]>()
const selections = new WeakMap<IntelHostState, Problem[]>()
const aggregates = new WeakMap<IntelHostState["diagnostics"], { paths: string[]; reports: (Diagnostics | undefined)[]; items: Problem[] }>()
const counts = new WeakMap<Problem[], Record<Diagnostic["severity"], number>>()

export function problems(state: IntelHostState | undefined): Problem[] {
  if (state?.phase !== "connected") return EMPTY
  const selected = selections.get(state)
  if (selected) return selected
  const previous = aggregates.get(state.diagnostics)
  const paths = previous?.paths ?? Object.keys(state.diagnostics).sort()
  if (previous && paths.every((path, index) => previous.reports[index] === pathDiagnostics(state, path))) {
    selections.set(state, previous.items)
    return previous.items
  }
  const reports = paths.map(path => pathDiagnostics(state, path))
  const items = reports.flatMap(report => {
    if (!report) return EMPTY
    let held = rows.get(report)
    if (!held) {
      held = report.items.map(diagnostic => ({ path: report.path, diagnostic }))
        .sort((a, b) => comparePosition(a.diagnostic.range.start, b.diagnostic.range.start) || a.diagnostic.message.localeCompare(b.diagnostic.message))
      rows.set(report, held)
    }
    return held
  })
  aggregates.set(state.diagnostics, { paths, reports, items })
  selections.set(state, items)
  return items
}

export function problemCounts(state: IntelHostState | undefined) {
  const items = problems(state)
  let held = counts.get(items)
  if (!held) {
    held = { error: 0, warning: 0, information: 0, hint: 0 }
    for (const item of items) held[item.diagnostic.severity]++
    counts.set(items, held)
  }
  return held
}

export function filterProblems(items: Problem[], filter: ProblemFilter, active: string | null, open: ReadonlySet<string>): Problem[] {
  const text = filter.text.toLowerCase()
  const path = filter.path.toLowerCase()
  return items.filter(item => filter.severities.includes(item.diagnostic.severity)
    && item.path.toLowerCase().includes(path) && item.diagnostic.message.toLowerCase().includes(text)
    && (filter.scope === "worktree" || filter.scope === "active" && item.path === active || filter.scope === "open" && open.has(item.path)))
}

export function groupByPath<T extends { path: string }>(items: T[]): { path: string; items: T[] }[] {
  const groups = new Map<string, T[]>()
  for (const item of items) {
    const group = groups.get(item.path)
    if (group) group.push(item)
    else groups.set(item.path, [item])
  }
  return [...groups].sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0).map(([path, items]) => ({ path, items }))
}

export function nextProblem(items: Problem[], path: string, position: Position, direction: 1 | -1): Problem | undefined {
  const compare = (item: Problem) => item.path < path ? -1 : item.path > path ? 1 : comparePosition(item.diagnostic.range.start, position)
  return direction === 1 ? items.find(item => compare(item) > 0) ?? items[0]
    : items.findLast(item => compare(item) < 0) ?? items.at(-1)
}

export function intelStatus(state: IntelHostState | undefined, enabled: boolean): string {
  if (!enabled || state?.phase === "disabled") return "Disabled"
  if (state?.phase === "connecting" || state?.status?.state === "indexing") return "Indexing"
  if (!state || state.phase !== "connected" || state.status?.state === "failed") return "Disconnected"
  if (!state.capabilities?.diagnostics) return "Unsupported"
  return state.status?.state === "ready" ? "Ready" : "Not indexed yet"
}
