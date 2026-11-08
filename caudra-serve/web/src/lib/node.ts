import { z } from "zod"

/** A node's id as a URL holds it: `self`, the server's own, or the 43
 * characters of a linked process's key fingerprint. */
export const NODE_ID_SOURCE = "(?:self|[A-Za-z0-9_-]{43})"
export const nodeIdSchema = z.string().regex(new RegExp(`^${NODE_ID_SOURCE}$`)).brand<"NodeId">()
/** A node that holds sessions: the server itself, or a process linked to it. */
export type NodeId = z.infer<typeof nodeIdSchema>
/** The node the server holds in its own process. */
export const SELF_NODE = nodeIdSchema.parse("self")

/** Where the server serves a node's sessions, projects, files, terminals,
 * media and browser. */
export function nodePrefix(node: NodeId = SELF_NODE): string {
  return `/api/n/${node}`
}

/** The node something listed belongs to: the server's own unless it names
 * another. */
export function nodeOf(owner: { node?: NodeId } | null | undefined): NodeId {
  return owner?.node ?? SELF_NODE
}
