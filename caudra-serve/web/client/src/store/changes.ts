import type { StateCreator } from "zustand/vanilla"

import type { TurnChanges } from "@/acp/changes"
import { errorMessage } from "@/lib/error-message"
import type { AppState } from "@/store"

/** What a session's turns changed, as far as it has been read. */
export interface SessionChanges {
  turns: Record<string, TurnChanges>
  /** Every page is in, so a turn missing from `turns` changed no files. */
  complete: boolean
}

export interface ChangesState {
  turnChanges: Record<string, SessionChanges>
  /** Reads every page of the session's changed files, once. Resolves to why a page failed, else null. */
  loadChanges: (sessionId: string) => Promise<string | null>
  /** Reads one turn's changed files again, as after it ends. */
  refreshTurnChanges: (sessionId: string, messageId: string) => Promise<void>
}

export function createChangesSlice(): StateCreator<AppState, [], [], ChangesState> {
  return (set, get) => {
    const loading = new Set<string>()
    function merge(sessionId: string, turns: TurnChanges[], complete: boolean) {
      const earlier = get().turnChanges[sessionId]
      set({
        turnChanges: {
          ...get().turnChanges,
          [sessionId]: {
            turns: {
              ...earlier?.turns,
              ...Object.fromEntries(turns.map((turn) => [turn.messageId, turn]))
            },
            complete: complete || (earlier?.complete ?? false)
          }
        }
      })
    }
    return {
      turnChanges: {},
      loadChanges: async (sessionId) => {
        if (loading.has(sessionId) || get().turnChanges[sessionId]?.complete) return null
        loading.add(sessionId)
        try {
          let cursor: string | undefined
          do {
            const page = await get().sessionChanges(
              sessionId,
              cursor === undefined ? {} : { cursor }
            )
            cursor = page.nextCursor
            merge(sessionId, page.turns, cursor === undefined)
          } while (cursor !== undefined)
          return null
        } catch (error) {
          return errorMessage(error)
        } finally {
          loading.delete(sessionId)
        }
      },
      refreshTurnChanges: async (sessionId, messageId) => {
        try {
          merge(sessionId, (await get().sessionChanges(sessionId, { messageId })).turns, false)
        } catch {
          /* A turn the server has not stored yet shows once the session's pages load. */
        }
      }
    }
  }
}
