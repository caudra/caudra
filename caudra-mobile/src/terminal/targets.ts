import type { NodeId } from "@/lib/node"
import type { OpenTarget } from "@/terminal/open"
import type { FilePlace } from "~/navigation/routes"

export const OPEN_LINK_ASK = "Open this link?"
export const OPEN_LINK = "Open"
export const CANCEL_LINK = "Cancel"

/** Where the file the server found for a terminal on `node` opens. */
export function targetPlace(node: NodeId, target: OpenTarget): FilePlace {
  return {
    node,
    worktree: target.worktree,
    path: target.path,
    ...(target.line === null ? {} : { line: target.line }),
  }
}
