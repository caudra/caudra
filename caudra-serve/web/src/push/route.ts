import type { NodeId } from "@/lib/node"
import { isNodeId } from "@/lib/node-id"

export interface PushRoute {
  node: NodeId
  session: string
}

const SESSION_PATH = /^\/n\/([^/]+)\/s\/([^/]+)$/
const SCHEME = /^[a-z][a-z\d+.-]*:\/\//i
const INVALID_SEGMENT = /[/?#\\\u0000-\u001f]/

export function parsePushRoute(value: string): PushRoute | null {
  const path = value.replace(SCHEME, "/").replace(/^\/\/+/, "/")
  const match = SESSION_PATH.exec(path)
  if (!match) return null
  try {
    const node = decodeURIComponent(match[1]!)
    const session = decodeURIComponent(match[2]!)
    if (!isNodeId(node) || !session || session === "." || session === ".." || INVALID_SEGMENT.test(session)) return null
    return { node, session }
  } catch {
    return null
  }
}
