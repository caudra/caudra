import type { StateCreator } from "zustand/vanilla"

import { computerRefusal, type ComputerRefusal } from "@/computers/api"
import { firewallApi, targetOf, UNSUPPORTED_TARGET, type FirewallApi, type FirewallCatalog, type FirewallChange, type FirewallPolicy, type FirewallProfile, type FirewallTarget, type FirewallView } from "@/computers/firewall"
import { hubFirewallApi, hubRefusal, type HubFirewallApi, type HubFirewallListing, type HubRefusal } from "@/computers/hub-firewall"
import type { NodeId } from "@/lib/node"
import type { AppState } from "@/store"
import { isComputerRefusal } from "@/store/computers"
import type { Fetch, TokenStorage } from "@/store/shell"

/** The refusal reason when what a change was reviewed against moved: `REASON_CHANGED` in
 * `caudra-serve/src/computers/mod.rs`. */
const REASON_CHANGED = "changed"

/** What the page read of one node's firewalls. */
export interface NodeFirewalls {
  /** Once read. */
  catalog: FirewallCatalog | null
  /** Why the last read failed, while it does. */
  error: ComputerRefusal | null
  /** The IDs of the computers a change this page sent is still on its way to. */
  applying: string[]
}

const NO_FIREWALLS: NodeFirewalls = { catalog: null, error: null, applying: [] }

/** What the page read of the hub's own firewall profiles. */
export interface HubFirewall {
  /** Once read. */
  listing: HubFirewallListing | null
  /** Why the last read failed, while it does. */
  error: HubRefusal | null
}

export interface FirewallsState {
  /** By node, for those the page read. */
  firewalls: Record<NodeId, NodeFirewalls>
  firewallApi: (node: NodeId) => FirewallApi
  /** Reads `node`'s firewalls, once more after a read in flight when asked meanwhile. */
  refreshFirewalls: (node: NodeId) => Promise<void>
  /** Changes firewalls on `node`, then reads its firewalls and computers again either way, as a change that failed
   * partway may have blocked or stopped a computer. Answers how each computer it reached stands. */
  changeFirewall: (node: NodeId, change: FirewallChange) => Promise<FirewallView[] | ComputerRefusal>
  /** Blocks computer `id` on `node` at `known`, the latest state the caller saw, or as last read. When the node says it
   * changed meanwhile, reads it again and blocks once more. */
  blockFirewall: (node: NodeId, id: string, known: FirewallTarget | null) => Promise<FirewallView[] | ComputerRefusal>
  createFirewallProfile: (node: NodeId, name: string, policy: FirewallPolicy) => Promise<FirewallProfile | ComputerRefusal>
  removeFirewallProfile: (node: NodeId, profile: number, revision: number) => Promise<ComputerRefusal | null>
  keepFirewallProfile: (node: NodeId, profile: number, revision: number) => Promise<FirewallProfile | ComputerRefusal>
  hubFirewall: HubFirewall
  hubFirewallApi: HubFirewallApi
  /** Reads the hub's firewall profiles, once more after a read in flight when asked meanwhile. */
  refreshHubFirewall: () => Promise<void>
}

export function nodeFirewalls(state: Pick<FirewallsState, "firewalls">, node: NodeId): NodeFirewalls {
  return state.firewalls[node] ?? NO_FIREWALLS
}

/** The computers `change` names, which show as applying until the node answers. */
function changedIds(change: FirewallChange): string[] {
  return change.action === "update_profile" ? change.targets.map((target) => target.id) : [change.target.id]
}

export function createFirewallsSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], FirewallsState> {
  return (set, get) => {
    const api = (node: NodeId) => firewallApi(fetch, storage, node)
    const hub = hubFirewallApi(fetch, storage)
    const running = new Map<NodeId, Promise<void>>()
    const stale = new Set<NodeId>()
    let hubReading: Promise<void> | null = null
    let hubStale = false

    async function readHub() {
      try {
        const listing = await hub.read()
        set({ hubFirewall: { listing, error: null } })
      } catch (error) {
        set({ hubFirewall: { ...get().hubFirewall, error: hubRefusal(error) } })
      }
    }

    function refreshHubFirewall(): Promise<void> {
      if (hubReading !== null) {
        hubStale = true
        return hubReading
      }
      hubReading = (async () => {
        do {
          hubStale = false
          await readHub()
        } while (hubStale)
      })().finally(() => { hubReading = null })
      return hubReading
    }

    function update(node: NodeId, change: (firewalls: NodeFirewalls) => Partial<NodeFirewalls>) {
      const before = nodeFirewalls(get(), node)
      set({ firewalls: { ...get().firewalls, [node]: { ...before, ...change(before) } } })
    }

    function targetIn(node: NodeId, id: string): FirewallTarget | null {
      const { catalog } = nodeFirewalls(get(), node)
      const view = catalog?.state === "ready" ? catalog.computers.find((candidate) => candidate.id === id) : undefined
      return view ? targetOf(view) : null
    }

    async function read(node: NodeId) {
      try {
        const catalog = await api(node).list()
        update(node, () => ({ catalog, error: null }))
      } catch (error) {
        update(node, () => ({ error: computerRefusal(error) }))
      }
    }

    function refreshFirewalls(node: NodeId): Promise<void> {
      const inFlight = running.get(node)
      if (inFlight !== undefined) {
        stale.add(node)
        return inFlight
      }
      const reading = (async () => {
        do {
          stale.delete(node)
          await read(node)
        } while (stale.has(node))
      })().finally(() => running.delete(node))
      running.set(node, reading)
      return reading
    }

    async function settle<T>(node: NodeId, call: () => Promise<T>): Promise<T | ComputerRefusal> {
      try {
        return await call()
      } catch (error) {
        return computerRefusal(error)
      } finally {
        void refreshFirewalls(node)
      }
    }

    return {
      firewalls: {},
      firewallApi: api,
      refreshFirewalls,
      changeFirewall: async (node, change) => {
        const ids = changedIds(change)
        update(node, ({ applying }) => ({ applying: [...applying, ...ids] }))
        const answer = await settle(node, () => api(node).change(change))
        update(node, ({ applying }) => ({ applying: applying.filter((id) => !ids.includes(id)) }))
        void get().refreshComputers(node)
        return answer
      },
      blockFirewall: async (node, id, known) => {
        const reviewed = known ?? targetIn(node, id)
        if (!reviewed) return { error: UNSUPPORTED_TARGET, reason: null }
        const first = await get().changeFirewall(node, { action: "block", target: reviewed })
        if (!isComputerRefusal(first) || first.reason !== REASON_CHANGED) return first
        await refreshFirewalls(node)
        const latest = targetIn(node, id)
        if (!latest || latest.boot !== reviewed.boot || nodeFirewalls(get(), node).error) return first
        return get().changeFirewall(node, { action: "block", target: latest })
      },
      createFirewallProfile: (node, name, policy) => settle(node, () => api(node).createProfile(name, policy)),
      removeFirewallProfile: async (node, profile, revision) => (await settle(node, () => api(node).removeProfile(profile, revision))) ?? null,
      keepFirewallProfile: (node, profile, revision) => settle(node, () => api(node).keepProfile(profile, revision)),
      hubFirewall: { listing: null, error: null },
      hubFirewallApi: hub,
      refreshHubFirewall,
    }
  }
}
