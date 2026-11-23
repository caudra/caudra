import { useCallback, useEffect, useState } from "react"

import { errorMessage } from "@/lib/error-message"
import { LIST_FEATURE, type TaskList } from "@/orchestration/model"
import { sessionFeatures, useApp } from "@/store"

/** The task list of `sessionId` as the store holds it for every view, read
 * again each time its tasks change or `refresh` asks: null until the first
 * answer. A read this view asked for holds its answer for the others too. */
export function useTaskList(sessionId: string): { list: TaskList | null; error: string | null; refresh: () => void } {
  const listTasks = useApp((state) => state.listTasks)
  const holdTaskList = useApp((state) => state.holdTaskList)
  const listed = useApp((state) => sessionFeatures(state, sessionId).includes(LIST_FEATURE))
  const revision = useApp((state) => state.orchestrationRevision[sessionId] ?? 0)
  const list = useApp((state) => state.taskLists[sessionId] ?? null)
  const [error, setError] = useState<string | null>(null)
  const [asked, setAsked] = useState(0)
  const refresh = useCallback(() => setAsked((count) => count + 1), [])
  useEffect(() => {
    if (!listed) return
    let current = true
    listTasks(sessionId)
      .then((answer) => {
        holdTaskList(sessionId, answer)
        if (current) setError(null)
      })
      .catch((failure: unknown) => current && setError(errorMessage(failure)))
    return () => {
      current = false
    }
  }, [listTasks, holdTaskList, sessionId, listed, revision, asked])
  return { list, error, refresh }
}
