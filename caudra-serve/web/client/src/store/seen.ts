import type { StateCreator } from "zustand/vanilla"

import { shownSessions } from "@/center/model"
import { nodeOf } from "@/lib/node"
import { needsUser, sessionAttention } from "@/sessions/organization"
import { keepsNoLooks, seenApi, type Looked } from "@/sessions/seen"
import { changedAt } from "@/sessions/triage"
import type { AppState } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"

export interface SeenState {
  /** When this device signed in and when any device last looked at each
   * session, once the server told. Null before it did, and on a server that
   * keeps no looks. */
  looked: Looked | null
  /** When the page first heard each session wait on the user, in Unix
   * milliseconds, while it waits. */
  heardWaiting: Record<string, number>
  refreshLooked: () => Promise<void>
  /** Tells the server the user looked at the session `id` now, unless the
   * last look the page knows of came after the session's last change. */
  markLooked: (id: string) => void
}

/** The sessions the user has before them: the chats the page shows and the
 * one it routes to. */
export function lookedSessions(state: Pick<AppState, "center" | "activeSessionId">): Set<string> {
  const shown = new Set(shownSessions(state.center))
  if (state.activeSessionId !== null) shown.add(state.activeSessionId)
  return shown
}

/** `previous` with the sessions of `state` that wait on the user heard at
 * `now` where it lacks them, and without those that wait no more.
 * `previous` itself while nothing changed. */
export function heardWaiting(state: AppState, previous: Record<string, number>, now: number): Record<string, number> {
  const ids = new Set([...Object.keys(state.statuses), ...Object.keys(state.sessions)])
  const waiting = [...ids].filter((id) => needsUser(sessionAttention(state, id)))
  const kept = Object.keys(previous).filter((id) => waiting.includes(id))
  if (kept.length === Object.keys(previous).length && waiting.every((id) => Object.hasOwn(previous, id))) return previous
  return Object.fromEntries(waiting.map((id) => [id, previous[id] ?? now]))
}

export function createSeenSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], SeenState> {
  return (set, get) => {
    const api = seenApi(fetch, storage)
    let keepsLooks = true
    const marking = new Set<string>()

    /** Only the list's 404 says the server keeps no looks: a look's 404 names one session it does not know. */
    function listFailed(error: unknown) {
      if (keepsNoLooks(error)) {
        keepsLooks = false
        set({ looked: null })
      } else console.debug("could not reach the looks at sessions", error)
    }

    return {
      looked: null,
      heardWaiting: {},
      refreshLooked: async () => {
        if (!keepsLooks) return
        try {
          set({ looked: await api.list() })
        } catch (error) {
          listFailed(error)
        }
      },
      markLooked: (id) => {
        const state = get()
        const row = state.known[id]
        const last = state.looked?.at[id]
        if (!keepsLooks || marking.has(id) || (row !== undefined && last !== undefined && last >= changedAt(row))) return
        marking.add(id)
        api
          .look(nodeOf(state.sessions[id] ?? row ?? state.statuses[id]), id)
          .then((at) => {
            const looked = get().looked
            if (looked !== null) set({ looked: { ...looked, at: { ...looked.at, [id]: Math.max(at, looked.at[id] ?? at) } } })
          }, (error: unknown) => console.debug("could not mark a session looked at", error))
          .finally(() => marking.delete(id))
      },
    }
  }
}
