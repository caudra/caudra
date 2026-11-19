import { useCallback, useContext, useEffect, useState } from "react"

import { boardApi } from "@/board/api"
import { readHandoff, type Handoff, type HandoffReaders, type HandoffSource } from "@/dispatch/handoff"
import { errorMessage } from "@/lib/error-message"
import { StoreContext, useApp, type AppStore } from "@/store"

function readersOf(store: AppStore): HandoffReaders {
  return {
    board: (place) => boardApi(store.getState().worktreeClient(place)),
    issue: (connection, key, repo) => store.getState().integrationsClient.issue(connection, key, repo),
  }
}

/** The text a session handed `source` is first asked, read as the screen opens and again after each reconnect.
 * `changed` turns on only when a start found the text changed, and `showChanged` shows that text. */
export function useHandoff(source: HandoffSource | undefined) {
  const store = useContext(StoreContext)!
  const online = useApp((state) => state.connection === "online")
  const [shown, setShown] = useState<Handoff | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [changed, setChanged] = useState(false)
  const [attempt, setAttempt] = useState(0)
  const read = useCallback(() => readHandoff(source!, readersOf(store)), [store, source])
  const showChanged = useCallback((current: Handoff) => {
    setShown(current)
    setChanged(true)
    setError(null)
  }, [])

  useEffect(() => {
    if (source === undefined || !online) return
    let current = true
    read().then(
      (next) => {
        if (!current) return
        setShown(next)
        setError(null)
      },
      (failure) => current && setError(errorMessage(failure)),
    )
    return () => {
      current = false
    }
  }, [source, online, read, attempt])

  return { shown, error, changed, read, showChanged, retry: () => setAttempt((count) => count + 1) }
}
