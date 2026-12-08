import { isSidecar, originalPath, sidecarPath } from "@/annotate/sidecar"
import type { DiffTarget } from "@/center/model"
import { errorMessage } from "@/lib/error-message"
import { isAbsolute, within } from "@/lib/paths"
import { inProject, placeLabel, type Project, type Worktree } from "@/projects/api"
import type { FileRead } from "./client"
import type { GitEntry, GitStatus, Stream, Tree, TreeEntry } from "./schema"

export const SHORT_HASH = 7
export const PICK_WORKTREE = "Pick a project or worktree to browse its files and changes."
/** What a tab streaming a file says once the file has left the version it shows. */
export const CHANGED_ON_DISK = "The file changed on disk."
export const OUTSIDE_PROJECTS =
  "This session runs outside every listed project. Pick a project or worktree to browse its files and changes. The session keeps running."

export function notListed(label: string): string {
  return `${label} is not in a listed project. Pick a project or worktree to browse its files and changes.`
}

export function notARepository(name: string): string {
  return `${name} is not a Git repository, so there are no changes to show.`
}

/** The folder of each project outside git, one object per listing, so a
 * store selector that answers it stays stable. */
const folders = new WeakMap<Project, Worktree>()

/** `project` as the workbench browses it: as a folder when it is outside git. */
export function folderOf(project: Project): Worktree {
  let folder = folders.get(project)
  if (!folder) {
    folder = { id: project.id, root: project.root, branch: null, main: true, sessions: project.sessions, node: project.node, instance: project.instance, folder: true }
    folders.set(project, folder)
  }
  return folder
}

/** The checkouts of `project`, or the project itself as a folder outside git. */
export function browsable(project: Project): Worktree[] {
  return project.worktrees ?? [folderOf(project)]
}

export type TreeRow = TreeEntry & { label: string; depth: number; parents: string[]; expanded: boolean; annotated?: true }
export type TextSnapshot = { kind: "text"; contents: string; hash: string }
/** A PDF, audio or video file past what a read holds, which its viewer streams at the version a
 * probe named. It has no hash until a read at that version hashes it. */
export type StreamSnapshot = Stream & { kind: "stream"; hash?: undefined }
export type Snapshot = TextSnapshot | { kind: "binary"; bytes: number; contentType: string; hash: string } | StreamSnapshot
export type Document = {
  path: string
  snapshot: Snapshot | null
  draft: string
  revision: number
  saving: boolean
  issue: "external" | "conflict" | "removed" | null
  error: string | null
}

export function selectedWorktree(projects: Project[] | null, sessionId: string | null, cwd: string | null, instance?: string): Worktree | null {
  const worktrees = projects?.flatMap(browsable).filter(tree => instance === undefined || tree.instance === instance) ?? []
  const listed = worktrees.find(tree => sessionId !== null && tree.sessions.some(session => session.id === sessionId))
  if (listed) return listed
  return worktrees.filter(tree => cwd !== null && within(tree.root, cwd))
    .sort((a, b) => b.root.length - a.root.length)[0] ?? null
}

/** The worktree whose board the palette opens: `worktree`, else the main
 * checkout of the first git project among `places` that holds its directory. */
export function boardWorktree(worktree: Worktree | null, places: { projects: Project[] | null; cwd: string | null }[]): Worktree | null {
  if (worktree !== null) return worktree
  for (const { projects, cwd } of places) {
    const main = cwd === null ? undefined : projects?.find(project => project.worktrees !== null && inProject(project, cwd))?.worktrees?.find(tree => tree.main)
    if (main !== undefined) return main
  }
  return null
}

/** Why {@link selectedWorktree} found none, or null while the projects are listed. */
export function noWorktreeReason(projects: Project[] | null, sessionId: string | null, cwd: string | null): string | null {
  if (sessionId === null && cwd === null) return PICK_WORKTREE
  if (projects === null) return null
  return cwd === null || sessionId !== null ? OUTSIDE_PROJECTS : notListed(placeLabel(cwd, projects))
}

export function fileLocation(value: string): { path: string; line: number } {
  const match = /^(.*):(\d+)$/.exec(value)
  return match && match[1] ? { path: match[1], line: Math.max(1, Math.min(Number(match[2]), Number.MAX_SAFE_INTEGER)) } : { path: value, line: 1 }
}

/** `path` relative to `root`: a relative path as it is, an absolute one inside `root` without it,
 * and null for an absolute path elsewhere or `root` itself. */
export function pathBelow(root: string, path: string): string | null {
  if (!isAbsolute(path)) return path
  return within(root, path) ? path.slice(root.length).replace(/^\/+/, "") || null : null
}

/** The folder among `folders` that holds absolute `path` most closely, and `path` below it. */
export function folderHolding<T extends { root: string }>(path: string, folders: readonly T[]): { folder: T; path: string } | null {
  if (!isAbsolute(path)) return null
  for (const folder of [...folders].sort((a, b) => b.root.length - a.root.length)) {
    const below = pathBelow(folder.root, path)
    if (below !== null) return { folder, path: below }
  }
  return null
}

/** Every changed file with the diff it opens, in the order the Changes panel lists them. */
export function changedFiles(status: GitStatus | null): { path: string; from?: string; target: Exclude<DiffTarget, "commit" | "revision"> }[] {
  return [
    ...(status?.staged ?? []).map(entry => ({ path: entry.path, from: entry.from, target: "staged" as const })),
    ...[...status?.conflicts ?? [], ...status?.unstaged ?? [], ...status?.untracked ?? []].map(entry => ({ path: entry.path, from: entry.from, target: "working" as const })),
  ]
}

/** How a file tree orders each folder: as listed, or with its files newest first. */
export type TreeOrder = "name" | "newest"

/** `entries` with folders first as listed, then files newest first, by name where they tie. */
function newestFirst(entries: TreeEntry[]): TreeEntry[] {
  const folders = entries.filter(entry => entry.kind === "directory")
  const files = entries.filter(entry => entry.kind !== "directory")
    .sort((a, b) => (b.modified_ms ?? 0) - (a.modified_ms ?? 0) || a.path.localeCompare(b.path))
  return [...folders, ...files]
}

/** The rows the tree shows. A file with notes beside it is `annotated`, and the notes file is listed
 * only with `sidecars`, or when the file it annotates is not beside it. */
export function projectTree(children: Record<string, Tree>, expanded: ReadonlySet<string>, order: TreeOrder = "name", sidecars = true): TreeRow[] {
  const rows: TreeRow[] = []
  function visit(parent: string, depth: number) {
    const entries = children[parent]?.entries ?? []
    const paths = new Set(entries.map(entry => entry.path))
    for (const entry of order === "newest" ? newestFirst(entries) : entries) {
      if (!sidecars && isSidecar(entry.path) && paths.has(originalPath(entry.path))) continue
      const annotated = entry.kind !== "directory" && paths.has(sidecarPath(entry.path))
      let last = entry
      const parents = [entry.path]
      const labels = [entry.path.split("/").at(-1)!]
      while (last.kind === "directory" && !last.symlink) {
        const child = Object.hasOwn(children, last.path) ? children[last.path] : undefined
        if (!child || child.truncated || child.entries.length !== 1 || child.entries[0].kind !== "directory" || child.entries[0].symlink) break
        last = child.entries[0]
        parents.push(last.path)
        labels.push(last.path.split("/").at(-1)!)
      }
      const open = parents.some(path => expanded.has(path))
      rows.push({ ...last, parents, label: labels.join("/"), depth, expanded: open, ...(annotated && { annotated: true as const }) })
      if (last.kind === "directory" && open) visit(last.path, depth + 1)
    }
  }
  visit("", 0)
  return rows
}

export function statusDecorations(status: GitStatus | null): Map<string, GitEntry["status"]> {
  const result = new Map<string, GitEntry["status"]>()
  for (const entry of [...status?.untracked ?? [], ...status?.staged ?? [], ...status?.unstaged ?? [], ...status?.conflicts ?? []]) {
    result.set(entry.path, entry.status)
    const parts = entry.path.split("/")
    while (parts.length > 1) {
      parts.pop()
      const parent = parts.join("/")
      result.set(parent, result.has(parent) && result.get(parent) !== entry.status ? "M" : entry.status)
    }
  }
  return result
}

export function dirty(document: Document): boolean {
  return document.snapshot?.kind === "text" && document.draft !== document.snapshot.contents
}

export function snapshot(read: Exclude<FileRead, { status: 304 }>): Snapshot {
  if (read.binary) return { kind: "binary", bytes: read.bytes.byteLength, contentType: read.contentType, hash: read.hash }
  try {
    return { kind: "text", contents: new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(read.bytes), hash: read.hash }
  } catch {
    return { kind: "binary", bytes: read.bytes.byteLength, contentType: read.contentType, hash: read.hash }
  }
}

/** `document` holding `next`. A stream at the version it holds only clears a failed read, so a
 * changed file stays noticed until its new version arrives or `reload` asks for it. */
export function receiveSnapshot(document: Document, next: Snapshot, reload = false): Document {
  if (!reload && !document.error && next.kind === "stream" && document.snapshot?.kind === "stream" && next.version === document.snapshot.version) return document
  if (!reload && (dirty(document) || document.saving) && !(next.kind === "text" && next.contents === document.draft)) {
    return next.hash === document.snapshot?.hash ? document : { ...document, issue: document.issue === "conflict" ? "conflict" : "external" }
  }
  const draft = next.kind === "text" ? next.contents : ""
  return { ...document, snapshot: next, draft, revision: document.revision + Number(draft !== document.draft), issue: null, error: null }
}

export function savedDocument(document: Document, contents: string, hash: string): Document {
  return { ...document, snapshot: { kind: "text", contents, hash }, saving: false, issue: null, error: null }
}

export function saveFailure(document: Document, error: unknown): Document {
  const conflict = error instanceof Error && "status" in error && error.status === 412
  return { ...document, saving: false, issue: conflict ? "conflict" : document.issue, error: conflict ? null : errorMessage(error) }
}
