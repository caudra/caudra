import { useEffect } from "react"

import { HOOK_FEATURE } from "@/acp/controls"
import { useKept } from "@/lib/use-kept"
import { hooksKey, chatOpenFor, sessionFeatures, useApp, type AppState } from "@/store"

import { activityOf, type Activity } from "./activity"
import { LIST_FEATURE } from "./model"
import { useTaskList } from "./use-task-list"

/** Whether `sessionId` answers `feature` now: its chat is open and loaded, and it lists the feature. */
function answers(state: AppState, sessionId: string, feature: string): boolean {
  return chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready" && sessionFeatures(state, sessionId).includes(feature)
}

/** What `sessionId` runs and waits on, reading its task list again as its
 * tasks change and its hooks once each turn settles. */
export function useActivity(sessionId: string): Activity {
  const lists = useApp((state) => answers(state, sessionId, LIST_FEATURE))
  useTaskList(sessionId, lists)
  const hooks = useApp((state) => (answers(state, sessionId, HOOK_FEATURE) ? hooksKey(state, sessionId) : null))
  const readHooks = useApp((state) => state.readHooks)
  useEffect(() => {
    if (hooks !== null) void readHooks(sessionId)
  }, [hooks, readHooks, sessionId])
  return useApp(useKept((state) => activityOf(state, sessionId, state.taskLists[sessionId] ?? null)))
}
