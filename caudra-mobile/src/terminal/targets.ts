import type { NodeId } from "@/lib/node"
import type { Project } from "@/projects/api"
import type { OpenTarget } from "@/terminal/open"
import type { FilePlace } from "~/navigation/routes"

export const OPEN_LINK_ASK = "Open this link?"
export const OPEN_LINK = "Open"
export const CANCEL_LINK = "Cancel"

/** Where the file the server found for a terminal on `node` opens, in the instance that lists its worktree. */
export function targetPlace(projects: Project[] | null, node: NodeId, target: OpenTarget): FilePlace {
  const instance = projects?.flatMap((project) => project.worktrees ?? []).find((tree) => tree.id === target.worktree)?.instance
  return {
    node,
    worktree: target.worktree,
    path: target.path,
    ...(instance === undefined ? {} : { instance }),
    ...(target.line === null ? {} : { line: target.line }),
  }
}
