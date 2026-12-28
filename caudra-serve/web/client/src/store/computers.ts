import type { StateCreator } from "zustand/vanilla"

import { activeTab, chatTabId, type GroupId } from "@/center/model"
import { computerRefusal, computersApi, type Computer, type ComputerImage, type ComputerRefusal, type ComputersApi, type CreateComputer, type DisposableRequest, type Fence, type ImageArchive, type LaunchAction, type Resize, type RuntimeStatus, type SizeChange, type SizePlan, type TaskOutput, type TemplateAction, type TemplateAnswer, type TemplateCatalog } from "@/computers/api"
import type { LaunchedTask } from "@/computers/launches"
import { computerNodeApi, type ComputerNodeApi } from "@/computers/node-api"
import { seenOf } from "@/computers/sessions"
import { fenceOf, kindOf } from "@/computers/templates"
import { isUp } from "@/computers/text"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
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
  /** What the node said of its templates, once read while someone watched them. */
  templates: TemplateCatalog | null
  /** Why the last read of its templates failed, while it does. */
  templatesError: ComputerRefusal | null
}

export const NO_COMPUTERS: NodeComputers = { listing: null, error: null, runtime: null, runtimeError: null, images: null, imagesError: null, templates: null, templatesError: null }

export interface ComputersState {
  /** By node, for those the page read. */
  computers: Record<NodeId, NodeComputers>
  computersApi: (node: NodeId) => ComputersApi
  /** The hub's route for Caudra inside computers, on any machine. */
  computerNodeApi: ComputerNodeApi
  /** By session, the MCP servers picked for it in this page, so a follow-up finds the same ones running. */
  computerServerPicks: Record<string, string[]>
  pickComputerServers: (session: string, servers: string[]) => void
  /** Lets `computer` run Caudra from build `archive`, and starts it so the build is installed. A running computer is
   * stopped first, and started again when the hub refuses. */
  turnOnCaudra: (node: NodeId, computer: Computer, archive: number[]) => Promise<ComputerRefusal | null>
  /** Starts a disposable computer of the hub's own machine with Caudra from build `archive` in it. */
  launchWithCaudra: (request: DisposableRequest, archive: number[]) => Promise<Computer | ComputerRefusal>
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
  /** Answers once the node accepted the create, which then goes on in the listing. */
  createComputer: (node: NodeId, request: CreateComputer) => Promise<Computer | ComputerRefusal>
  /** Creates again, with the same settings, a computer whose create failed. */
  retryComputer: (node: NodeId, name: string) => Promise<ComputerRefusal | null>
  /** Stops a create under way, which forgets the computer. */
  cancelComputerCreate: (node: NodeId, name: string) => Promise<ComputerRefusal | null>
  /** Reads what an image archive on `node`'s machine holds. */
  inspectComputerArchive: (node: NodeId, archive: string) => Promise<ImageArchive | ComputerRefusal>
  startComputer: (node: NodeId, target: ComputerTarget) => Promise<ComputerRefusal | null>
  stopComputer: (node: NodeId, target: ComputerTarget) => Promise<ComputerRefusal | null>
  /** Removes a computer and its disk, stopping it first when `stop`. */
  removeComputer: (node: NodeId, target: ComputerTarget, stop: boolean) => Promise<ComputerRefusal | null>
  /** Dismisses failed create `id`, which touches no computer. */
  dismissFailedCreate: (node: NodeId, id: string) => Promise<ComputerRefusal | null>
  /** Starts a shell in the computer and shows it in a focused terminal tab, in pane `group` when given. */
  openComputerTerminal: (node: NodeId, name: string, group?: GroupId) => Promise<TerminalInfo | ComputerRefusal>
  /** Starts a root shell in the running draft `name` of a template, as listed, and shows it as
   * [`openComputerTerminal`] does. Refused unless the node answered templates in this page's protocol. */
  openAdminTerminal: (node: NodeId, name: string) => Promise<TerminalInfo | ComputerRefusal>
  /** Keeps `node`'s templates read with its computers while the caller watches them. Answers the end of the watch. */
  watchTemplates: (node: NodeId) => () => void
  /** Changes `node`'s templates, then reads its computers and templates again either way. */
  changeTemplates: (node: NodeId, action: TemplateAction) => Promise<TemplateAnswer | ComputerRefusal>
  /** By node, the tasks the page started, until dismissed. */
  computerTasks: Record<NodeId, LaunchedTask[]>
  /** By node, the IDs of the computers this page is copying now. */
  copyingComputers: Record<NodeId, string[]>
  /** Starts or copies a computer, or settles a copy that did not finish, then reads the computers again either way. A
   * task it starts stays listed until dismissed. */
  launchComputer: (node: NodeId, action: LaunchAction) => Promise<Computer | null | ComputerRefusal>
  /** The output so far of the task computer `id` runs, cancelling it first when `cancel`. */
  readComputerTask: (node: NodeId, id: string, cancel: boolean) => Promise<TaskOutput | ComputerRefusal>
  dismissComputerTask: (node: NodeId, id: string) => void
  exportComputerFile: (node: NodeId, computer: Computer, path: string) => Promise<Uint8Array | ComputerRefusal>
  /** What changing computer `id`'s size would do, changing nothing. */
  planComputerSize: (node: NodeId, name: string, id: string, change: SizeChange) => Promise<SizePlan | ComputerRefusal>
  /** Answers once the node recorded the size the computer then has, and reads the computers again either way. */
  resizeComputer: (node: NodeId, name: string, resize: Resize) => Promise<Computer | ComputerRefusal>
}

/** The computer an action is for: the one the person reviewed, fenced to its ID and boot as they saw them, or a name,
 * fenced to the computer the node last listed under it. */
export type ComputerTarget = string | Pick<Computer, "name" | "id" | "lifecycle">

/** The parts of `NodeComputers` that answers land in, each in the order its requests began. */
type Part = "listing" | "runtime" | "templates"

const UNMARKED: Record<Part, number> = { listing: 0, runtime: 0, templates: 0 }
export const NOT_A_DRAFT = "Only a running template draft opens an admin terminal."
export const NO_ADMIN = "This machine's Caudra can't open an admin terminal. Update it to use templates."
export const NOT_LISTED = "This computer is no longer listed."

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

/** `runtime` without the failed create of computer `name`. */
function withoutFailed(runtime: RuntimeStatus | null, name: string): RuntimeStatus | null {
  return runtime && { ...runtime, failed: runtime.failed.filter((failed) => failed.name !== name) }
}

type TerminalOpenerState = Pick<AppState, "center" | "terminals" | "openCenterTab" | "refreshTerminals" | "holdTerminalKeyboard">

/** Shows terminal `terminal` that a session's agent opened in computer `computer` of node `node`, once the page listed
 * it there: in front only while that session's chat is the tab the person looks at, and never taking the keyboard. A
 * listing that fails, or names no such terminal in that computer, shows nothing. */
export function agentTerminalOpener(get: () => TerminalOpenerState): (terminal: number, computer: string, sessionId: string, node: NodeId) => Promise<void> {
  return async (terminal, computer, sessionId, node) => {
    try {
      await get().refreshTerminals(node)
    } catch (error) {
      console.debug("Caudra did not list the terminals, so it shows no terminal the agent opened", error)
      return
    }
    const state = get()
    const listed = state.terminals.some((known) => known.id === terminal && nodeOf(known) === node && known.computer === computer)
    if (!listed) return
    const front = activeTab(state.center) === chatTabId(sessionId)
    if (front) state.holdTerminalKeyboard(terminal, node)
    state.openCenterTab({ kind: "terminal", id: terminal, node }, { focus: front })
  }
}

/** Shows the desktop of computer `computer` of node `node`, which a session's agent asked for: in front only while that
 * session's chat is the tab the person looks at. */
export function agentDesktopOpener(get: () => Pick<AppState, "center" | "openCenterTab">): (computer: string, sessionId: string, node: NodeId) => void {
  return (computer, sessionId, node) => {
    const state = get()
    state.openCenterTab({ kind: "computer", node, name: computer }, { focus: activeTab(state.center) === chatTabId(sessionId) })
  }
}

export function createComputersSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], ComputersState> {
  return (set, get) => {
    const api = (node: NodeId) => computersApi(fetch, storage, node)
    const nodes = computerNodeApi(fetch, storage)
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
    const templateWatchers = new Map<NodeId, number>()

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
        (templateWatchers.get(node) ?? 0) > 0 &&
          api(node).templates().then((templates) => land(node, "templates", begun, () => ({ templates, templatesError: null })), failed("templates", (templatesError) => ({ templatesError }))),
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

    /** The name `target` names and the fence an action on it sends. */
    const resolve = (node: NodeId, target: ComputerTarget): { name: string; fence: Fence | undefined } => {
      if (typeof target !== "string") return { name: target.name, fence: fenceOf(target) }
      const listed = nodeComputers(get(), node).listing?.find((computer) => computer.name === target)
      return { name: target, fence: listed && fenceOf(listed) }
    }

    async function showTerminal(open: () => Promise<TerminalInfo>, group?: GroupId): Promise<TerminalInfo | ComputerRefusal> {
      try {
        const terminal = await open()
        get().showStartedTerminal(terminal, group)
        return terminal
      } catch (error) {
        return computerRefusal(error)
      }
    }

    return {
      computers: {},
      computersApi: api,
      computerNodeApi: nodes,
      computerServerPicks: {},
      pickComputerServers: (session, servers) => set((state) => ({ computerServerPicks: { ...state.computerServerPicks, [session]: servers } })),
      turnOnCaudra: async (node, computer, archive) => {
        const running = isUp(computer)
        if (running) {
          const refused = await get().stopComputer(node, computer)
          if (refused) return refused
        }
        const stopped = nodeComputers(get(), node).listing?.find((listed) => listed.id === computer.id)
        const seen = stopped && seenOf(stopped)
        if (!seen) return { error: NOT_LISTED, reason: null }
        let refused: ComputerRefusal | null = null
        try {
          await nodes.enable(node, seen, archive)
        } catch (error) {
          refused = computerRefusal(error)
        }
        const started = refused && !running ? null : await get().startComputer(node, stopped)
        return refused ?? started
      },
      launchWithCaudra: (request, archive) => act(SELF_NODE, "listing", () => nodes.launch(request, archive), (computer, { listing }) => ({ listing: placed(listing, computer) })),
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
        landed.set(node, { listing: now, runtime: now, templates: now })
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
      retryComputer: async (node, name) =>
        refusalOf(
          await act(node, "listing", () => api(node).retry(name), (computer, { listing, runtime }) => ({ listing: placed(listing, computer), runtime: withoutFailed(runtime, name) })),
        ),
      cancelComputerCreate: async (node, name) =>
        refusalOf(await act(node, "listing", () => api(node).cancel(name), (_, { listing }) => ({ listing: listing?.filter((computer) => computer.name !== name) ?? null }))),
      inspectComputerArchive: async (node, archive) => {
        try {
          return await api(node).inspect(archive)
        } catch (error) {
          return computerRefusal(error)
        }
      },
      startComputer: async (node, target) => {
        const { name, fence } = resolve(node, target)
        return refusalOf(await changed(node, () => api(node).start(name, fence)))
      },
      stopComputer: async (node, target) => {
        const { name, fence } = resolve(node, target)
        return refusalOf(await changed(node, () => api(node).stop(name, fence)))
      },
      removeComputer: async (node, target, stop) => {
        const { name, fence } = resolve(node, target)
        return refusalOf(
          await act(node, "listing", () => api(node).remove(name, stop, fence), (_, { listing }) => ({ listing: listing?.filter((computer) => computer.name !== name) ?? null })),
        )
      },
      dismissFailedCreate: async (node, id) =>
        refusalOf(
          await act(node, "runtime", () => api(node).dismissFailed(id), (_, { runtime }) => ({
            runtime: runtime && { ...runtime, failed: runtime.failed.filter((failed) => failed.id !== id) },
          })),
        ),
      openComputerTerminal: (node, name, group) => showTerminal(() => api(node).openTerminal(name), group),
      openAdminTerminal: async (node, name) => {
        const { listing, templates } = nodeComputers(get(), node)
        if (templates?.state !== "ready") return { error: NO_ADMIN, reason: null }
        const draft = listing?.find((computer) => computer.name === name)
        const admin = draft && kindOf(draft) === "draft" && draft.state === "running" ? fenceOf(draft) : undefined
        if (!admin) return { error: NOT_A_DRAFT, reason: null }
        return showTerminal(() => api(node).openTerminal(name, admin))
      },
      watchTemplates: (node) => {
        templateWatchers.set(node, (templateWatchers.get(node) ?? 0) + 1)
        const before = running.get(node)
        const unwatch = get().watchComputers(node)
        if (nodeComputers(get(), node).templates === null && running.get(node) === before) void refreshComputers(node)
        return () => {
          templateWatchers.set(node, (templateWatchers.get(node) ?? 1) - 1)
          unwatch()
        }
      },
      changeTemplates: (node, action) => act(node, "templates", () => api(node).templateAction(action), () => ({})),
      computerTasks: {},
      copyingComputers: {},
      launchComputer: async (node, action) => {
        const source = action.action === "clone" || action.action === "retry_clone" ? action.source : null
        const copying = (change: (ids: string[]) => string[]) => {
          if (source !== null) set({ copyingComputers: { ...get().copyingComputers, [node]: change(get().copyingComputers[node] ?? []) } })
        }
        copying((ids) => [...ids, source ?? ""])
        const answer = await act(node, "listing", () => api(node).launch(action), (computer, { listing }) => (computer ? { listing: placed(listing, computer) } : {}))
        copying((ids) => ids.filter((id) => id !== source))
        if (action.action === "run" && answer !== null && !isComputerRefusal(answer)) {
          const task: LaunchedTask = { id: answer.id, name: answer.name, command: action.command.at(-1) ?? "", deadline: answer.lifecycle?.deadline_ms ?? null, space: action.request.space }
          set({ computerTasks: { ...get().computerTasks, [node]: [task, ...(get().computerTasks[node] ?? [])] } })
        }
        return answer
      },
      readComputerTask: async (node, id, cancel) => {
        try {
          return await api(node).task(id, cancel)
        } catch (error) {
          return computerRefusal(error)
        }
      },
      dismissComputerTask: (node, id) => set({ computerTasks: { ...get().computerTasks, [node]: (get().computerTasks[node] ?? []).filter((task) => task.id !== id) } }),
      exportComputerFile: async (node, computer, path) => {
        const fence = fenceOf(computer)
        if (!fence) return { error: NOT_LISTED, reason: null }
        try {
          return await api(node).exportFile(computer.name, fence, path)
        } catch (error) {
          return computerRefusal(error)
        }
      },
      planComputerSize: async (node, name, id, change) => {
        try {
          return await api(node).planSize(name, id, change)
        } catch (error) {
          return computerRefusal(error)
        }
      },
      resizeComputer: (node, name, resize) => changed(node, () => api(node).resize(name, resize)),
    }
  }
}
