import { useEffect } from "react"

import type { HostedWorkbench } from "../editors"
import type { Tree } from "@/workbench/schema"

export const NOT_IN_WORKTREE = "Not in the working tree"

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
  const answers = new Map(paths.map(path => [path, inWorktree(children, path)]))
  const folders = [...new Set([...answers.values()].filter(answer => typeof answer === "string"))]
  const key = folders.join("\n")
  useEffect(() => { for (const folder of folders) void loadChildren(folder) }, [key, loadChildren])
  return path => answers.get(path) !== false
}
