import type { StateCreator } from "zustand/vanilla"

import { computerRefusal, type ComputerRefusal } from "@/computers/api"
import { running, transfersApi, type ReviewedPlan, type Settlement, type TransferChoice, type MirrorSync, type TransferJob, type TransfersApi } from "@/computers/transfers"
import type { NodeId } from "@/lib/node"
import type { AppState } from "@/store"
import { isComputerRefusal } from "@/store/computers"
import type { Fetch, TokenStorage } from "@/store/shell"

/** How long a read of a running job waits for its next change, in seconds: under the hub's `MAX_WAIT`. */
const WAIT_SECONDS = 25
const RETRY_MS = 2000

export interface ComputerTransfersState {
  /** The job the page shows: the one it started, or found running when it opened, until dismissed. */
  transferJob: TransferJob | null
  /** Handoffs the hub could not confirm, which hold their source computers locked. */
  transferSettlements: Settlement[]
  /** Why the last read of the job failed, while it does. */
  transferError: ComputerRefusal | null
  /** Whether the progress dialog is open, rather than closed into the header's pill. */
  transferShown: boolean
  transfersApi: TransfersApi
  planTransfer: (choice: TransferChoice) => Promise<ReviewedPlan | ComputerRefusal>
  /** Starts the reviewed plan and shows its progress. */
  startTransfer: (choice: TransferChoice, reviewed: ReviewedPlan, names: Record<string, string>) => Promise<TransferJob | ComputerRefusal>
  /** Reads the running job, if any, and the handoffs that need attention. */
  readTransfers: () => Promise<void>
  /** Reads the shown job once it changes, or after a while, and answers whether it still runs. */
  followTransfer: () => Promise<boolean>
  cancelTransfer: (index?: number) => Promise<ComputerRefusal | null>
  abandonSettlement: (settlement: Settlement) => Promise<ComputerRefusal | null>
  showTransfer: (shown: boolean) => void
  dismissTransfer: () => void
  syncMirrors: (nodes: NodeId[]) => Promise<ComputerRefusal | null>
  stopMirror: (home: NodeId, template: string, node: NodeId) => Promise<ComputerRefusal | null>
  makeIndependent: (node: NodeId, template: string, revision: number) => Promise<ComputerRefusal | null>
}

/** The refusal, or the first mirror that failed, null when every mirror went through. */
function firstFailure(answer: MirrorSync[] | ComputerRefusal): ComputerRefusal | null {
  if (isComputerRefusal(answer)) return answer
  const failed = answer.find((mirror) => mirror.error !== null)
  return failed?.error ? { error: failed.error, reason: null } : null
}

/** The machines a job reads from and writes to. */
function machinesOf(job: TransferJob): NodeId[] {
  return [...new Set([job.to, ...job.items.map((item) => item.node)])] as NodeId[]
}

const pause = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms))

export function createComputerTransfersSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], ComputerTransfersState> {
  return (set, get) => {
    const api = transfersApi(fetch, storage)

    async function settle<T>(call: () => Promise<T>): Promise<T | ComputerRefusal> {
      try {
        return await call()
      } catch (error) {
        return computerRefusal(error)
      }
    }

    /** Shows `job` unless the page moved on to another one meanwhile, and reads the machines again once it ended. */
    function landed(job: TransferJob) {
      const shown = get().transferJob
      if (shown?.job !== job.job) return
      if (job.seq < shown.seq) return
      set({ transferJob: job, transferError: null })
      if (job.done && !shown.done) for (const node of machinesOf(job)) void get().refreshComputers(node)
    }

    const refreshTemplates = (nodes: readonly NodeId[]) => {
      for (const node of nodes) void get().refreshComputers(node)
    }

    return {
      transferJob: null,
      transferSettlements: [],
      transferError: null,
      transferShown: false,
      transfersApi: api,
      planTransfer: (choice) => settle(() => api.plan(choice)),
      startTransfer: async (choice, reviewed, names) => {
        const job = await settle(() => api.start(choice, reviewed, names))
        if (!isComputerRefusal(job)) set({ transferJob: job, transferError: null, transferShown: true })
        return job
      },
      readTransfers: async () => {
        const overview = await settle(() => api.overview())
        if (isComputerRefusal(overview)) return
        const shown = get().transferJob
        set({ transferSettlements: overview.settlements })
        if (running(overview.job) && shown?.job !== overview.job.job) set({ transferJob: overview.job })
      },
      followTransfer: async () => {
        const shown = get().transferJob
        if (!running(shown)) return false
        try {
          landed(await api.status(shown.job, shown.seq, WAIT_SECONDS))
          if (get().transferJob?.done) void get().readTransfers()
        } catch (error) {
          if (get().transferJob?.job === shown.job) set({ transferError: computerRefusal(error) })
          await pause(RETRY_MS)
        }
        return running(get().transferJob)
      },
      cancelTransfer: async (index) => {
        const shown = get().transferJob
        if (shown === null) return null
        const answer = await settle(() => (index === undefined ? api.cancel(shown.job) : api.cancelItem(shown.job, index)))
        if (isComputerRefusal(answer)) return answer
        landed(answer)
        return null
      },
      abandonSettlement: async (settlement) => {
        const answer = await settle(() => api.abandon(settlement.job, settlement.index))
        if (isComputerRefusal(answer)) return answer
        set({ transferSettlements: answer.settlements })
        const shown = get().transferJob
        if (answer.job !== null && shown?.job === answer.job.job) set({ transferJob: answer.job })
        return null
      },
      showTransfer: (shown) => set({ transferShown: shown }),
      dismissTransfer: () => set({ transferJob: null, transferError: null, transferShown: false }),
      syncMirrors: async (nodes) => {
        const answer = await settle(() => api.sync())
        refreshTemplates(nodes)
        return firstFailure(answer)
      },
      stopMirror: async (home, template, node) => {
        const answer = await settle(() => api.stopMirror(home, template, node))
        refreshTemplates([home, node])
        return firstFailure(answer)
      },
      makeIndependent: async (node, template, revision) => {
        const answer = await settle(() => api.makeIndependent(node, template, revision))
        refreshTemplates([node])
        return isComputerRefusal(answer) ? answer : null
      },
    }
  }
}
