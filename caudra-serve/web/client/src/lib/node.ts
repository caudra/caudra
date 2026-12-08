import { z } from "zod"
import { canonicalNodeId, canonicalNodeKey, NODE_ID } from "./node-id"
export { NODE_ID_SOURCE, shortNodeId } from "./node-id"

/** A node's id as a URL holds it: `self`, the server's own, or a linked
 * process's `node_` id. A 43-character key fingerprint, the form node ids
 * once had, parses as the node id it stands for. */
export const nodeIdSchema = z.string().regex(NODE_ID).transform(canonicalNodeId).brand<"NodeId">()
/** A node that holds sessions: the server itself, or a process linked to it. */
export type NodeId = z.infer<typeof nodeIdSchema>
/** The node the server holds in its own process. */
export const SELF_NODE = nodeIdSchema.parse("self")

const NODES_PREFIX = "/api/n/"
const FRAMES_PREFIX = "/f/"

/** Where the server serves a node's sessions, projects, files, terminals,
 * media and browser. */
export function nodePrefix(node: NodeId = SELF_NODE): string {
  return `${NODES_PREFIX}${node}`
}

/** `path` with the node id after the node prefix in its canonical form, so a
 * path saved before node ids took their `node_` form names the same node. */
export function canonicalNodePath(path: string): string {
  return path.startsWith(NODES_PREFIX) ? `${NODES_PREFIX}${canonicalNodeKey(path.slice(NODES_PREFIX.length))}` : path
}

/** Where the server serves the frame content at `path`, a path under a
 * node's prefix: what a frame, a media element or a download opens with
 * the ticket in its URL. */
export function framePath(path: string): string {
  return path.startsWith(NODES_PREFIX) ? `${FRAMES_PREFIX}${path.slice(NODES_PREFIX.length)}` : path
}

/** The node something listed belongs to: the server's own unless it names
 * another. */
export function nodeOf(owner: { node?: NodeId } | null | undefined): NodeId {
  return owner?.node ?? SELF_NODE
}
