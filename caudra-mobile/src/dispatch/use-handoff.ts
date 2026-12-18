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

export function useHandoff(source: HandoffSource | undefined) {
  const store = useContext(StoreContext)!
  const online = useApp((state) => state.connection === "online")
  const [review, setReview] = useState<{ shown: Handoff | null; changed: boolean }>({ shown: null, changed: false })
  const [error, setError] = useState<string | null>(null)
  const [attempt, setAttempt] = useState(0)
  const read = useCallback(() => readHandoff(source!, readersOf(store)), [store, source])
  const showChanged = useCallback((current: Handoff) => {
    setReview({ shown: current, changed: true })
    setError(null)
  }, [])

  useEffect(() => {
    if (source === undefined || !online) return
    let current = true
    read().then(
      (next) => {
        if (!current) return
        setReview(({ shown, changed }) => ({
          shown: next,
          changed: changed || (shown !== null && (shown.stamp !== next.stamp || shown.text !== next.text)),
        }))
        setError(null)
      },
      (failure) => current && setError(errorMessage(failure)),
    )
    return () => {
      current = false
    }
  }, [source, online, read, attempt])

  return { ...review, error, read, showChanged, retry: () => setAttempt((count) => count + 1) }
}
