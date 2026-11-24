import type { StateCreator } from "zustand/vanilla"

import { errorMessage } from "@/lib/error-message"
import type { TaskList } from "@/orchestration/model"
import type { AppState } from "@/store"
import { controlsOf } from "@/store/controls"

const NO_REVISION = -1

/** What the session's activity reads besides its events: its task list,
 * shared by every view that shows it, and its automations' armed count. */
export interface ActivitySourcesState {
  /** Each session's task list as last read, null where the read failed. */
  taskLists: Record<string, TaskList | null>
  /** Why each session's last read failed, absent once one succeeds. */
  taskListErrors: Record<string, string>
  /** Reads the task list of `sessionId` unless the one held is as new as its
   * tasks' revision, or `again` asks anyway. Calls during a read share it,
   * and a revision that moves while it runs reads once more after. */
  readTaskList: (sessionId: string, again?: boolean) => Promise<void>
  /** Holds `list`, read just now, as the task list of `sessionId`. */
  holdTaskList: (sessionId: string, list: TaskList) => void
  /** Lists the automations of `sessionId`, which counts the armed ones,
   * unless they were listed since its last turn or failed firing. */
  readAutomations: (sessionId: string) => Promise<void>
}

function revisionOf(state: AppState, sessionId: string): number {
  return state.orchestrationRevision[sessionId] ?? 0
}

/** What changes once the armed automations may have: a turn ended or a
 * firing failed. Null while a turn runs, which may arm or disarm more. */
export function automationsKey(state: AppState, sessionId: string): string | null {
  const session = state.sessions[sessionId]
  if (session === undefined || session.turn !== null) return null
  return `${session.turns.order.length}:${controlsOf(state, sessionId).automations.failed.at(-1) ?? ""}`
}

export function createActivitySlice(): StateCreator<AppState, [], [], ActivitySourcesState> {
  return (set, get) => {
    const readAt = new Map<string, number>()
    const reading = new Map<string, Promise<void>>()
    const automationsReadAt = new Map<string, string>()
    const hold = (sessionId: string, list: TaskList | null, revision: number, error?: string) => {
      if ((readAt.get(sessionId) ?? NO_REVISION) > revision) return
      readAt.set(sessionId, revision)
      const { [sessionId]: _failed, ...taskListErrors } = get().taskListErrors
      set({ taskLists: { ...get().taskLists, [sessionId]: list }, taskListErrors: error === undefined ? taskListErrors : { ...taskListErrors, [sessionId]: error } })
    }
    const readTaskList = (sessionId: string, again = false): Promise<void> => {
      const ongoing = reading.get(sessionId)
      if (ongoing !== undefined) return ongoing
      const revision = revisionOf(get(), sessionId)
      if (!again && readAt.get(sessionId) === revision) return Promise.resolve()
      const read = get()
        .listTasks(sessionId)
        .then(
          (list) => hold(sessionId, list, revision),
          (failure: unknown) => hold(sessionId, null, revision, errorMessage(failure))
        )
        .finally(() => {
          reading.delete(sessionId)
          if (revisionOf(get(), sessionId) !== revision) void readTaskList(sessionId)
        })
      reading.set(sessionId, read)
      return read
    }
    return {
      taskLists: {},
      taskListErrors: {},
      readTaskList,
      holdTaskList: (sessionId, list) => hold(sessionId, list, revisionOf(get(), sessionId)),
      readAutomations: async (sessionId) => {
        const key = automationsKey(get(), sessionId)
        if (key === null || automationsReadAt.get(sessionId) === key) return
        automationsReadAt.set(sessionId, key)
        await get().automationControl(sessionId, { action: "list" }).catch(() => undefined)
      },
    }
  }
}
