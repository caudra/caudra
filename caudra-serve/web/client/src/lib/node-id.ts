import type { NodeId } from "./node"

export const NODE_ID_SOURCE = "(?:self|[A-Za-z0-9_-]{43})"
export const NODE_ID = new RegExp(`^${NODE_ID_SOURCE}$`)

export function isNodeId(value: string): value is NodeId {
  return NODE_ID.test(value)
}
