import { useEffect } from "react"

import { AUTOMATION_FEATURE } from "@/acp/controls"
import { useKept } from "@/lib/use-kept"
import { automationsKey, chatOpenFor, sessionFeatures, useApp, type AppState } from "@/store"

import { activityOf, type Activity } from "./activity"
import { LIST_FEATURE } from "./model"

/** Whether `sessionId` answers `feature` now: its chat is open and loaded, and it lists the feature. */
function answers(state: AppState, sessionId: string, feature: string): boolean {
  return chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready" && sessionFeatures(state, sessionId).includes(feature)
}

/** What `sessionId` runs and waits on, reading its task list again as its
 * tasks change and its automations once each turn settles. */
export function useActivity(sessionId: string): Activity {
  const lists = useApp((state) => answers(state, sessionId, LIST_FEATURE))
  const revision = useApp((state) => state.orchestrationRevision[sessionId] ?? 0)
  const automations = useApp((state) => (answers(state, sessionId, AUTOMATION_FEATURE) ? automationsKey(state, sessionId) : null))
  const readTaskList = useApp((state) => state.readTaskList)
  const readAutomations = useApp((state) => state.readAutomations)
  useEffect(() => {
    if (lists) void readTaskList(sessionId)
  }, [lists, revision, readTaskList, sessionId])
  useEffect(() => {
    if (automations !== null) void readAutomations(sessionId)
  }, [automations, readAutomations, sessionId])
  return useApp(useKept((state) => activityOf(state, sessionId, state.taskLists[sessionId] ?? null)))
}
