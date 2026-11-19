import { z } from "zod"
import type { Project } from "@/projects/api"
import type { Connection, Descriptor, Integrations, SearchEntry } from "@/integrations/schema"
import { normalizeHost, sameHost } from "@/integrations/connection"
import { requestKey } from "./sweep-model"

export const SEARCH_CAP = 500
export const SEARCH_PAGE = 50
export const SEARCH_BATCH = 100
export const SEARCH_STALE_MS = 30_000
export const SEARCH_PREFERENCES = "caudra.change-request-search"
export const SORTS = { readiness: "Merge readiness", blocked: "Blocked on me", updated: "Recently updated", newest: "Newest", oldest: "Oldest", largest: "Largest", smallest: "Smallest" }
export const searchPreferencesSchema = z.object({ involvement: z.enum(["all", "reviewing", "authored"]), state: z.enum(["open", "closed", "merged", "all"]), sort: z.enum(["readiness", "blocked", "updated", "newest", "oldest", "largest", "smallest"]) })
export type SearchPreferences = z.infer<typeof searchPreferencesSchema>
export const DEFAULT_SEARCH_PREFERENCES: SearchPreferences = { involvement: "all", state: "open", sort: "readiness" }
export type SearchRepo = { host: string; repo: string; descriptor: Descriptor; account: Connection["account"] }
export type SearchRow = SearchEntry & { host: string }
export const scopeSchema = z.object({ host: z.string().optional(), repo: z.string().optional() })
export type Scope = z.infer<typeof scopeSchema>
export type SearchBatch = { host: string; repos: string[]; key: string }
export type SearchGroup = "Authored" | "Review requested" | "Others"

export function readSearchPreferences(value: string | null): SearchPreferences {
  try { return searchPreferencesSchema.parse(JSON.parse(value ?? "null")) } catch { return DEFAULT_SEARCH_PREFERENCES }
}

export function collectRepositories(projects: Project[], integrations: Integrations): SearchRepo[] {
  const hosts = new Map<string, { descriptor: Descriptor; account: Connection["account"] }>()
  for (const connection of integrations.connections) {
    const descriptor = integrations.integrations.find(item => item.id === connection.integration)
    if (descriptor?.capabilities.change_requests) hosts.set(normalizeHost(connection.host), { descriptor, account: connection.account })
  }
  const repos = new Map<string, SearchRepo>()
  for (const project of projects) for (const tree of project.worktrees ?? []) {
    const remote = tree.remote
    if (!remote) continue
    const host = normalizeHost(remote.host)
    const connected = hosts.get(host)
    if (connected) repos.set(JSON.stringify([host, remote.path]), { host, repo: remote.path, ...connected })
  }
  return [...repos.values()].sort((a, b) => a.host.localeCompare(b.host) || a.repo.localeCompare(b.repo))
}

export function scopedRepositories(repos: SearchRepo[], scope: Scope): SearchRepo[] {
  return repos.filter(repo => (!scope.host || sameHost(repo.host, scope.host)) && (!scope.repo || repo.repo === scope.repo))
}

export function searchNoun(repos: Pick<SearchRepo, "descriptor">[]): string {
  const nouns = [...new Set(repos.map(repo => repo.descriptor.capabilities.change_request_noun ?? "change request"))]
  return nouns.length === 1 ? nouns[0]! : "change request"
}

export function splitRepositories(repos: SearchRepo[]): SearchBatch[] {
  const hosts = new Map<string, string[]>()
  for (const repo of repos) hosts.set(repo.host, [...(hosts.get(repo.host) ?? []), repo.repo])
  return [...hosts].flatMap(([host, repos]) => chunks([...new Set(repos)], SEARCH_BATCH).map(repos => ({ host, repos, key: JSON.stringify([host, repos]) })))
}

export function chunks<T>(items: T[], size: number): T[][] {
  return Array.from({ length: Math.ceil(items.length / size) }, (_, index) => items.slice(index * size, (index + 1) * size))
}

export function groupOf(row: SearchRow, repos: SearchRepo[]): SearchGroup {
  const account = repos.find(repo => sameHost(repo.host, row.host))?.account?.login
  if (account && row.author?.login.toLowerCase() === account.toLowerCase()) return "Authored"
  return row.review_requested ? "Review requested" : "Others"
}
function size(row: SearchRow) { return row.additions === null || row.deletions === null ? null : row.additions + row.deletions }
function sizeOrder(a: SearchRow, b: SearchRow, largest = false) {
  const left = size(a), right = size(b)
  if (left === null || right === null) return left === right ? 0 : left === null ? 1 : -1
  return largest ? right - left : left - right
}
function readiness(row: SearchRow) {
  if (row.mergeable === "conflicted") return 4
  if (row.state !== "open") return 3
  if (row.draft) return 2
  if (row.checks === "success") return row.review_decision === "approved" ? 0 : 1
  return 2
}
function blocked(row: SearchRow) {
  if (row.state !== "open") return 5
  if (row.mergeable === "conflicted") return 0
  if (row.review_decision === "changes_requested") return 1
  if (row.checks === "failure") return 2
  return row.draft ? 3 : 4
}
export function compareRows(a: SearchRow, b: SearchRow, sort: SearchPreferences["sort"], group: SearchGroup): number {
  const newest = () => Date.parse(b.created_at) - Date.parse(a.created_at)
  const updated = () => Date.parse(b.updated_at) - Date.parse(a.updated_at)
  let order = 0
  if (sort === "readiness") order = readiness(a) - readiness(b) || sizeOrder(a, b)
  if (sort === "blocked") order = group === "Authored" ? blocked(a) - blocked(b) : Number(b.state === "open") - Number(a.state === "open")
  if (sort === "updated") order = updated()
  if (sort === "newest") order = newest()
  if (sort === "oldest") order = -newest()
  if (sort === "largest" || sort === "smallest") order = sizeOrder(a, b, sort === "largest")
  return order || updated() || requestKey(a).localeCompare(requestKey(b))
}
export function groupRows(rows: SearchRow[], repos: SearchRepo[], sort: SearchPreferences["sort"]): { name: SearchGroup; rows: SearchRow[] }[] {
  return (["Authored", "Review requested", "Others"] as const).map(name => ({ name, rows: rows.filter(row => groupOf(row, repos) === name).sort((a, b) => compareRows(a, b, sort, name)) })).filter(group => group.rows.length)
}
