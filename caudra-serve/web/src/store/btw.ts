import type { StateCreator } from "zustand/vanilla"

import { btwRunId, EMPTY_THREAD, reduceBtw, type BtwAction, type BtwThread } from "@/btw/reducer"
import { randomId } from "@/lib/random-id"
import type { AppState } from "@/store"

export interface BtwState {
  btwThreads: Record<string, BtwThread>
  btwOpen: string | null
  setBtwOpen: (sessionId: string | null) => void
  receiveBtw: (sessionId: string, action: BtwAction) => void
  /** Asks about the conversation, or about task `taskId` where the
   * session lists `btw/tasks`. */
  askBtw: (sessionId: string, question: string, taskId?: string) => Promise<void>
  /** Stops the side question being answered, naming its native run. */
  stopBtw: (sessionId: string) => Promise<boolean>
}

export function createBtwSlice(): StateCreator<AppState, [], [], BtwState> {
  return (set, get) => ({
    btwThreads: {},
    btwOpen: null,
    setBtwOpen: (btwOpen) => set({ btwOpen }),
    receiveBtw: (sessionId, action) => {
      const threads = get().btwThreads
      set({
        btwThreads: {
          ...threads,
          [sessionId]: reduceBtw(threads[sessionId] ?? EMPTY_THREAD, action)
        }
      })
    },
    askBtw: async (sessionId, question, taskId) => {
      const { receiveBtw, btwAsk } = get()
      const fresh = get().btwThreads[sessionId]?.fresh ?? false
      const key = randomId()
      receiveBtw(sessionId, { type: "asked", key, question, taskId })
      try {
        const { asideId, runId } = await btwAsk(sessionId, question, fresh, taskId)
        receiveBtw(sessionId, { type: "accepted", key, asideId, runId })
      } catch (error) {
        receiveBtw(sessionId, {
          type: "refused",
          key,
          error: error instanceof Error ? error.message : String(error)
        })
      }
    },
    stopBtw: (sessionId) =>
      get().btwCancel(sessionId, btwRunId(get().btwThreads[sessionId] ?? EMPTY_THREAD))
  })
}
