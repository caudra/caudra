import type { StateCreator } from "zustand/vanilla"

import { computerRefusal as refusalOf, OUTDATED, type ComputerRefusal } from "@/computers/api"
import {
  fleetUpdatesApi, jobGone, NO_UPDATE_ROUTE_TEXT, outdatedUpdates, runningJob, silent, UPDATE_GONE, updateRunning, updatesApi,
  type FleetFollower, type FleetPick, type FleetPlan, type RestartResult, type RestartTarget, type UpdateJob, type UpdatePlan, type UpdatesApi,
} from "@/computers/updates"
import type { NodeId } from "@/lib/node"
import type { AppState } from "@/store"
import { isComputerRefusal } from "@/store/computers"
import type { Fetch, TokenStorage } from "@/store/shell"

/** The update job the page shows for one node: the one it started or found running, until dismissed. */
export interface NodeUpdate {
  job: UpdateJob
  /** Why the last read of it failed, while it does. */
  error: ComputerRefusal | null
}

export interface ComputerUpdatesState {
  /** By node, for those with a job to show. */
  computerUpdates: Record<NodeId, NodeUpdate>
  updatesApi: (node: NodeId) => UpdatesApi
  /** What updating computers `names` on `node`, else all of them, would do, changing nothing. */
  planComputerUpdate: (node: NodeId, names: string[] | null) => Promise<UpdatePlan | ComputerRefusal>
  /** Starts updating computers `names`, else all of them, and shows the job. While another job runs there, shows that
   * one instead. */
  startComputerUpdate: (node: NodeId, names: string[] | null) => Promise<UpdateJob | ComputerRefusal>
  /** Shows the job running on `node`, unless the page shows a job of `node` already. An older node shows none. */
  attachComputerUpdate: (node: NodeId) => Promise<void>
  /** Reads again the job the page shows for `node`. */
  readComputerUpdate: (node: NodeId) => Promise<void>
  cancelComputerUpdate: (node: NodeId) => Promise<ComputerRefusal | null>
  /** Restarts each of `targets` that still runs the boot it names, then reads the computers and the job again. */
  restartUpdated: (node: NodeId, targets: RestartTarget[]) => Promise<RestartResult[] | ComputerRefusal>
  dismissComputerUpdate: (node: NodeId) => void
  /** What updating `items`, on any machines, would do on each machine that owns their drafts. */
  planFleetUpdate: (items: FleetPick[]) => Promise<FleetPlan | ComputerRefusal>
  /** Starts updating `items` on every machine and shows each machine's job, answering the machines that refused. */
  startFleetUpdate: (items: FleetPick[], followers: FleetFollower[] | null) => Promise<{ node: string; error: string }[] | ComputerRefusal>
}

/** What `error` says, in words that ask for a newer Caudra when the node predates updates. */
function computerRefusal(error: unknown): ComputerRefusal {
  return outdatedUpdates(error) ? { error: NO_UPDATE_ROUTE_TEXT, reason: OUTDATED } : refusalOf(error)
}

export function nodeUpdate(state: Pick<ComputerUpdatesState, "computerUpdates">, node: NodeId): NodeUpdate | null {
  return state.computerUpdates[node] ?? null
}

export function createComputerUpdatesSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], ComputerUpdatesState> {
  return (set, get) => {
    const api = (node: NodeId) => updatesApi(fetch, storage, node)
    const fleet = fleetUpdatesApi(fetch, storage)

    function show(node: NodeId, job: UpdateJob) {
      set({ computerUpdates: { ...get().computerUpdates, [node]: { job, error: null } } })
    }

    /** Shows `job` unless the page moved on to another job of `node` meanwhile. */
    function landed(node: NodeId, job: UpdateJob) {
      if (nodeUpdate(get(), node)?.job.job === job.job) show(node, job)
    }

    async function settle<T>(call: () => Promise<T>): Promise<T | ComputerRefusal> {
      try {
        return await call()
      } catch (error) {
        return computerRefusal(error)
      }
    }

    return {
      computerUpdates: {},
      updatesApi: api,
      planComputerUpdate: (node, names) => settle(() => api(node).plan(names)),
      startComputerUpdate: async (node, names) => {
        try {
          const job = await api(node).start(names)
          show(node, job)
          return job
        } catch (error) {
          if (!updateRunning(error)) return computerRefusal(error)
          const running = await settle(() => api(node).list())
          const job = Array.isArray(running) ? runningJob(running) : null
          if (job === null) return computerRefusal(error)
          show(node, job)
          return job
        }
      },
      attachComputerUpdate: async (node) => {
        if (nodeUpdate(get(), node) !== null) return
        try {
          const job = runningJob(await api(node).list())
          if (job !== null && nodeUpdate(get(), node) === null) show(node, job)
        } catch (error) {
          if (!outdatedUpdates(error)) console.debug("Caudra did not list the computer updates", error)
        }
      },
      readComputerUpdate: async (node) => {
        const shown = nodeUpdate(get(), node)
        if (shown === null) return
        try {
          landed(node, await api(node).status(shown.job.job, false))
        } catch (error) {
          const now = nodeUpdate(get(), node)
          if (now?.job.job !== shown.job.job) return
          const gone = jobGone(error)
          const job = gone ? { ...now.job, finished: true } : now.job
          set({ computerUpdates: { ...get().computerUpdates, [node]: { job, error: gone ? { error: UPDATE_GONE, reason: null } : computerRefusal(error) } } })
        }
      },
      cancelComputerUpdate: async (node) => {
        const shown = nodeUpdate(get(), node)
        if (shown === null) return null
        const answer = await settle(() => api(node).status(shown.job.job, true))
        if (isComputerRefusal(answer)) return answer
        landed(node, answer)
        return null
      },
      restartUpdated: async (node, targets) => {
        const answer = await settle(() => api(node).restart(targets))
        void get().refreshComputers(node)
        void get().readComputerUpdate(node)
        return answer
      },
      dismissComputerUpdate: (node) => {
        const rest = { ...get().computerUpdates }
        delete rest[node]
        set({ computerUpdates: rest })
      },
      planFleetUpdate: (items) => settle(() => fleet.plan(items)),
      startFleetUpdate: async (items, followers) => {
        const machines = await settle(() => fleet.start(items, followers))
        if (isComputerRefusal(machines)) return machines
        for (const machine of machines) if (!silent(machine)) show(machine.node as NodeId, machine)
        return machines.filter(silent)
      },
    }
  }
}
