import type { WorktreeRef } from "@/center/model"
import { handoffPlaceSchema, handoffSourceSchema, type HandoffSource } from "@/dispatch/handoff"
import type { NodeId } from "@/lib/node"
import type { LinkParams } from "@/navigation/prompt-link"
import type { PushTarget } from "@/push/route"

export const HOME_ROUTE = "/"
export const INBOX_ROUTE = "/inbox"
export const PAIR_ROUTE = "/pair"
export const SETTINGS_ROUTE = "/settings"
export const DEVICES_ROUTE = "/devices"
export const ARCHIVED_ROUTE = "/archived"
export const USAGE_ROUTE = "/usage"
export const TERMINALS_ROUTE = "/terminals"
const NOTIFICATION_CHECK_ROUTE = "/notification-check" as const
export const NEW_SESSION_ROUTE = "/new" as const
const CHAT_ROUTE = "/n/[node]/s/[session]" as const
const FILE_ROUTE = "/files/[node]/[worktree]" as const
const CHANGES_ROUTE = "/changes/[node]/[session]" as const
const TERMINAL_ROUTE = "/terminal/[node]/[id]" as const
const WATCH_ROUTE = "/watch/[id]" as const
const QUEUE_ROUTE = "/queue/[node]/[worktree]" as const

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

/** The notification check of paired server `server`. */
export function notificationCheckHref(server: string) {
  return { pathname: NOTIFICATION_CHECK_ROUTE, params: { server } }
}

export function watchHref(id: string) {
  return { pathname: WATCH_ROUTE, params: { id } }
}

/** The new session screen, carrying the draft `handOff` kept under `share`. */
export function newSessionHref(share: string) {
  return { pathname: NEW_SESSION_ROUTE, params: { share } }
}

/** The new session screen, offering a session started from `source`. */
export function handoffHref(source: HandoffSource) {
  return { pathname: NEW_SESSION_ROUTE, params: { handoff: JSON.stringify(source) } }
}

/** The source a new session screen's `handoff` parameter names, or undefined when it names none well formed. */
export function handoffOf(params: LinkParams): HandoffSource | undefined {
  if (typeof params.handoff !== "string") return undefined
  try {
    const source = handoffSourceSchema.safeParse(JSON.parse(params.handoff))
    return source.success ? source.data : undefined
  } catch {
    return undefined
  }
}

/** The checkout a project queue screen's parameters name, or undefined when they name none well formed. */
export function queuePlaceOf(params: Record<string, string | string[] | undefined>): WorktreeRef | undefined {
  const place = handoffPlaceSchema.safeParse(params)
  return place.success ? place.data : undefined
}

/** The open board cards and issues of the project `place` checks out. */
export function queueHref({ node, instance, worktree }: WorktreeRef) {
  return { pathname: QUEUE_ROUTE, params: { node, worktree, ...(instance === undefined ? {} : { instance }) } }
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
