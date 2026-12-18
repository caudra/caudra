import { SHORT_HASH } from "@/workbench/model"
import type { DiffQuery, FileDiff, GitGraph, GitStatus } from "@/workbench/schema"
import type { GraphRow } from "./lanes"

export type GraphCommit = GitGraph["commits"][number]
export type GraphRef = GraphCommit["refs"][number]
export type GraphItem = { row: GraphRow; commit: GraphCommit | null }
export type SourceKind = "auto" | "local" | "tracked" | "all"
export type FileStatus = GitStatus["staged"][number]["status"]
export type Range = { base: string; revision: string }

export const TEXT = {
  title: "Git graph",
  close: "Close",
  back: "Back",
  refresh: "Refresh",
  retry: "Try again",
  search: "Search",
  searchPlaceholder: "Message, author or hash",
  previousMatch: "Previous match",
  nextMatch: "Next match",
  noMatch: "No loaded commit matches",
  seeking: "Searching older commits",
  source: "Branches shown",
  loading: "Reading history",
  loadingMore: "Reading older commits",
  noCommits: "This branch has no commits yet.",
  start: "Start of history",
  shallow: "History is shallow: older commits were not cloned",
  outgoing: "Outgoing changes",
  incoming: "Incoming changes",
  loadingCommit: "Reading the commit",
  loadingFiles: "Reading the changed files",
  noFiles: "No files changed.",
  files: "Changed files",
  author: "Author",
  date: "Date",
  commit: "Commit",
  parents: "Parents",
  notCloned: "not in this shallow clone",
  copyHash: "Copy hash",
  loadingDiff: "Reading the diff",
  binary: "Binary file, which has no line diff.",
  noChanges: "No line changes.",
  remoteOnly: "Only on a remote",
} as const

export const SOURCES: readonly { value: SourceKind; label: string }[] = [
  { value: "auto", label: "Auto" },
  { value: "local", label: "Local branches" },
  { value: "tracked", label: "Local + upstreams" },
  { value: "all", label: "All branches" },
]

export const STATUS_WORDS: Record<FileStatus, string> = {
  M: "Modified", A: "Added", D: "Deleted", R: "Renamed", U: "Unmerged", "!": "Ignored",
}

export const SECOND_MS = 1000
const MIN_HASH_PREFIX = 4
const HEX = /^[0-9a-f]+$/i
const DETACHED_HEAD = "HEAD"
const REF_ORDER: Record<GraphRef["kind"], number> = { head: 0, branch: 1, remote: 2, tag: 3 }

export const shortHash = (id: string) => id.slice(0, SHORT_HASH)

export const plural = (count: number, word: string) => `${count.toLocaleString("en")} ${word}${count === 1 ? "" : "s"}`

export const shownFiles = (shown: number, total: number) => `Showing ${shown} of ${plural(total, "file")}.`

export function graphItems(page: GitGraph): GraphItem[] {
  const commits = new Map(page.commits.map(commit => [commit.id, commit]))
  return page.layout.rows.map(row => ({ row, commit: row.id === null ? null : commits.get(row.id) ?? null }))
}

export const itemKey = ({ commit, row }: GraphItem) => commit?.id ?? row.kind

export function itemMatches({ commit }: GraphItem, query: string): boolean {
  const needle = query.trim().toLowerCase()
  if (!commit || !needle) return false
  if (needle.length >= MIN_HASH_PREFIX && HEX.test(needle) && commit.id.startsWith(needle)) return true
  return [commit.summary, commit.body ?? "", commit.author, commit.email].some(text => text.toLowerCase().includes(needle))
}

export function searchMatches(items: readonly GraphItem[], query: string): number[] {
  if (!query.trim()) return []
  return items.flatMap((item, index) => itemMatches(item, query) ? [index] : [])
}

export function matchBeyond(matches: readonly number[], current: number | null, direction: 1 | -1): number | null {
  if (current === null) return (direction === 1 ? matches[0] : matches.at(-1)) ?? null
  return (direction === 1 ? matches.find(index => index > current) : matches.findLast(index => index < current)) ?? null
}

export function shownRefs(refs: readonly GraphRef[]): GraphRef[] {
  return refs
    .filter(ref => ref.kind !== "head" || ref.name !== DETACHED_HEAD)
    .sort((left, right) => REF_ORDER[left.kind] - REF_ORDER[right.kind])
}

export function markerLabel(kind: GraphRow["kind"], upstream: string | null): string {
  if (kind === "outgoing") return TEXT.outgoing
  return upstream ? `${TEXT.incoming} (${upstream})` : TEXT.incoming
}

export function markerRange(kind: GraphRow["kind"], { head, upstream }: Pick<GitGraph, "head" | "upstream">): Range | null {
  const base = upstream?.merge_base
  const revision = kind === "incoming" ? upstream?.tip : kind === "outgoing" ? head : null
  return base && revision ? { base, revision } : null
}

export function fileQuery(file: { path: string; from?: string }, changes: { commit: string } | Range): DiffQuery {
  const place = { path: file.path, ...file.from === undefined ? {} : { from: file.from } }
  return "commit" in changes ? { ...place, target: "commit", revision: changes.commit } : { ...place, target: "range", base: changes.base, revision: changes.revision }
}

export type DiffLine =
  | { kind: "hunk"; key: string; text: string }
  | { kind: "context" | "added" | "removed"; key: string; old: number | null; new: number | null; text: string }
  | { kind: "fold"; key: string; count: number }

const textLines = (text: string) => text.split("\n").map(line => line.endsWith("\r") ? line.slice(0, -1) : line)

export function diffLines({ old, new: next, structure }: FileDiff, opened: ReadonlySet<string>): DiffLine[] {
  if (!structure) return []
  const before = textLines(old)
  const after = textLines(next)
  return structure.hunks.flatMap((hunk, hunkIndex) => {
    const lines: DiffLine[] = [{ kind: "hunk", key: `${hunkIndex}`, text: `@@ -${hunk.before_start} +${hunk.after_start} @@${hunk.scope ? ` ${hunk.scope}` : ""}` }]
    const folds = new Map(hunk.folds.map(([start, end]) => [start, end]))
    for (let index = 0; index < hunk.rows.length; index++) {
      const key = `${hunkIndex}:${index}`
      const foldEnd = folds.get(index)
      if (foldEnd !== undefined && !opened.has(key)) {
        lines.push({ kind: "fold", key, count: foldEnd - index })
        index = foldEnd - 1
        continue
      }
      const row = hunk.rows[index]!
      switch (row[0]) {
        case "=": lines.push({ kind: "context", key, old: row[1], new: row[2], text: after[row[2] - 1] ?? "" }); break
        case "~":
          lines.push({ kind: "removed", key: `${key}-`, old: row[1], new: null, text: before[row[1] - 1] ?? "" })
          lines.push({ kind: "added", key: `${key}+`, old: null, new: row[2], text: after[row[2] - 1] ?? "" })
          break
        case "-": lines.push({ kind: "removed", key, old: row[1], new: null, text: before[row[1] - 1] ?? "" }); break
        case "+": lines.push({ kind: "added", key, old: null, new: row[1], text: after[row[1] - 1] ?? "" }); break
      }
    }
    return lines
  })
}
