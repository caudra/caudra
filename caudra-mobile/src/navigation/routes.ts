import type { NodeId } from "@/lib/node"
import type { PushTarget } from "@/push/route"

export const HOME_ROUTE = "/"
export const INBOX_ROUTE = "/inbox"
export const PAIR_ROUTE = "/pair"
export const SETTINGS_ROUTE = "/settings"
export const NEW_SESSION_ROUTE = "/new" as const
const CHAT_ROUTE = "/n/[node]/s/[session]" as const
const FILE_ROUTE = "/files/[node]/[worktree]" as const
const CHANGES_ROUTE = "/changes/[node]/[session]" as const
const TERMINAL_ROUTE = "/terminal/[node]/[id]" as const

export interface FilePlace {
  node: NodeId
  instance?: string
  worktree: string
  /** The file's path in the worktree, as the workbench API names it. */
  path: string
  line?: number
}

export function chatHref(node: NodeId, session: string) {
  return { pathname: CHAT_ROUTE, params: { node, session } }
}

/** The new session screen, carrying the draft `handOff` kept under `share`. */
export function newSessionHref(share: string) {
  return { pathname: NEW_SESSION_ROUTE, params: { share } }
}

export function fileHref({ node, instance, worktree, path, line }: FilePlace) {
  return {
    pathname: FILE_ROUTE,
    params: { node, worktree, path, ...(instance === undefined ? {} : { instance }), ...(line === undefined ? {} : { line: String(line) }) },
  }
}

export function changesHref(node: NodeId, session: string) {
  return { pathname: CHANGES_ROUTE, params: { node, session } }
}

/** Where a tap on a push opens: a session's chat, the inbox, or the settings for a push without a target. */
export function pushHref(target: PushTarget | null) {
  if (target === null) return SETTINGS_ROUTE
  return target.kind === "session" ? chatHref(target.route.node, target.route.session) : INBOX_ROUTE
}

export function terminalHref(node: NodeId, id: number) {
  return { pathname: TERMINAL_ROUTE, params: { node, id: String(id) } }
}
