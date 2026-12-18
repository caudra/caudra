import type { StateCreator } from "zustand/vanilla"

import { hostsShown, sessionHostsApi, type HostRequest, type HostResult, type SessionHost, type SessionHosts } from "@/sessions/hosts"
import type { AppState } from "@/store"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

export interface SessionHostsState {
  /** The server's session hosts once listed; null before, or when it runs none. */
  sessionHosts: SessionHosts | null
  sessionHostsError: string | null
  refreshSessionHosts: () => Promise<void>
  /** Starts, stops or restarts hosts, and answers each one's result. Throws
   * what the server said when it refused the whole request. */
  actOnSessionHosts: (request: HostRequest) => Promise<HostResult[]>
}

/** The host of `sessionId`, when the server lists one. */
export function sessionHostOf(state: Pick<SessionHostsState, "sessionHosts">, sessionId: string): SessionHost | null {
  return state.sessionHosts?.hosts.find((host) => host.session === sessionId) ?? null
}

export function sessionHostsOn(state: Pick<SessionHostsState, "sessionHosts">): boolean {
  return hostsShown(state.sessionHosts)
}

export function createSessionHostsSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], SessionHostsState> {
  return (set, get) => {
    const api = sessionHostsApi(fetch, storage)
    let listing = 0

    async function refreshSessionHosts() {
      const attempt = ++listing
      try {
        const sessionHosts = await api.list()
        if (attempt === listing) set({ sessionHosts, sessionHostsError: null })
      } catch (error) {
        if (attempt === listing) set({ sessionHostsError: failureText(error, get().refresh) })
      }
    }

    return {
      sessionHosts: null,
      sessionHostsError: null,
      refreshSessionHosts,
      actOnSessionHosts: async (request) => {
        try {
          const results = await api.act(request)
          for (const { session, error } of results) {
            if (error !== undefined) continue
            if (request.action === "stop") get().hostStopped(session)
            else if (request.action === "start") get().hostStarted(session)
          }
          return results
        } finally {
          await refreshSessionHosts()
        }
      },
    }
  }
}
