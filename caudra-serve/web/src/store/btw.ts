import type { StateCreator } from "zustand/vanilla"

import { EMPTY_THREAD, reduceBtw, type BtwAction, type BtwThread } from "@/btw/reducer"
import { randomId } from "@/lib/random-id"
import type { AppState } from "@/store"

export interface BtwState {
  btwThreads: Record<string, BtwThread>
  btwOpen: string | null
  setBtwOpen: (sessionId: string | null) => void
  receiveBtw: (sessionId: string, action: BtwAction) => void
  askBtw: (sessionId: string, question: string) => Promise<void>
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
    askBtw: async (sessionId, question) => {
      const { receiveBtw, btwAsk } = get()
      const fresh = get().btwThreads[sessionId]?.fresh ?? false
      const key = randomId()
      receiveBtw(sessionId, { type: "asked", key, question })
      try {
        receiveBtw(sessionId, {
          type: "accepted",
          key,
          asideId: await btwAsk(sessionId, question, fresh)
        })
      } catch (error) {
        receiveBtw(sessionId, {
          type: "refused",
          key,
          error: error instanceof Error ? error.message : String(error)
        })
      }
    }
  })
}
