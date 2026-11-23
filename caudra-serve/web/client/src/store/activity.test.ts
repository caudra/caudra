import { describe, expect, test } from "bun:test"
import { createStore } from "zustand/vanilla"

import { AUTOMATION_FIRED, NO_AUTOMATION_WATCH, heardFiring, type ControlResult } from "@/acp/controls"
import { emptySession } from "@/chat/reducer"
import type { RunningTurn } from "@/chat/types"
import type { TaskList } from "@/orchestration/model"
import type { AppState } from "@/store"
import { automationsKey, createActivitySlice } from "@/store/activity"
import { NO_CONTROLS } from "@/store/controls"

const SESSION = "parent"
const LIST_FAILED = "listing failed"
const FIRST: TaskList = { tasks: [], workflows: [] }
const SECOND: TaskList = { tasks: [], workflows: [{ run_id: "run-2" } as TaskList["workflows"][number]] }
const LISTED: ControlResult = { kind: "automations", text: "", detail: [] }
const RUNNING_TURN = { promptId: null } as unknown as RunningTurn

function deferred<T>() {
  return Promise.withResolvers<T>()
}

function activityStore() {
  const reads: ReturnType<typeof deferred<TaskList>>[] = []
  const automationRequests: string[] = []
  const store = createStore<AppState>()((...slice) => ({
    ...({
      orchestrationRevision: {},
      sessions: { [SESSION]: emptySession(SESSION, null) },
      sessionControls: {},
      listTasks: () => {
        const read = deferred<TaskList>()
        reads.push(read)
        return read.promise
      },
      automationControl: async (sessionId: string) => {
        automationRequests.push(sessionId)
        return LISTED
      },
    } as unknown as AppState),
    ...createActivitySlice()(...slice),
  }))
  const revise = (revision: number) => store.setState({ orchestrationRevision: { [SESSION]: revision } })
  return { store, reads, automationRequests, revise }
}

describe("task list", () => {
  test("calls during a read share it", async () => {
    const { store, reads } = activityStore()
    const first = store.getState().readTaskList(SESSION)
    const second = store.getState().readTaskList(SESSION)
    expect(reads).toHaveLength(1)
    reads[0].resolve(FIRST)
    await Promise.all([first, second])
    expect(store.getState().taskLists[SESSION]).toBe(FIRST)
  })

  test("a list as new as the tasks' revision is not read again", async () => {
    const { store, reads } = activityStore()
    const read = store.getState().readTaskList(SESSION)
    reads[0].resolve(FIRST)
    await read
    await store.getState().readTaskList(SESSION)
    expect(reads).toHaveLength(1)
  })

  test("a revision that moves during a read reads once more after it", async () => {
    const { store, reads, revise } = activityStore()
    const read = store.getState().readTaskList(SESSION)
    revise(1)
    revise(2)
    expect(store.getState().readTaskList(SESSION)).toBe(read)
    reads[0].resolve(FIRST)
    await read
    expect(reads).toHaveLength(2)
    const again = store.getState().readTaskList(SESSION)
    reads[1].resolve(SECOND)
    await again
    expect(store.getState().taskLists[SESSION]).toBe(SECOND)
  })

  test("a failed read holds no list until the tasks change", async () => {
    const { store, reads, revise } = activityStore()
    store.getState().holdTaskList(SESSION, FIRST)
    revise(1)
    const read = store.getState().readTaskList(SESSION)
    reads[0].reject(new Error(LIST_FAILED))
    await read
    expect(store.getState().taskLists[SESSION]).toBeNull()
    expect(store.getState().taskListErrors[SESSION]).toBe(LIST_FAILED)
    await store.getState().readTaskList(SESSION)
    expect(reads).toHaveLength(1)
  })

  test("a read asked for again reads a list as new as the revision, and clears the failure", async () => {
    const { store, reads } = activityStore()
    const failed = store.getState().readTaskList(SESSION)
    reads[0].reject(new Error(LIST_FAILED))
    await failed
    const again = store.getState().readTaskList(SESSION, true)
    reads[1].resolve(FIRST)
    await again
    expect(store.getState().taskLists[SESSION]).toBe(FIRST)
    expect(store.getState().taskListErrors[SESSION]).toBeUndefined()
  })

  test("a read of an older revision never replaces a newer list", async () => {
    const { store, reads, revise } = activityStore()
    const read = store.getState().readTaskList(SESSION)
    revise(1)
    store.getState().holdTaskList(SESSION, SECOND)
    reads[0].resolve(FIRST)
    await read
    expect(store.getState().taskLists[SESSION]).toBe(SECOND)
  })
})

describe("automations", () => {
  test("are listed once each turn settles and again after a failed firing", async () => {
    const { store, automationRequests } = activityStore()
    await store.getState().readAutomations(SESSION)
    await store.getState().readAutomations(SESSION)
    expect(automationRequests).toEqual([SESSION])
    const automations = heardFiring(NO_AUTOMATION_WATCH, { type: AUTOMATION_FIRED, fire_id: "fire-1", status: "failed" })
    store.setState({ sessionControls: { [SESSION]: { ...NO_CONTROLS, automations } } })
    await store.getState().readAutomations(SESSION)
    expect(automationRequests).toEqual([SESSION, SESSION])
  })

  test("wait while a turn runs", async () => {
    const { store, automationRequests } = activityStore()
    store.setState({ sessions: { [SESSION]: { ...emptySession(SESSION, null), turn: RUNNING_TURN } } })
    expect(automationsKey(store.getState(), SESSION)).toBeNull()
    await store.getState().readAutomations(SESSION)
    expect(automationRequests).toEqual([])
  })
})
