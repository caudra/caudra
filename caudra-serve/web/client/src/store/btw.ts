import type { StateCreator } from "zustand/vanilla"

import { btwRunId, EMPTY_THREAD, reduceBtw, type BtwAction, type BtwThread } from "@/btw/reducer"
import type { RequestId } from "@/chat/types"
import { randomId } from "@/lib/random-id"
import type { AppState } from "@/store"

/** The waiting question the open panel asks about. */
export interface BtwAbout {
  requestId: RequestId
  /** Its form, as `clarify` sends it. */
  context: string
  /** The task whose conversation the side question reads, as the terminal picks it. */
  taskId?: string
}

export interface BtwState {
  btwThreads: Record<string, BtwThread>
  btwOpen: string | null
  /** What the open panel asks about, or null; it counts only while the question waits. */
  btwAbout: BtwAbout | null
  /** Opens the panel of `sessionId`, about the question `about` names where one is given. */
  setBtwOpen: (sessionId: string | null, about?: BtwAbout) => void
  receiveBtw: (sessionId: string, action: BtwAction) => void
  /** Asks about the conversation, about task `taskId` where the session
   * lists `btw/tasks`, or about the form `about` describes where it lists `btw/clarify`. */
  askBtw: (sessionId: string, question: string, taskId?: string, about?: string, options?: { catchUp: string }) => Promise<void>
  /** Stops the side question being answered, naming its native run. */
  stopBtw: (sessionId: string) => Promise<boolean>
}

/** What the open panel of `sessionId` asks about, while that question still waits there. */
export function btwAboutOpen(state: AppState, sessionId: string): BtwAbout | undefined {
  const about = state.btwAbout
  if (state.btwOpen !== sessionId || about === null) return undefined
  return state.sessions[sessionId]?.asks.some((ask) => ask.requestId === about.requestId) ? about : undefined
}

export function createBtwSlice(): StateCreator<AppState, [], [], BtwState> {
  return (set, get) => ({
    btwThreads: {},
    btwOpen: null,
    btwAbout: null,
    setBtwOpen: (btwOpen, about) => set({ btwOpen, btwAbout: about ?? null }),
    receiveBtw: (sessionId, action) => {
      const threads = get().btwThreads
      set({
        btwThreads: {
          ...threads,
          [sessionId]: reduceBtw(threads[sessionId] ?? EMPTY_THREAD, action)
        }
      })
    },
    askBtw: async (sessionId, question, taskId, about, options) => {
      const { receiveBtw, btwAsk } = get()
      const clarifying = about !== undefined
      const fresh = !clarifying && (get().btwThreads[sessionId]?.fresh ?? false)
      const key = randomId()
      receiveBtw(sessionId, { type: "asked", key, question, taskId, clarifying, catchUp: !!options })
      try {
        const { asideId, runId } = await btwAsk(sessionId, options ? "" : question, fresh, taskId, about,
          options && { focus: options.catchUp || undefined })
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
