import { useEffect, useMemo } from "react"

import type { HostedWorkbench } from "../editors"
import type { Tree } from "@/workbench/schema"

export const NOT_IN_WORKTREE = "Not in the working tree"
/** Joins paths into one key: no path holds it. */
const SEPARATOR = "\0"

/** Whether `path` is a file in the worktree as the listed folders in
 * `children` say, or the folder to list before that is known. A folder
 * listed only in part leaves its missing files present. */
export function inWorktree(children: Record<string, Tree>, path: string): boolean | string {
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

/** Whether each of `paths` is a file in the worktree, listing the folders on
 * the way that the Files tree has not. A path not known yet counts as present. */
export function useInWorktree({ children, loadChildren }: HostedWorkbench["workbench"], paths: readonly string[]): (path: string) => boolean {
  const answers = paths.map(path => inWorktree(children, path))
  const folders = [...new Set(answers.filter(answer => typeof answer === "string"))]
  const key = folders.join(SEPARATOR)
  useEffect(() => { for (const folder of folders) void loadChildren(folder) }, [key, loadChildren])
  const absent = paths.filter((_, index) => answers[index] === false).join(SEPARATOR)
  return useMemo(() => {
    const missing = new Set(absent.split(SEPARATOR))
    return (path: string) => !missing.has(path)
  }, [absent])
}
