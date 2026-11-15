import { pathDiagnostics, type IntelHostState } from "@/store/intel"
import type { Diagnostic, Position } from "./schema"

export const SEVERITIES = { error: "Error", warning: "Warning", information: "Information", hint: "Hint" } as const
export type Problem = { path: string; diagnostic: Diagnostic }
export type ProblemFilter = { scope: "active" | "open" | "worktree"; text: string; path: string; severities: Diagnostic["severity"][] }
export const DEFAULT_FILTER: ProblemFilter = { scope: "worktree", text: "", path: "", severities: ["error", "warning", "information", "hint"] }
export const comparePosition = (a: Position, b: Position) => a.line - b.line || a.character - b.character

export function problems(state: IntelHostState | undefined): Problem[] {
  if (state?.phase !== "connected") return []
  return Object.keys(state.diagnostics).sort().flatMap(path => (pathDiagnostics(state, path)?.items ?? [])
    .map(diagnostic => ({ path, diagnostic }))
    .sort((a, b) => comparePosition(a.diagnostic.range.start, b.diagnostic.range.start) || a.diagnostic.message.localeCompare(b.diagnostic.message)))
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
