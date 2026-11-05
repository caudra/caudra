import type { StateCreator } from "zustand/vanilla"

import {
  NODE_EVENT,
  readStatus,
  RENEW_EVENT,
  SNAPSHOT_EVENT,
  STATUS_EVENT,
  StatusRefused,
  type SessionStatus,
  type StatusEvent,
} from "@/status/stream"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import type { AppState } from "@/store"
import { UNAUTHORIZED, type Fetch, type TokenStorage } from "@/store/shell"

export const STATUS_RETRY_FIRST_MS = 1000
export const STATUS_RETRY_MAX_MS = 15000

export interface StatusDeps {
  fetch: Fetch
  storage: TokenStorage
  /** Runs `run` after `ms`, unless the cancel it returns runs first. */
  setTimeout: (run: () => void, ms: number) => () => void
}

export interface StatusState {
  unseenSessions: Record<string, true>
  seeSession: (id: string) => void
  /** What each session open anywhere does, by session id. */
  statuses: Record<string, SessionStatus>
  /** Whether `statuses` is live, rather than what was last heard before the
   * stream dropped. */
  statusLive: boolean
  /** Follows the status stream, reconnecting with backoff, until
   * `stopStatus`. */
  followStatus: () => void
  stopStatus: () => void
}

function applied(
  statuses: Record<string, SessionStatus>,
  status: SessionStatus
): Record<string, SessionStatus> {
  const next = { ...statuses }
  if (status.holder === null) {
    delete next[status.session]
  } else {
    next[status.session] = status
  }
  return next
}

export function createStatusSlice(deps: StatusDeps): StateCreator<AppState, [], [], StatusState> {
  return (set, get) => {
    let following: AbortController | null = null
    let cancelRetry: (() => void) | null = null
    let retryMs = STATUS_RETRY_FIRST_MS
    /** The server ended the stream at its age, so the next opens at once and
     * what was heard stays live until its snapshot replaces it. */
    let renewed = false
    /** The linked nodes the page asked the hub about, so rows of their
     * sessions can name their machine. */
    const named = new Set<NodeId>()

    function nameNodes(statuses: SessionStatus[]) {
      const unnamed = statuses.map(nodeOf).filter((node) => node !== SELF_NODE && !named.has(node))
      if (unnamed.length === 0) return
      for (const node of unnamed) named.add(node)
      void get().refreshNodes()
    }

    function routeOwners(statuses: SessionStatus[]) {
      for (const status of statuses) {
        const session = get().sessions[status.session]
        const owner = status.held_by
        if (!session || !owner || status.offline || session.instance !== undefined || status.session !== get().activeSessionId) continue
        get().open({ id: session.id, cwd: session.cwd, title: session.title, node: owner.node, instance: owner.instance })
      }
    }

    function hear(event: StatusEvent) {
      if (event.kind === SNAPSHOT_EVENT) {
        retryMs = STATUS_RETRY_FIRST_MS
        set({
          statuses: Object.fromEntries(event.sessions.map((status) => [status.session, status])),
          statusLive: true,
        })
        nameNodes(event.sessions)
        routeOwners(event.sessions)
      } else if (event.kind === STATUS_EVENT) {
        nameNodes([event.status])
        const state = get()
        const previous = state.statuses[event.status.session]
        const finished =
          previous?.state === "working" &&
          (event.status.state === "idle" || event.status.state === "done") &&
          state.activeSessionId !== event.status.session
        set({
          statuses: applied(state.statuses, event.status),
          ...(finished
            ? { unseenSessions: { ...state.unseenSessions, [event.status.session]: true } }
            : {}),
        })
        routeOwners([event.status])
        if (
          !previous ||
          previous.holder !== event.status.holder ||
          previous.node !== event.status.node ||
          previous.saved !== event.status.saved
        ) {
          void get().refreshProjects()
          void get().refreshSessions()
        }
      } else if (event.kind === NODE_EVENT) {
        get().hearNodes(event.presences)
      } else if (event.kind === RENEW_EVENT) {
        renewed = true
      }
    }

    /** A signed-out browser waits for its next sign-in instead. */
    function retry(error: unknown) {
      if (error instanceof StatusRefused && error.status === UNAUTHORIZED) {
        return
      }
      cancelRetry = deps.setTimeout(() => {
        cancelRetry = null
        followStatus()
      }, retryMs)
      retryMs = Math.min(retryMs * 2, STATUS_RETRY_MAX_MS)
    }

    function followStatus() {
      if (following !== null || cancelRetry !== null) {
        return
      }
      const attempt = new AbortController()
      following = attempt
      renewed = false
      readStatus(deps.fetch, deps.storage, attempt.signal, hear).then(
        () => settle(attempt, null),
        (error: unknown) => settle(attempt, error)
      )
    }

    function settle(attempt: AbortController, error: unknown) {
      if (following !== attempt) {
        return
      }
      following = null
      if (error === null && renewed) {
        followStatus()
        return
      }
      set({ statusLive: false })
      if (error !== null) {
        console.debug("session status stream dropped", error)
      }
      retry(error)
    }

    return {
      unseenSessions: {},
      seeSession: (id) => {
        if (!Object.hasOwn(get().unseenSessions, id)) return
        const next = { ...get().unseenSessions }
        delete next[id]
        set({ unseenSessions: next })
      },
      statuses: {},
      statusLive: false,
      followStatus,
      stopStatus: () => {
        following?.abort()
        following = null
        cancelRetry?.()
        cancelRetry = null
        retryMs = STATUS_RETRY_FIRST_MS
        set({ statusLive: false })
      },
    }
  }
}
