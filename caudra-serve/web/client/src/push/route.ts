import type { NodeId } from "@/lib/node"
import { parseNodeId } from "@/lib/node-id"

export interface PushRoute {
  node: NodeId
  session: string
}

/** Where a tap on a push leads: a session's chat, or the hub's inbox. */
export type PushTarget = { kind: "session"; route: PushRoute } | { kind: "inbox" }

/** The id of the push that tells something waits in the inbox for review. */
export const REVIEW_PUSH_ID = "review"
/** What the id of the push of an app's notification starts with, before the app's name. */
export const APP_PUSH_ID_PREFIX = "app:"
const SESSION_PATH = /^\/n\/([^/]+)\/s\/([^/]+)$/
const APP_PATH = /^\/app\/([a-z][a-z\d_]{0,31})$/
const INBOX_PATH = "/inbox"
const SCHEME = /^[a-z][a-z\d+.-]*:\/\//i
const INVALID_SEGMENT = /[/?#\\\u0000-\u001f]/

const pushPath = (value: string) => value.replace(SCHEME, "/").replace(/^\/\/+/, "/")

export function parsePushRoute(value: string): PushRoute | null {
  const match = SESSION_PATH.exec(pushPath(value))
  if (!match) return null
  try {
    const node = parseNodeId(decodeURIComponent(match[1]!))
    const session = decodeURIComponent(match[2]!)
    if (node === null || !session || session === "." || session === ".." || INVALID_SEGMENT.test(session)) return null
    return { node, session }
  } catch {
    return null
  }
}

export function pushTarget(value: string): PushTarget | null {
  if (pushPath(value) === INBOX_PATH) return { kind: "inbox" }
  const route = parsePushRoute(value)
  return route && { kind: "session", route }
}

/** Where the alert a push carries leads, unless it is not one the server
 * sends: a session alert names its session, and a review alert the inbox. */
export function alertTarget(alert: unknown): PushTarget | null {
  if (typeof alert !== "object" || alert === null) return null
  const { id, title, body, url } = alert as Record<string, unknown>
  if (typeof url !== "string" || typeof title !== "string" || typeof body !== "string") return null
  const target = pushTarget(url)
  if (target?.kind === "inbox") return id === REVIEW_PUSH_ID ? target : null
  return target?.route.session === id ? target : null
}

/** The app whose page a push's url opens. */
export function pushApp(value: string): string | null {
  return APP_PATH.exec(pushPath(value))?.[1] ?? null
}

/** The app whose notification a push carries, unless it is not one the server sends. */
export function appAlert(alert: unknown): string | null {
  if (typeof alert !== "object" || alert === null) return null
  const { id, title, body, url } = alert as Record<string, unknown>
  if (typeof id !== "string" || typeof url !== "string" || typeof title !== "string" || typeof body !== "string") return null
  const app = pushApp(url)
  return app && id.startsWith(`${APP_PUSH_ID_PREFIX}${app}:`) ? app : null
}

/** How a browser shows an alert the server sent: without a sound when the server marked it quiet, as during the device's quiet hours. */
export function alertOptions(alert: { id: string; body: string; url: string; quiet?: unknown }) {
  return { body: alert.body, tag: alert.id, data: alert.url, silent: alert.quiet === true }
}
