import { useCallback, useEffect, useState } from "react"

import { errorMessage } from "@/lib/error-message"
import { LIST_FEATURE, type TaskList } from "@/orchestration/model"
import { sessionFeatures, useApp } from "@/store"

/** The task list of `sessionId`, read where the session lists its tasks and
 * again each time they change or `refresh` asks: null until the first answer. */
export function useTaskList(sessionId: string): { list: TaskList | null; error: string | null; refresh: () => void } {
  const listTasks = useApp((state) => state.listTasks)
  const listed = useApp((state) => sessionFeatures(state, sessionId).includes(LIST_FEATURE))
  const revision = useApp((state) => state.orchestrationRevision[sessionId] ?? 0)
  const [list, setList] = useState<TaskList | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [asked, setAsked] = useState(0)
  const refresh = useCallback(() => setAsked((count) => count + 1), [])
  useEffect(() => {
    if (!listed) return
    let current = true
    listTasks(sessionId)
      .then((answer) => {
        if (!current) return
        setList(answer)
        setError(null)
      })
      .catch((failure: unknown) => current && setError(errorMessage(failure)))
    return () => {
      current = false
    }
  }, [listTasks, sessionId, listed, revision, asked])
  return { list, error, refresh }
}
