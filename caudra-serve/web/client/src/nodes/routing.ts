import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode, NodeInstance, NodePolicy } from "@/nodes/api"
import type { AppState } from "@/store"

export const NO_INSTANCE = "No linked instance admits this request"

/** The chat socket a request goes over: the server's own, a linked node's
 * for what names no session, or one session's on a linked node, which the hub
 * routes to the process that holds it. */
export interface SocketTarget {
  node: NodeId
  session?: string
}

export function targetKey({ node, session }: SocketTarget): string {
  return session === undefined ? node : `${node}/${session}`
}

/** The socket `sessionId` goes over: the server's own for its own sessions,
 * else the session's own on its node. */
export function sessionTarget(state: Pick<AppState, "sessions">, sessionId: string | null): SocketTarget {
  return sessionId === null ? { node: SELF_NODE } : sessionOn(nodeOf(state.sessions[sessionId]), sessionId)
}

/** The socket `session` on `node` goes over. */
export function sessionOn(node: NodeId, session: string): SocketTarget {
  return node === SELF_NODE ? { node } : { node, session }
}

export function soleInstance(node: LinkedNode | undefined, instance?: string): NodeInstance | undefined {
  if (instance !== undefined) return node?.instances.find((candidate) => candidate.instance === instance)
  return node?.instances.length === 1 ? node.instances[0] : undefined
}

export function instancePolicy(node: LinkedNode | undefined, instance?: string): NodePolicy | null {
  return soleInstance(node, instance)?.policy ?? null
}

/** The directories `node` lets this server start sessions in: the roots of
 * each of its processes that starts them, once each. */
export function startRoots(node: LinkedNode | undefined): string[] {
  const starting = node?.instances.filter(({ policy }) => !policy.paused && policy.allow_new_sessions) ?? []
  return [...new Set(starting.flatMap(({ policy }) => policy.roots))]
}

function components(path: string, windows: boolean): string[] | null {
  const separator = windows ? /[\\/]/ : /\//
  const drive = windows && path[1] === ":"
  if (!separator.test(path[0] ?? "") && !(drive && separator.test(path[2] ?? ""))) return null
  const prefix = windows && path.startsWith("\\\\") ? 2 : Number(drive)
  const parts: string[] = []
  for (const part of path.split(separator)) {
    if (part === "" || part === ".") continue
    if (part === "..") {
      if (parts.length > prefix) parts.pop()
    } else parts.push(part)
  }
  return parts
}

export function withinRoot(path: string, root: string): boolean {
  const windows = root.startsWith("\\\\") || root[1] === ":"
  const child = components(path, windows)
  const parent = components(root, windows)
  return child !== null && parent !== null && parent.every((part, index) => child[index] === part)
}
