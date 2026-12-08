import type { AppSource, SourceFile } from "@/apps/api"
import { shortDigest } from "@/apps/text"
import type { Context } from "@/composer/draft"

export type ChangeKind = "added" | "removed" | "changed"

/** One file a revision changed: `old` is null for a file it added, `next` for one it removed. */
export interface FileChange {
  path: string
  kind: ChangeKind
  old: SourceFile | null
  next: SourceFile | null
}

/** Lines picked in a file, numbered from 1. */
export interface PickedLines {
  text: string
  from: number
  to: number
}

const byPath = (source: AppSource | null) => new Map((source?.files ?? []).map((file) => [file.path, file]))

/** The files `next` changed against `base`, in path order. Against no base, every file is added. */
export function revisionChanges(base: AppSource | null, next: AppSource): FileChange[] {
  const before = byPath(base)
  const after = byPath(next)
  const paths = [...new Set([...before.keys(), ...after.keys()])].sort((left, right) => (left < right ? -1 : left > right ? 1 : 0))
  return paths.flatMap((path): FileChange[] => {
    const old = before.get(path) ?? null
    const latest = after.get(path) ?? null
    if (old && latest && old.sha256 === latest.sha256) return []
    return [{ path, kind: old === null ? "added" : latest === null ? "removed" : "changed", old, next: latest }]
  })
}

/** Lines of `path` in revision `revision` of app `app`, as a composer context that names all three. */
export function sourceContext(app: string, revision: string, path: string, picked: PickedLines): Context {
  const lines = picked.from === picked.to ? `${picked.from}` : `${picked.from}-${picked.to}`
  return {
    label: `app ${app}@${shortDigest(revision)}:${path}:${lines}`,
    text: picked.text,
    source: { kind: "file", uri: `app:${app}@${revision}/${path}`, line: picked.from },
  }
}
