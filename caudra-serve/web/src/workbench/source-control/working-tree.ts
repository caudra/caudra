import { useEffect, useMemo } from "react"

import type { HostedWorkbench } from "../editors"
import { useFoldersWith, type Folders } from "../listings"

export const NOT_IN_WORKTREE = "Not in the working tree"
/** Joins paths into one key: no path holds it. */
const SEPARATOR = "\0"

/** Whether `path` is a file in the worktree as the listed folders in
 * `children` say, or the folder to list before that is known. A folder
 * listed only in part leaves its missing files present. */
export function inWorktree(children: Folders, path: string): boolean | string {
  const parts = path.split("/")
  let folder = ""
  for (const [index, part] of parts.entries()) {
    if (!Object.hasOwn(children, folder)) return folder
    const { entries, truncated } = children[folder]!
    const child = folder ? `${folder}/${part}` : part
    const entry = entries.find(entry => entry.path === child)
    if (!entry) return truncated
    if (index === parts.length - 1) return entry.kind !== "directory"
    if (entry.kind !== "directory") return false
    folder = child
  }
  return false
}

/** The folders to list before whether each of `paths` is in the worktree is known, as one key. */
function unlisted(children: Folders, paths: readonly string[]): string {
  return JSON.stringify([...new Set(paths.map(path => inWorktree(children, path)).filter(answer => typeof answer === "string"))])
}

/** The paths of `paths` the listed folders say the worktree lacks, as one key. */
function absentFrom(children: Folders, paths: readonly string[]): string {
  return paths.filter(path => inWorktree(children, path) === false).join(SEPARATOR)
}

/** Whether each of `paths` is a file in the worktree, listing the folders on
 * the way that the Files tree has not. A path not known yet counts as present.
 * A folder that lists redraws the caller only once it changes an answer. */
export function useInWorktree({ listings, loadChildren }: HostedWorkbench["workbench"], paths: readonly string[]): (path: string) => boolean {
  const folders = useFoldersWith(listings, children => unlisted(children, paths))
  const absent = useFoldersWith(listings, children => absentFrom(children, paths))
  useEffect(() => { for (const folder of JSON.parse(folders) as string[]) void loadChildren(folder) }, [folders, loadChildren])
  return useMemo(() => {
    const missing = new Set(absent.split(SEPARATOR))
    return (path: string) => !missing.has(path)
  }, [absent])
}
