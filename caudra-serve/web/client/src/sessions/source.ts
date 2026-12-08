import type { TabId } from "@/center/model"
import { nodeOf, type NodeId } from "@/lib/node"

/** What a person adds to a session from outside its chat. */
export type Source =
  | { kind: "file"; node: NodeId; instance?: string; root: string; path: string }
  /** A file by its absolute path, such as an artifact or a recording. */
  | { kind: "media"; node: NodeId; path: string }
  | { kind: "browser"; tab: TabId; node: NodeId; project: string }
  | { kind: "app"; app: string }
  | { kind: "integration"; connection: string; ref: string }
  | { kind: "other"; key: string }

export type WorktreeFile = Extract<Source, { kind: "file" }>

/** File `path` of `worktree`, as a source. */
export function worktreeFile(worktree: { node?: NodeId; instance?: string; root: string }, path: string): WorktreeFile {
  return { kind: "file", node: nodeOf(worktree), ...(worktree.instance === undefined ? {} : { instance: worktree.instance }), root: worktree.root, path }
}

/** One key per source, stable across loads, under which its chosen session is kept. */
export function sourceKey(source: Source): string {
  switch (source.kind) {
    case "file":
      return `file:${source.node}:${source.instance ?? ""}:${source.root}:${source.path}`
    case "media":
      return `media:${source.node}:${source.path}`
    case "browser":
      return `browser:${source.tab}`
    case "app":
      return `app:${source.app}`
    case "integration":
      return `integration:${source.connection}:${source.ref}`
    case "other":
      return `other:${source.key}`
  }
}

/** Where quotes from `sessionId` go when they go to another session, remembered apart from other
 * sources. */
export function quoteSource(sessionId: string): Source {
  return { kind: "other", key: `quote:${sessionId}` }
}
