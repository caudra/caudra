import type { NodeId } from "@/lib/node"
import type { Worktree } from "@/projects/api"
import { VERSION_FIELD } from "@/workbench/schema"
import { mediaUrl } from "./schema"
import { revisionUrl, worktreeImageUrl, type FileSource, type MediaSource } from "./model"

/** The query field naming the root session a stored image shows in. */
export const SESSION_FIELD = "in_session"

export type MediaWorktree = Pick<Worktree, "id" | "root" | "node">

export function sourceUrl(source: MediaSource, tree: MediaWorktree | null = null, node?: NodeId): string {
  node = source.node ?? tree?.node ?? node
  if (source.type === "media") return mediaUrl(source.sha256, node)
  if (source.type === "revision") return revisionUrl({ ...source, node })
  const url = worktreeImageUrl(
    source.path,
    source.worktreeId ? { id: source.worktreeId, root: "" } : tree,
    node
  )
  if (!url) throw new Error("This file is outside the current worktree.")
  return url
}

/** Where a viewer reads the worktree file `source` names in ranges: a preview, which a `HEAD`
 * probes for the file's version, and which serves the ranges of `version` alone. */
export function previewSourceUrl(
  source: FileSource,
  tree: MediaWorktree | null = null,
  node?: NodeId,
  version?: string
): string {
  const [read, query] = sourceUrl(source, tree, node).split("?")
  const parameters = new URLSearchParams(query)
  if (version !== undefined) parameters.set(VERSION_FIELD, version)
  return `${read.replace(/\/read$/, "/preview")}?${parameters}`
}
