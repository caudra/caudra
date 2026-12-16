import type { StateCreator } from "zustand/vanilla"

import { activeTab, chatTabId, type GroupId } from "@/center/model"
import { computerRefusal, computersApi, type Computer, type ComputerImage, type ComputerRefusal, type ComputersApi, type CreateComputer, type RuntimeStatus } from "@/computers/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { AppState } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"
import type { TerminalInfo } from "@/terminal/api"

/** What the page read of one node's computers. */
export interface NodeComputers {
  /** Once listed. */
  listing: Computer[] | null
  /** Why the last listing failed, while it does. */
  error: ComputerRefusal | null
  /** Where the node's guest kernel stands, once read. */
  runtime: RuntimeStatus | null
  /** Why the last read of where the kernel stands failed, while it does. */
  runtimeError: ComputerRefusal | null
  /** The images a new computer may start from, once read. */
  images: ComputerImage[] | null
  /** Why the image catalog did not read, while it does not. */
  imagesError: ComputerRefusal | null
}

export const NO_COMPUTERS: NodeComputers = { listing: null, error: null, runtime: null, runtimeError: null, images: null, imagesError: null }

export interface ComputersState {
  /** By node, for those the page read. */
  computers: Record<NodeId, NodeComputers>
  computersApi: (node: NodeId) => ComputersApi
  /** Lists `node`'s computers and reads where its kernel stands, once more after a read in flight when asked meanwhile. */
  refreshComputers: (node: NodeId) => Promise<void>
  /** Keeps `node`'s computers read while the caller watches them, reading them now unless the last read is as new as
   * the clock the node told. Answers the end of the watch. */
  watchComputers: (node: NodeId) => () => void
  /** Hears that `node`'s computers may have changed, dropping answers to reads begun before, and reads them again
   * while someone watches them. */
  hearComputers: (node: NodeId, clock: number) => void
  /** Forgets the clocks the event stream told, which a new stream tells again. */
  forgetComputerClocks: () => void
  readComputerImages: (node: NodeId) => Promise<void>
  /** Downloads `node`'s guest kernel, which the user agreed to. */
  installComputerRuntime: (node: NodeId) => Promise<ComputerRefusal | null>
  createComputer: (node: NodeId, request: CreateComputer) => Promise<Computer | ComputerRefusal>
  startComputer: (node: NodeId, name: string) => Promise<ComputerRefusal | null>
  stopComputer: (node: NodeId, name: string) => Promise<ComputerRefusal | null>
  /** Removes a computer and its disk, stopping it first when `stop`. */
  removeComputer: (node: NodeId, name: string, stop: boolean) => Promise<ComputerRefusal | null>
  /** Starts a shell in the computer and shows it in a focused terminal tab, in pane `group` when given. */
  openComputerTerminal: (node: NodeId, name: string, group?: GroupId) => Promise<TerminalInfo | ComputerRefusal>
}

/** The parts of `NodeComputers` that answers land in, each in the order its requests began. */
type Part = "listing" | "runtime"

const UNMARKED: Record<Part, number> = { listing: 0, runtime: 0 }

/** What the page read of `node`'s computers, nothing before it read them. */
export function nodeComputers(state: Pick<ComputersState, "computers">, node: NodeId): NodeComputers {
  return state.computers[node] ?? NO_COMPUTERS
}

export function isComputerRefusal(outcome: unknown): outcome is ComputerRefusal {
  return typeof outcome === "object" && outcome !== null && "error" in outcome && "reason" in outcome
}

const refusalOf = (outcome: unknown): ComputerRefusal | null => (isComputerRefusal(outcome) ? outcome : null)

/** `listing` with `computer` in place of the one of its name, or after the others. */
function placed(listing: Computer[] | null, computer: Computer): Computer[] {
  const others = listing ?? []
  return others.some((known) => known.name === computer.name) ? others.map((known) => (known.name === computer.name ? computer : known)) : [...others, computer]
}

type TerminalOpenerState = Pick<AppState, "center" | "terminals" | "openCenterTab" | "refreshTerminals" | "holdTerminalKeyboard">

/** Shows terminal `terminal` that a session's agent opened in computer `computer` of the server's own node, once the
 * page listed it there: in front only while that session's chat is the tab the person looks at, and never taking the
 * keyboard. A listing that fails, or names no such terminal in that computer, shows nothing. */
export function agentTerminalOpener(get: () => TerminalOpenerState): (terminal: number, computer: string, sessionId: string) => Promise<void> {
  return async (terminal, computer, sessionId) => {
    try {
      await get().refreshTerminals(SELF_NODE)
    } catch (error) {
      console.debug("Caudra did not list the terminals, so it shows no terminal the agent opened", error)
      return
    }
    const state = get()
    const listed = state.terminals.some((known) => known.id === terminal && (known.node ?? SELF_NODE) === SELF_NODE && known.computer === computer)
    if (!listed) return
    const front = activeTab(state.center) === chatTabId(sessionId)
    if (front) state.holdTerminalKeyboard(terminal, SELF_NODE)
    state.openCenterTab({ kind: "terminal", id: terminal, node: SELF_NODE }, { focus: front })
  }
}

/** Shows the desktop of computer `computer` of the server's own node, which a session's agent asked for: in front only
 * while that session's chat is the tab the person looks at. */
export function agentDesktopOpener(get: () => Pick<AppState, "center" | "openCenterTab">): (computer: string, sessionId: string) => void {
  return (computer, sessionId) => {
    const state = get()
    state.openCenterTab({ kind: "computer", node: SELF_NODE, name: computer }, { focus: activeTab(state.center) === chatTabId(sessionId) })
  }
}

export function createComputersSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], ComputersState> {
  return (set, get) => {
    const api = (node: NodeId) => computersApi(fetch, storage, node)
    const running = new Map<NodeId, Promise<void>>()
    const stale = new Set<NodeId>()
    /** Counts what began on each node: reads, actions answered, and changes heard. */
    const ticks = new Map<NodeId, number>()
    /** By part, the tick of what landed there last. An answer to a read begun before it is out of date. */
    const landed = new Map<NodeId, Record<Part, number>>()
    const heard = new Map<NodeId, number>()
    /** The clock each node had told when a read of it last succeeded, null for a read before any clock. */
    const synced = new Map<NodeId, number | null>()
    const watchers = new Map<NodeId, number>()

    function tick(node: NodeId): number {
      const next = (ticks.get(node) ?? 0) + 1
      ticks.set(node, next)
      return next
    }

    function update(node: NodeId, change: (computers: NodeComputers) => Partial<NodeComputers>) {
      const before = nodeComputers(get(), node)
      set({ computers: { ...get().computers, [node]: { ...before, ...change(before) } } })
    }

    /** Shows `change` in `part` unless something that began after `begun` landed there first, and answers whether it
     * showed. */
    function land(node: NodeId, part: Part, begun: number, change: (computers: NodeComputers) => Partial<NodeComputers>): boolean {
      const marks = landed.get(node) ?? UNMARKED
      if (begun < marks[part]) return false
      landed.set(node, { ...marks, [part]: begun })
      update(node, change)
      return true
    }

    /** Shows each answer as it comes, and counts the read as the clock it began at once both succeeded and showed. */
    async function read(node: NodeId) {
      const begun = tick(node)
      const clock = heard.get(node) ?? null
      const failed = (part: Part, shown: (refusal: ComputerRefusal) => Partial<NodeComputers>) => (error: unknown) => {
        land(node, part, begun, () => shown(computerRefusal(error)))
        return false
      }
      const [listed, ran] = await Promise.all([
        api(node).list().then((listing) => land(node, "listing", begun, () => ({ listing, error: null })), failed("listing", (error) => ({ error }))),
        api(node).runtime().then((runtime) => land(node, "runtime", begun, () => ({ runtime, runtimeError: null })), failed("runtime", (runtimeError) => ({ runtimeError }))),
      ])
      if (listed && ran) synced.set(node, clock)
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

    /** Runs an action, shows what it answered in `part`, and reads the computers again either way, as one that
     * failed partway may still have changed them. */
    async function act<T>(node: NodeId, part: Part, call: () => Promise<T>, shown: (answer: T, computers: NodeComputers) => Partial<NodeComputers>): Promise<T | ComputerRefusal> {
      try {
        const answer = await call()
        land(node, part, tick(node), (computers) => shown(answer, computers))
        return answer
      } catch (error) {
        return computerRefusal(error)
      } finally {
        void refreshComputers(node)
      }
    }

    const changed = (node: NodeId, call: () => Promise<Computer>) => act(node, "listing", call, (computer, { listing }) => ({ listing: placed(listing, computer) }))

    return {
      computers: {},
      computersApi: api,
      refreshComputers,
      watchComputers: (node) => {
        watchers.set(node, (watchers.get(node) ?? 0) + 1)
        if (!synced.has(node) || synced.get(node) !== (heard.get(node) ?? null)) void refreshComputers(node)
        return () => {
          watchers.set(node, (watchers.get(node) ?? 1) - 1)
        }
      },
      hearComputers: (node, clock) => {
        const known = heard.get(node)
        heard.set(node, clock)
        if (known === clock || synced.get(node) === clock) return
        const now = tick(node)
        landed.set(node, { listing: now, runtime: now })
        if ((watchers.get(node) ?? 0) > 0) void refreshComputers(node)
      },
      forgetComputerClocks: () => {
        heard.clear()
        synced.clear()
      },
      readComputerImages: async (node) => {
        try {
          const images = await api(node).images()
          update(node, () => ({ images, imagesError: null }))
        } catch (error) {
          update(node, () => ({ imagesError: computerRefusal(error) }))
        }
      },
      installComputerRuntime: async (node) =>
        refusalOf(await act(node, "runtime", () => api(node).install(), (runtime, computers) => (computers.runtime?.installed ? {} : { runtime, runtimeError: null }))),
      createComputer: (node, request) => changed(node, () => api(node).create(request)),
      startComputer: async (node, name) => refusalOf(await changed(node, () => api(node).start(name))),
      stopComputer: async (node, name) => refusalOf(await changed(node, () => api(node).stop(name))),
      removeComputer: async (node, name, stop) =>
        refusalOf(await act(node, "listing", () => api(node).remove(name, stop), (_, { listing }) => ({ listing: listing?.filter((computer) => computer.name !== name) ?? null }))),
      openComputerTerminal: async (node, name, group) => {
        try {
          const terminal = await api(node).openTerminal(name)
          get().showStartedTerminal(terminal, group)
          return terminal
        } catch (error) {
          return computerRefusal(error)
        }
      },
    }
  }
}
