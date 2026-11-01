import type { StateCreator } from "zustand/vanilla"

import type { LinkEnd } from "@/lib/link-end"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { LinkingUnavailable, nodesApi, type Invitation, type LinkedNode } from "@/nodes/api"
import type { AppState } from "@/store"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

/** The nodes the hub listed, or why it links none now. */
export type NodeListing = { kind: "listed"; nodes: LinkedNode[] } | { kind: "unavailable"; reason: string }

/** How a linked node that holds a session reaches the page, worst first. */
export type Reach = LinkEnd | "reconnecting" | "offline" | "paused" | "online"

/** The linked machine a session or panel works on: its name, and how it reaches the page. */
export interface Machine {
  node: NodeId
  label: string
  reach: Reach
}

const SHORT_ID = 8

function listedNode(state: Pick<NodesState, "nodeListing">, node: NodeId): LinkedNode | undefined {
  const listing = state.nodeListing
  return listing?.kind === "listed" ? listing.nodes.find((linked) => linked.id === node) : undefined
}

/** The node's name as the hub lists it, or the start of its id until listed. */
export function nodeLabel(state: Pick<NodesState, "nodeListing">, node: NodeId): string {
  return listedNode(state, node)?.label ?? `${node.slice(0, SHORT_ID)}…`
}

/** The linked machine `node` names, or null for the server's own. A
 * session's own status says best whether its holder is offline. */
export function machineOf(state: AppState, node: NodeId, sessionId: string | null = null): Machine | null {
  if (node === SELF_NODE) return null
  return { node, label: nodeLabel(state, node), reach: reachOf(state, node, sessionId) }
}

function reachOf(state: AppState, node: NodeId, sessionId: string | null): Reach {
  const chat = state.nodeChats[node]
  const listed = listedNode(state, node)
  if (chat?.ended) return chat.ended
  if ((sessionId !== null && state.statuses[sessionId]?.offline) || listed?.online === false) return "offline"
  if (chat?.connection === "reconnecting" || chat?.connection === "connecting") return "reconnecting"
  if (listed?.policy?.paused) return "paused"
  return "online"
}

export interface NodesState {
  /** Once listed. */
  nodeListing: NodeListing | null
  /** What the hub last refused, beside the list it keeps. */
  nodesError: string | null
  refreshNodes: () => Promise<void>
  /** False when the hub refused, which `nodesError` then names. */
  renameNode: (id: NodeId, label: string) => Promise<boolean>
  /** Closes every link and socket of the node; it cannot link again. */
  revokeNode: (id: NodeId) => Promise<void>
  /** Mints an invitation that pairs one node once; throws what the hub said. */
  inviteNode: () => Promise<Invitation>
}

export function createNodesSlice(
  fetch: Fetch,
  storage: TokenStorage
): StateCreator<AppState, [], [], NodesState> {
  return (set, get) => {
    const api = nodesApi(fetch, storage)
    const message = (error: unknown) => failureText(error, get().refresh)
    let listing = 0

    function refused(error: unknown) {
      if (error instanceof LinkingUnavailable) {
        set({ nodeListing: { kind: "unavailable", reason: error.message }, nodesError: null })
      } else {
        set({ nodesError: message(error) })
      }
    }

    async function refreshNodes() {
      const attempt = ++listing
      try {
        const nodes = await api.list()
        if (attempt === listing) {
          set({ nodeListing: { kind: "listed", nodes }, nodesError: null })
        }
      } catch (error) {
        if (attempt === listing) {
          refused(error)
        }
      }
    }

    return {
      nodeListing: null,
      nodesError: null,
      refreshNodes,
      renameNode: async (id, label) => {
        try {
          await api.rename(id, label.trim())
        } catch (error) {
          refused(error)
          return false
        }
        await refreshNodes()
        return true
      },
      revokeNode: async (id) => {
        try {
          await api.revoke(id)
        } catch (error) {
          refused(error)
        }
        await refreshNodes()
      },
      inviteNode: () => api.invite(),
    }
  }
}
