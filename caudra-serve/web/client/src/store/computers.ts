import type { StateCreator } from "zustand/vanilla"

import type { GroupId } from "@/center/model"
import { computerRefusal, computersApi, type Computer, type ComputerImage, type ComputerRefusal, type ComputersApi, type CreateComputer, type RuntimeStatus } from "@/computers/api"
import type { NodeId } from "@/lib/node"
import type { AppState } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"

/** What the page read of one node's computers. */
export interface NodeComputers {
  /** Once listed. */
  listing: Computer[] | null
  /** Why the last listing failed, while it does. */
  error: ComputerRefusal | null
  /** Where the node's guest kernel stands, once read. */
  runtime: RuntimeStatus | null
  /** The images a new computer may start from, once read. */
  images: ComputerImage[] | null
}

export const NO_COMPUTERS: NodeComputers = { listing: null, error: null, runtime: null, images: null }

export interface ComputersState {
  /** By node, for those the page read. */
  computers: Record<NodeId, NodeComputers>
  computersApi: (node: NodeId) => ComputersApi
  /** Lists `node`'s computers and reads where its kernel stands, once more after a read in flight when asked meanwhile. */
  refreshComputers: (node: NodeId) => Promise<void>
  /** Reads `node`'s computers again when the clock it told moved. */
  hearComputers: (node: NodeId, clock: number) => void
  readComputerImages: (node: NodeId) => Promise<ComputerRefusal | null>
  /** Downloads `node`'s guest kernel, which the user agreed to. */
  installComputerRuntime: (node: NodeId) => Promise<ComputerRefusal | null>
  createComputer: (node: NodeId, request: CreateComputer) => Promise<Computer | ComputerRefusal>
  startComputer: (node: NodeId, name: string) => Promise<ComputerRefusal | null>
  stopComputer: (node: NodeId, name: string) => Promise<ComputerRefusal | null>
  /** Removes a computer and its disk, stopping it first when `stop`. */
  removeComputer: (node: NodeId, name: string, stop: boolean) => Promise<ComputerRefusal | null>
  /** Starts a shell in the computer and shows it in a focused terminal tab, in pane `group` when given. */
  openComputerTerminal: (node: NodeId, name: string, group?: GroupId) => Promise<ComputerRefusal | null>
}

/** What the page read of `node`'s computers, nothing before it read them. */
export function nodeComputers(state: Pick<ComputersState, "computers">, node: NodeId): NodeComputers {
  return state.computers[node] ?? NO_COMPUTERS
}

/** `listing` with `computer` in place of the one of its name, or after the others. */
function placed(listing: Computer[] | null, computer: Computer): Computer[] {
  const others = listing ?? []
  return others.some((known) => known.name === computer.name) ? others.map((known) => (known.name === computer.name ? computer : known)) : [...others, computer]
}

export function createComputersSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], ComputersState> {
  return (set, get) => {
    const api = (node: NodeId) => computersApi(fetch, storage, node)
    const running = new Map<NodeId, Promise<void>>()
    const stale = new Set<NodeId>()
    const clocks = new Map<NodeId, number>()

    function update(node: NodeId, change: (computers: NodeComputers) => Partial<NodeComputers>) {
      const before = nodeComputers(get(), node)
      set({ computers: { ...get().computers, [node]: { ...before, ...change(before) } } })
    }

    /** Shows each answer as it comes. A kernel status that fails keeps the last, as the listing says why. */
    async function read(node: NodeId) {
      await Promise.all([
        api(node).list().then(
          (listing) => update(node, () => ({ listing, error: null })),
          (error: unknown) => update(node, () => ({ error: computerRefusal(error) }))
        ),
        api(node).runtime().then(
          (runtime) => update(node, () => ({ runtime })),
          (error: unknown) => console.debug("Caudra did not read where the computers' kernel stands", error)
        ),
      ])
    }

    function refreshComputers(node: NodeId): Promise<void> {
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

    /** Runs `call`, placing the computer it answers in the listing, or answers why it was refused. */
    async function changed(node: NodeId, call: () => Promise<Computer>): Promise<Computer | ComputerRefusal> {
      try {
        const computer = await call()
        update(node, ({ listing }) => ({ listing: placed(listing, computer) }))
        return computer
      } catch (error) {
        return computerRefusal(error)
      }
    }

    const refusalOf = (outcome: Computer | ComputerRefusal): ComputerRefusal | null => ("error" in outcome ? outcome : null)

    return {
      computers: {},
      computersApi: api,
      refreshComputers,
      hearComputers: (node, clock) => {
        if (clocks.get(node) === clock) return
        clocks.set(node, clock)
        void refreshComputers(node)
      },
      readComputerImages: async (node) => {
        try {
          const images = await api(node).images()
          update(node, () => ({ images }))
          return null
        } catch (error) {
          return computerRefusal(error)
        }
      },
      installComputerRuntime: async (node) => {
        try {
          const runtime = await api(node).install()
          update(node, () => ({ runtime }))
          return null
        } catch (error) {
          return computerRefusal(error)
        }
      },
      createComputer: (node, request) => changed(node, () => api(node).create(request)),
      startComputer: async (node, name) => refusalOf(await changed(node, () => api(node).start(name))),
      stopComputer: async (node, name) => refusalOf(await changed(node, () => api(node).stop(name))),
      removeComputer: async (node, name, stop) => {
        try {
          await api(node).remove(name, stop)
          update(node, ({ listing }) => ({ listing: listing?.filter((computer) => computer.name !== name) ?? null }))
          return null
        } catch (error) {
          return computerRefusal(error)
        }
      },
      openComputerTerminal: async (node, name, group) => {
        try {
          get().showStartedTerminal(await api(node).openTerminal(name), group)
          return null
        } catch (error) {
          return computerRefusal(error)
        }
      },
    }
  }
}
