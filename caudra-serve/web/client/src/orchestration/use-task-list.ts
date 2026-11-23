import { useCallback, useEffect } from "react"

import { LIST_FEATURE, type TaskList } from "@/orchestration/model"
import { sessionFeatures, useApp } from "@/store"

/** The task list of `sessionId` as the store holds it for every view, read
 * again each time its tasks change while `needed`, or when `refresh` asks,
 * which settles once the read does: null until the first answer. Views
 * showing it at once share each read. */
export function useTaskList(sessionId: string, needed = true): { list: TaskList | null; error: string | null; refresh: () => Promise<void> } {
  const readTaskList = useApp((state) => state.readTaskList)
  const reads = useApp((state) => needed && sessionFeatures(state, sessionId).includes(LIST_FEATURE))
  const revision = useApp((state) => state.orchestrationRevision[sessionId] ?? 0)
  const list = useApp((state) => state.taskLists[sessionId] ?? null)
  const error = useApp((state) => state.taskListErrors[sessionId] ?? null)
  const refresh = useCallback(() => readTaskList(sessionId, true), [readTaskList, sessionId])
  useEffect(() => {
    if (reads) void readTaskList(sessionId)
  }, [readTaskList, sessionId, reads, revision])
  return { list, error, refresh }
}
