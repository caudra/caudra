import type { NodeId } from "@/lib/node"
import type { Project } from "@/projects/api"
import type { OpenTarget } from "@/terminal/open"
import type { FilePlace } from "~/navigation/routes"

const WEB_LINK = /^https?:\/\/\S+$/i
export const OPEN_LINK_ASK = "Open this link?"
export const OPEN_LINK = "Open"
export const CANCEL_LINK = "Cancel"

/** Whether a link a terminal printed is a web page the app may hand to the browser. */
export function isWebLink(url: string): boolean {
  return WEB_LINK.test(url)
}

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
