import type { StateCreator } from "zustand/vanilla"

import type { LinkEnd } from "@/lib/link-end"
import { nodeIdSchema, SELF_NODE, shortNodeId, type NodeId } from "@/lib/node"
import { LinkingUnavailable, nodesApi, type Invitation, type LinkedNode } from "@/nodes/api"
import { instancePolicy, NO_INSTANCE, sessionOn, targetKey } from "@/nodes/routing"
import type { NodePresence } from "@/events/stream"
import type { AppState } from "@/store"
import { chatOpenFor, sessionNode, waitsForChat } from "@/store/chat"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

/** The nodes the hub listed, or why it links none now. */
export type NodeListing = { kind: "listed"; nodes: LinkedNode[] } | { kind: "unavailable"; reason: string }

/** How a linked node that holds a session reaches the page, worst first. One that is `blocked` holds no sessions until
 * it applies the server's spaces, as `spacesRefusal` says. */
export type Reach = "revoked" | LinkEnd | "offline" | "blocked" | "reconnecting" | "paused" | "online"

/** The machine a session or panel works on: its name, and how it reaches the page. */
export interface Machine {
  node: NodeId
  label: string
  reach: Reach
  /** The server's own machine. */
  hub?: true
}

const TERMINAL_SERVICE = "terminal"
const NO_NODES: LinkedNode[] = []

export const REVOKED = "Revoked"
export const ONLINE = "Online"
export const OFFLINE = "Offline"
export const PAUSED = "Control paused"
export const NO_NEW_SESSIONS = "Allows no new sessions"
/** The hub's name while the server has not said one. */
export const THIS_SERVER = "This server"

export function listedNodes(state: Pick<NodesState, "nodeListing">): LinkedNode[] {
  return state.nodeListing?.kind === "listed" ? state.nodeListing.nodes : NO_NODES
}

function listedNode(state: Pick<NodesState, "nodeListing">, node: NodeId): LinkedNode | undefined {
  return listedNodes(state).find((linked) => linked.id === node)
}

/** `node` as `presence` tells it: linked or not, managed or not, how far it follows the spaces, and revoked once told so. */
function heardNode(node: LinkedNode, presence: NodePresence | undefined): LinkedNode {
  if (presence === undefined) return node
  const heard = { ...node, online: presence.online, instances: presence.instances, incompatible: presence.incompatible === true, spaces: presence.spaces, revoked_at: presence.revoked ? (node.revoked_at ?? Date.now()) : node.revoked_at }
  if (presence.management === undefined) return heard
  return { ...heard, managed: presence.management === "managing", no_manage: presence.management === "opted_out" }
}

/** `nodes` as `told` tells each, leaving out those the hub removed. */
function heardNodes(nodes: LinkedNode[], told: Map<NodeId, NodePresence>): LinkedNode[] {
  return nodes.flatMap((node) => {
    const presence = told.get(node.id)
    return presence?.removed === true ? [] : [heardNode(node, presence)]
  })
}

/** The paired machines other than the server's own, revoked ones aside. A
 * process of this machine shares the server's state directory, so its
 * projects are the server's own. */
export function remoteMachines(state: Pick<NodesState, "nodeListing">): LinkedNode[] {
  return listedNodes(state).filter((node) => node.kind === "remote" && node.revoked_at === null)
}

/** Every machine: the server's own, then each paired one. */
export function everyMachine(state: Pick<NodesState, "nodeListing">): NodeId[] {
  return [SELF_NODE, ...remoteMachines(state).map((machine) => machine.id)]
}

function count(total: number, noun: string, nouns = `${noun}s`): string {
  return `${total} ${total === 1 ? noun : nouns}`
}

/** How many sessions `node` holds, and how many of them are offline. */
export function sessionCount(node: Pick<LinkedNode, "sessions">): string {
  const { total, offline } = node.sessions
  return offline > 0 ? `${count(total, "session")}, ${offline} offline` : count(total, "session")
}

/** The processes of the server's own machine that link to it, which list as
 * local nodes, as one line such as "2 processes · 3 sessions"; null while
 * none links. */
export function localProcesses(nodes: LinkedNode[]): string | null {
  const locals = nodes.filter((node) => node.kind === "local")
  const processes = locals.reduce((sum, node) => sum + node.instances.length, 0)
  if (processes === 0) return null
  const sessions = locals.reduce((sum, node) => ({ total: sum.total + node.sessions.total, offline: sum.offline + node.sessions.offline }), { total: 0, offline: 0 })
  return `${count(processes, "process", "processes")} · ${sessionCount({ sessions })}`
}

/** Whether `node` is a process of the server's own machine. */
export function isLocalNode(state: Pick<NodesState, "nodeListing">, node: NodeId): boolean {
  return listedNode(state, node)?.kind === "local"
}

/** The node whose projects and browsers `node` works with: the server's own
 * for a process of this machine. */
export function projectNode(state: Pick<NodesState, "nodeListing">, node: NodeId): NodeId {
  return isLocalNode(state, node) ? SELF_NODE : node
}

/** Whether the spaces of this server hold on `node`. A machine that does not apply them now may have spaces of its own,
 * whose General has the same id as the server's. */
export function followsSpaces(state: Pick<NodesState, "nodeListing">, node: NodeId): boolean {
  if (projectNode(state, node) === SELF_NODE) return true
  const machine = listedNode(state, node)
  return machine !== undefined && machine.online && machine.spaces?.blocked === null
}

/** The paired machines whose projects the page lists: those linked now. */
export function linkedMachines(state: Pick<NodesState, "nodeListing">): LinkedNode[] {
  return remoteMachines(state).filter((node) => node.online)
}

/** Whether the page cannot reach `node` now: once the hub listed its nodes, one it lists offline,
 * revoked, or not at all. The server's own is always reachable. */
export function nodeOffline(state: Pick<NodesState, "nodeListing">, node: NodeId): boolean {
  if (node === SELF_NODE || state.nodeListing === null) return false
  const listed = listedNode(state, node)
  return listed === undefined || !listed.online || listed.revoked_at !== null
}

/** Whether the hub revoked `node`. */
export function isRevoked(state: Pick<NodesState, "nodeListing">, node: NodeId): boolean {
  return (listedNode(state, node)?.revoked_at ?? null) !== null
}

/** Whether `node` runs terminals for this server now. */
export function servesTerminals(node: LinkedNode): boolean {
  return node.instances.some(({ policy }) => policy.services.includes(TERMINAL_SERVICE))
}

/** Why `node` holds no sessions while this server uses spaces, or null when it does. */
export function spacesRefusal(state: Pick<NodesState, "nodeListing">, node: NodeId): string | null {
  return listedNode(state, node)?.spaces?.blocked ?? null
}

/** Why `node` starts no session for this server now, or null when it does. */
export function newSessionRefusal(node: LinkedNode): string | null {
  if (!node.online) return OFFLINE
  if (node.spaces?.blocked) return node.spaces.blocked
  const policies = node.instances.map(({ policy }) => policy)
  if (policies.length === 0) return NO_INSTANCE
  if (policies.every((policy) => policy.paused)) return PAUSED
  return policies.some((policy) => !policy.paused && policy.allow_new_sessions) ? null : NO_NEW_SESSIONS
}

/** The node's name as the hub lists it, or the start of its id until listed. */
export function nodeLabel(state: Pick<NodesState, "nodeListing">, node: NodeId): string {
  return listedNode(state, node)?.label ?? shortNodeId(node)
}

/** The name the hub goes by. */
export function hubName(state: Pick<AppState, "info">): string {
  return state.info?.name ?? state.info?.host ?? THIS_SERVER
}

/** The name of the machine `node` names. The server's own is named only
 * once another machine is paired, as nothing else needs telling apart. */
export function machineLabel(state: Pick<AppState, "nodeListing" | "info">, node: NodeId): string | null {
  if (node !== SELF_NODE) return nodeLabel(state, node)
  return remoteMachines(state).length > 0 ? hubName(state) : null
}

/** The name of the machine a hub answer names by its node ID, always named, as in text about several machines.
 * `recorded` is the name the answer kept for the machine, which names it once the hub no longer lists it. */
export function machineName(state: Pick<AppState, "nodeListing" | "info">, node: string, recorded = ""): string {
  const parsed = nodeIdSchema.safeParse(node)
  if (!parsed.success) return recorded || node
  if (parsed.data === SELF_NODE) return hubName(state)
  return listedNode(state, parsed.data)?.label ?? (recorded || shortNodeId(parsed.data))
}

/** The machine `node` names, as `machineLabel` names it. A session's own
 * status says best whether its holder is offline. */
export function machineOf(state: AppState, node: NodeId, sessionId: string | null = null): Machine | null {
  const label = machineLabel(state, node)
  if (label === null) return null
  return node === SELF_NODE ? { node, label, reach: "online", hub: true } : { node, label, reach: reachOf(state, node, sessionId) }
}

/** Whether the page can change what `node` holds now: always for the
 * server's own, else while the node is linked and has not paused control. */
export function machineReachable(state: AppState, node: NodeId, sessionId: string | null = null): boolean {
  return node === SELF_NODE || reachOf(state, node, sessionId) === "online"
}

/** Whether the page may change `sessionId` now: its chat is open and its
 * machine reachable. */
export function sessionWritable(state: AppState, sessionId: string): boolean {
  return chatOpenFor(state, sessionId) && machineReachable(state, sessionNode(state, sessionId), sessionId)
}

/** Whether a prompt to `sessionId` waits in the outbox for its chat to
 * connect, rather than going out now: never while its machine is known to be
 * away, revoked, or paused, where the draft stays in the composer instead. */
export function sendsLater(state: AppState, sessionId: string): boolean {
  if (!waitsForChat(state, sessionId)) return false
  const node = sessionNode(state, sessionId)
  if (node === SELF_NODE) return true
  const reach = reachOf(state, node, sessionId)
  return reach === "online" || reach === "reconnecting"
}

function reachOf(state: AppState, node: NodeId, sessionId: string | null): Reach {
  const chat = state.nodeChats[targetKey(sessionId === null ? { node } : sessionOn(node, sessionId))]
  const listed = listedNode(state, node)
  if (listed?.revoked_at != null) return "revoked"
  if (chat?.ended) return chat.ended
  if (listed?.online === false && listed.incompatible === true) return "version"
  if ((sessionId !== null && state.statuses[sessionId]?.offline) || listed?.online === false) return "offline"
  if (sessionId !== null && chat?.connection !== "open" && spacesRefusal(state, node) !== null) return "blocked"
  if (chat?.connection === "reconnecting" || chat?.connection === "connecting") return "reconnecting"
  if (instancePolicy(listed, sessionId === null ? undefined : state.statuses[sessionId]?.held_by?.instance)?.paused) return "paused"
  return "online"
}

export interface NodesState {
  /** Once listed. */
  nodeListing: NodeListing | null
  /** What the hub last refused, beside the list it keeps. */
  nodesError: string | null
  refreshNodes: (signal?: AbortSignal) => Promise<void>
  /** Applies what the event stream told of nodes on top of the list,
   * listing again for a node it does not hold yet, one that linked, whose
   * processes may have changed, or one that told another policy. */
  hearNodes: (presences: NodePresence[]) => void
  /** False when the hub refused, which `nodesError` then names. */
  renameNode: (id: NodeId, label: string) => Promise<boolean>
  /** Names the hub `label`, or by its host name for null; false when the
   * hub refused, which `nodesError` then names. */
  renameHub: (label: string | null) => Promise<boolean>
  /** Grants the node exactly `scopes`; false when the hub refused, which
   * `nodesError` then names. */
  grantNode: (id: NodeId, scopes: string[]) => Promise<boolean>
  /** Closes every link and socket of the node; it cannot link again. */
  revokeNode: (id: NodeId) => Promise<void>
  /** Closes every link of the node and forgets it, which a new invitation
   * pairs again; false when the hub refused, which `nodesError` then names. */
  removeNode: (id: NodeId) => Promise<boolean>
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
    /** The latest listing asked for, which an outdated one waits out. */
    let latest: Promise<void> = Promise.resolve()
    /** What the stream told since the latest listing was asked for, which
     * that listing may answer too late to hold. */
    const heard = new Map<NodeId, NodePresence>()

    function refused(error: unknown) {
      if (error instanceof LinkingUnavailable) {
        set({ nodeListing: { kind: "unavailable", reason: error.message }, nodesError: null })
      } else {
        set({ nodesError: message(error) })
      }
    }

    async function list(attempt: number, signal?: AbortSignal) {
      try {
        const nodes = await api.list(signal)
        if (attempt === listing && !signal?.aborted) {
          set({ nodeListing: { kind: "listed", nodes: heardNodes(nodes, heard) }, nodesError: null })
        }
      } catch (error) {
        if (attempt === listing && !signal?.aborted) {
          refused(error)
        }
      }
    }

    /** Lists the nodes, resolving once the listing is current: a listing a
     * later one outdated waits for that one, so its caller reads the answer. */
    async function refreshNodes(signal?: AbortSignal) {
      heard.clear()
      let read = list(++listing, signal)
      latest = read
      await read
      while (read !== latest && !signal?.aborted) {
        read = latest
        await read
      }
    }

    function hearNodes(presences: NodePresence[]) {
      const told = new Map(presences.map((presence) => [presence.node, presence]))
      const changed = presences.some(({ node, online, removed }) => {
        const listed = listedNode(get(), node)
        return removed !== true && (listed === undefined || (online && !listed.online))
      })
      for (const presence of presences) heard.set(presence.node, presence)
      const listing = get().nodeListing
      if (listing?.kind === "listed") {
        set({ nodeListing: { kind: "listed", nodes: heardNodes(listing.nodes, told) } })
      }
      if (changed) {
        void refreshNodes()
      }
    }

    return {
      nodeListing: null,
      nodesError: null,
      refreshNodes,
      hearNodes,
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
      renameHub: async (label) => {
        try {
          set({ info: await api.renameHub(label?.trim() ?? null), nodesError: null })
        } catch (error) {
          set({ nodesError: message(error) })
          return false
        }
        return true
      },
      grantNode: async (id, scopes) => {
        try {
          await api.grant(id, scopes)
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
      removeNode: async (id) => {
        try {
          await api.remove(id)
        } catch (error) {
          refused(error)
          return false
        }
        await refreshNodes()
        return true
      },
      inviteNode: () => api.invite(),
    }
  }
}
