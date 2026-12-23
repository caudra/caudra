import { isSidecar, originalPath } from "@/annotate/sidecar"
import { baseName, within } from "@/lib/paths"
import type { TreeEntry } from "@/workbench/schema"

const COPIED_NAME = / copy(?: \d+)?$/

export type MovedEntry = Pick<TreeEntry, "path" | "kind">

/** An entry and the path it goes to. */
export type Move = { from: string; to: string; kind: TreeEntry["kind"] }

/** The path of `name` in `folder`, the root when empty. */
export function pathIn(folder: string, name: string): string {
  return folder ? `${folder}/${name}` : name
}

const folderOf = (path: string) => path.slice(0, Math.max(0, path.lastIndexOf("/")))

/** What dropping `entries` on `folder` moves, or copies when `copy`, or nothing when it can take none.
 * An entry goes with a picked folder that holds it, and notes go with their file. An entry moved to
 * the folder it is in stays, while one copied there is left its own path, for {@link freeName}. */
export function planMoves(entries: MovedEntry[], folder: string, copy: boolean): Move[] {
  if (entries.some(({ path, kind }) => kind === "directory" && within(path, folder))) return []
  const picked = new Set(entries.map(({ path }) => path))
  return entries
    .filter(({ path }) => !entries.some((other) => other.path !== path && within(other.path, path)))
    .filter(({ path }) => !isSidecar(path) || !picked.has(originalPath(path)))
    .filter(({ path }) => copy || folderOf(path) !== folder)
    .map(({ path, kind }) => ({ from: path, to: pathIn(folder, baseName(path)), kind }))
}

/** A name for a copy of `name` that `taken` lacks: `main copy.ts`, then `main copy 2.ts`. */
export function freeName(name: string, directory: boolean, taken: ReadonlySet<string>): string {
  const dot = directory ? -1 : name.lastIndexOf(".")
  const extension = dot > 0 ? name.slice(dot) : ""
  const stem = name.slice(0, name.length - extension.length).replace(COPIED_NAME, "")
  for (let number = 1; ; number++) {
    const free = `${stem} copy${number === 1 ? "" : ` ${number}`}${extension}`
    if (!taken.has(free)) return free
  }
}
