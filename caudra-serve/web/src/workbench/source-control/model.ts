import { changeTree, type ChangeNode } from "#web/changes/tree"
import type { GitEntry, GitRefs, GitStatus } from "@/workbench/schema"

export type GroupKey = "conflicts" | "staged" | "unstaged"
export type Status = GitEntry["status"]

export const GROUPS: { key: GroupKey; label: string }[] = [
  { key: "conflicts", label: "Merge Changes" },
  { key: "staged", label: "Staged Changes" },
  { key: "unstaged", label: "Changes" },
]

export const STATUS_NAMES: Record<Status, string> = { M: "Modified", A: "Added", D: "Deleted", R: "Renamed", U: "Untracked", "!": "Conflict" }

export type ChangeRow =
  | { kind: "folder"; path: string; name: string; depth: number; paths: string[]; open: boolean }
  | { kind: "file"; path: string; from?: string; name: string; directory: string; depth: number; status: Status; repository?: true }

/** The paths a change touches: its own, and the one a rename moved it from,
 * which staging, unstaging and discarding move along with it. A nested
 * repository touches none, as it can only be revealed. */
export function changePaths(change: { path: string; from?: string; repository?: true }): string[] {
  if (change.repository) return []
  return change.from ? [change.path, change.from] : [change.path]
}

/** A changed file's full name, `old → new` for a rename. */
export function changeTitle(change: { path: string; from?: string }): string {
  return change.from ? `${change.from} → ${change.path}` : change.path
}

/** A group's files. Untracked files sit among the changes, as their own group would only split one list in two. */
export function groupEntries(status: GitStatus | null, key: GroupKey): GitEntry[] {
  return key === "unstaged" ? [...status?.unstaged ?? [], ...status?.untracked ?? []] : status?.[key] ?? []
}

/** A group's rows: its files, or a tree of them with single-child folders
 * folded into one row and the folders in `closed` shut. */
export function changeRows(entries: readonly GitEntry[], tree: boolean, closed: ReadonlySet<string>): ChangeRow[] {
  if (!tree) return entries.map(entry => {
    const slash = entry.path.lastIndexOf("/")
    return fileRow(entry, entry.path.slice(slash + 1), slash < 0 ? "" : entry.path.slice(0, slash), 0)
  })
  const rows: ChangeRow[] = []
  const visit = (nodes: ChangeNode<GitEntry>[], depth: number) => {
    for (const node of nodes) {
      if (node.kind === "file") { rows.push(fileRow(node.change, node.name, "", depth)); continue }
      const open = !closed.has(node.path)
      rows.push({ kind: "folder", path: node.path, name: node.name, depth, paths: filesUnder(node), open })
      if (open) visit(node.children, depth + 1)
    }
  }
  visit(changeTree(entries), 0)
  return rows
}

export type ChangeLine =
  | { kind: "group"; key: string; group: GroupKey; label: string; entries: GitEntry[]; paths: string[]; open: boolean }
  | { kind: "change"; key: string; group: GroupKey; row: ChangeRow }

/** The Changes list: each group's header, with its rows under it while it is
 * open. Merge Changes and Staged Changes show only when they have files. */
export function changeLines(status: GitStatus, tree: boolean, collapsed: ReadonlySet<GroupKey>, closed: Partial<Record<GroupKey, ReadonlySet<string>>>): ChangeLine[] {
  return GROUPS.flatMap(({ key: group, label }): ChangeLine[] => {
    const entries = groupEntries(status, group)
    if (group !== "unstaged" && entries.length === 0) return []
    const open = !collapsed.has(group)
    const rows = open ? changeRows(entries, tree, closed[group] ?? new Set()) : []
    return [
      { kind: "group", key: group, group, label, entries, paths: entries.flatMap(changePaths), open },
      ...rows.map(row => ({ kind: "change" as const, key: `${group}:${row.kind}:${row.path}`, group, row })),
    ]
  })
}

/** The paths a line stages, unstages or discards. */
export function linePaths(line: ChangeLine): string[] {
  if (line.kind === "group") return line.paths
  return line.row.kind === "file" ? changePaths(line.row) : line.row.paths
}

/** The line holding `lines[index]`: its folder or its group's header, or -1 for a header. */
export function parentLine(lines: readonly ChangeLine[], index: number): number {
  const depth = lineDepth(lines[index]!)
  for (let at = index - 1; at >= 0; at--) if (lineDepth(lines[at]!) < depth) return at
  return -1
}

/** `set` with `value` added, or removed when it was there. */
export function toggled<T>(set: ReadonlySet<T>, value: T): ReadonlySet<T> {
  const next = new Set(set)
  if (!next.delete(value)) next.add(value)
  return next
}

/** How deep a line nests: a group's header at the top, its rows below it. */
export function lineDepth(line: ChangeLine): number {
  return line.kind === "group" ? 0 : line.row.depth + 1
}

function fileRow(entry: GitEntry, name: string, directory: string, depth: number): ChangeRow {
  return { kind: "file", path: entry.path, from: entry.from, name, directory, depth, status: entry.status, repository: entry.repository }
}

function filesUnder(node: ChangeNode<GitEntry>): string[] {
  return node.kind === "file" ? changePaths(node.change) : node.children.flatMap(filesUnder)
}

/** How to commit: `all` takes every tracked change along, as `git commit -a`
 * does, and `push` pushes once committed. */
export type CommitMode = { amend?: boolean; all?: boolean; push?: boolean }

export function commitLabel({ amend, all, push }: CommitMode): string {
  return `Commit${all ? " Tracked" : ""}${amend ? " (Amend)" : ""}${push ? " & Push" : ""}`
}

/** What the Commit button does: commit the staged changes, or every tracked
 * change when nothing is staged. */
export function primaryCommit(status: GitStatus | null): CommitMode {
  return !status?.staged.length && status?.unstaged.length ? { all: true } : {}
}

/** Why committing as `mode` can't run now, the first reason that applies, or null when it can. */
export function commitBlocker(status: GitStatus | null, message: string, running: string | null, { amend, all }: CommitMode = {}): string | null {
  if (status?.conflicts.length) return "Resolve the merge conflicts and stage the files first"
  if (running) return `Wait for ${running} to finish`
  if (!amend && !status?.staged.length && !(all && status?.unstaged.length)) return all ? "No tracked file has changes to commit" : "Stage changes to commit"
  if (!amend && !message.trim()) return "Type a commit message"
  return null
}

export type Sync =
  | { kind: "loading" }
  | { kind: "detached" }
  | { kind: "no-remote" }
  | { kind: "publish" }
  | { kind: "sync"; ahead: number; behind: number }
  | { kind: "fetch" }

/** What the sync button does for the checked-out branch: publish it when it
 * tracks nothing that exists, pull and push when it and its upstream differ,
 * or fetch when they match. */
export function syncState(refs: GitRefs | null): Sync {
  if (!refs) return { kind: "loading" }
  if (refs.current === null) return { kind: "detached" }
  if (!refs.upstream?.tip) return refs.remote_names.length ? { kind: "publish" } : { kind: "no-remote" }
  const { ahead, behind } = refs.upstream
  return ahead || behind ? { kind: "sync", ahead, behind } : { kind: "fetch" }
}

export const SYNC_BLOCKED: Partial<Record<Sync["kind"], string>> = {
  loading: "Loading branches…",
  detached: "HEAD is detached. Switch to a branch to sync it",
  "no-remote": "This repository has no remote to publish to",
}

export function syncLabel(sync: Sync): string {
  switch (sync.kind) {
    case "publish": return "Publish Branch"
    case "sync": return `Synchronize Changes ${sync.behind}↓ ${sync.ahead}↑`
    default: return "Fetch"
  }
}
