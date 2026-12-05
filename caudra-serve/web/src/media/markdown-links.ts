import { createContext } from "react"

import { markdownImagePath, type FileSource, type MediaSource, type RevisionSource } from "@/media/model"
import type { FragmentReveal } from "@/store/center"

/** Where a link in a Markdown file's preview leads: a place in the file itself, or another file
 * of its worktree and a place in it. */
export type DocumentLink = { kind: "anchor"; id: string } | { kind: "file"; path: string; fragment: string | null }

/** The place in the preview, by its fragment, that a link from another file asked for. */
export const PreviewFragment = createContext<FragmentReveal | null>(null)

function decoded(text: string): string | null {
  try {
    return decodeURIComponent(text)
  } catch {
    return null
  }
}

/** The file `target` names from the Markdown file at `file`: a worktree path from a worktree
 * path, where `/` starts at the worktree's top, and an absolute path from an absolute one. Null
 * for a web address and for a path that climbs above the top. */
export function besideFile(target: string, file: string): string | null {
  if (!target || target.startsWith("#") || target.startsWith("?")) return null
  const folder = file.split("/").slice(0, -1).join("/")
  if (file.startsWith("/")) return markdownImagePath(target, folder || "/")
  return markdownImagePath(target, `/${folder}`)?.slice(1) || null
}

/** Where `href` in the Markdown file at `file` leads, or null where it leads nowhere a preview
 * follows. */
export function documentLink(href: string, file: string): DocumentLink | null {
  const hash = href.indexOf("#")
  const fragment = hash === -1 ? null : decoded(href.slice(hash + 1)) || null
  if (hash === 0) return fragment === null ? null : { kind: "anchor", id: fragment }
  const path = besideFile(hash === -1 ? href : href.slice(0, hash), file)
  if (path === null) return null
  return path === file && fragment !== null ? { kind: "anchor", id: fragment } : { kind: "file", path, fragment }
}

/** The image `src` names from the Markdown file `source` holds, read as that file is. */
export function imageBeside(src: string, source: MediaSource): FileSource | RevisionSource | null {
  if (source.type === "media") return null
  const path = besideFile(src, source.path)
  if (path === null) return null
  return source.type === "file" ? { type: "file", path, worktreeId: source.worktreeId, node: source.node, instance: source.instance } : { ...source, path }
}
