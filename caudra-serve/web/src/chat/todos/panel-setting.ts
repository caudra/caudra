import { useSyncExternalStore } from "react"

import { toggleSetting } from "#web/lib/toggle-setting"

export const TODO_PANEL_KEY = "caudra-todo-panel"

/** Whether the todo list shows above the composer. Only the reader opens it,
 * and the choice holds for every chat in this browser. */
export const useTodoPanel = toggleSetting(TODO_PANEL_KEY, { on: "open", off: "closed", fallback: false })

const sheetListeners = new Set<() => void>()
let sheetSource: string | null = null

/** The conversation a list belongs to: the session, or its child `subagentId`. */
export function todoSource(sessionId: string, subagentId: string | null): string {
  return subagentId === null ? sessionId : `${sessionId}/${subagentId}`
}

/** Opens the list of `source` in a sheet on a phone, or closes the sheet with null. */
export function showTodoSheet(source: string | null) {
  if (source === sheetSource) return
  sheetSource = source
  for (const listener of sheetListeners) listener()
}

function subscribeSheet(listener: () => void) {
  sheetListeners.add(listener)
  return () => {
    sheetListeners.delete(listener)
  }
}

const readSheet = () => sheetSource

/** Whether a phone shows the list of `source` in a sheet, and its setter. */
export function useTodoSheet(source: string): [boolean, (open: boolean) => void] {
  const open = useSyncExternalStore(subscribeSheet, readSheet, readSheet) === source
  const setOpen = (next: boolean) => {
    if (next) showTodoSheet(source)
    else if (sheetSource === source) showTodoSheet(null)
  }
  return [open, setOpen]
}
