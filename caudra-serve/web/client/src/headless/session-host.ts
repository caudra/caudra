import { useState } from "react"

import { errorMessage } from "@/lib/error-message"
import type { HostAction, HostRequest, HostResult, SessionHost } from "@/sessions/hosts"
import { sessionHostOf, useApp } from "@/store"

export interface SessionHostControl {
  /** The host the server lists for the session, or null where it lists none. */
  host: SessionHost | null
  /** The action under way, until the server answers. */
  acting: HostAction | null
  /** Why the server refused the latest action, until the next one. */
  error: string | null
  act: (action: HostAction) => Promise<void>
}

/** Starts, stops or restarts the host of `sessionId`, keeping why the server refused. */
export function useSessionHost(sessionId: string): SessionHostControl {
  const host = useApp((state) => sessionHostOf(state, sessionId))
  const actOn = useApp((state) => state.actOnSessionHosts)
  const [acting, setActing] = useState<HostAction | null>(null)
  const [error, setError] = useState<string | null>(null)
  const act = async (action: HostAction) => {
    setActing(action)
    setError(null)
    try {
      const refused = (await actOn({ action, session: sessionId })).find((result) => result.session === sessionId)?.error
      if (refused !== undefined) setError(refused)
    } catch (refusal) {
      setError(errorMessage(refusal))
    } finally {
      setActing(null)
    }
  }
  return { host, acting, error, act }
}

export interface BulkHostActions {
  acting: HostRequest["action"] | null
  /** Each host's result of the latest bulk action, until the next one. */
  results: HostResult[] | null
  error: string | null
  act: (request: HostRequest) => Promise<void>
}

/** Acts on several hosts at once, keeping each one's result. */
export function useBulkHostActions(): BulkHostActions {
  const actOn = useApp((state) => state.actOnSessionHosts)
  const [acting, setActing] = useState<HostRequest["action"] | null>(null)
  const [results, setResults] = useState<HostResult[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const act = async (request: HostRequest) => {
    setActing(request.action)
    setError(null)
    setResults(null)
    try {
      setResults(await actOn(request))
    } catch (refusal) {
      setError(errorMessage(refusal))
    } finally {
      setActing(null)
    }
  }
  return { acting, results, error, act }
}
