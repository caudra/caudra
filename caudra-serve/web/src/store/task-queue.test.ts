import { expect, test } from "bun:test"

import {
  QUEUE_LANES_FEATURE,
  SESSION_BOUNDARY,
  TASK_QUEUE_CHANGED,
  TASK_QUEUE_FEATURE,
  TASK_QUEUE_LIST,
  TASK_QUEUE_REFUSAL_TEXTS,
  TASK_QUEUE_STALE_TEXT,
  type TaskQueue,
  type TaskQueueItem,
} from "@/acp/controls"
import { MOVE_CHAIN_LIMIT } from "@/composer/lanes"
import { itemsOf, unreadGuidanceText } from "@/chat/reducer"
import { RETURNED_SEPARATOR, rowIdOf } from "@/composer/task-lanes"
import { controlsOf, returnedOf, shownTaskQueue, taskWaiting, type AppStore, type TokenStorage } from "@/store"
import { listing, opened, OwnerAgent, REVISION, SESSION, until } from "#web/test/owner-agent"

const TASK = "task-7"
const OTHER_TASK = "task-8"
const TASK_QUEUE_MOVE = "_caudra/task/queue/move"
const TASK_QUEUE_EDIT = "_caudra/task/queue/edit"
const TASK_QUEUE_REMOVE = "_caudra/task/queue/remove"
const EDITED = "check the docs first"
const RETURNED = ["use the cache", "then report back"]
const RUN = 9

function memoryStorage(): TokenStorage {
  const memory = new Map<string, string>()
  return { getItem: (key) => memory.get(key) ?? null, setItem: (key, value) => void memory.set(key, value), removeItem: (key) => void memory.delete(key) }
}

function guidance(id: string, overrides: Partial<TaskQueueItem> = {}): TaskQueueItem {
  return { id, text: `say ${id}`, editing: false, lane: "steer", fromAgent: false, ...overrides }
}

function held(items: TaskQueueItem[], revision = REVISION, taskId = TASK): TaskQueue {
  return { taskId, revision, delivery: "separate", items }
}

const THREE = held([guidance("g1"), guidance("g2"), guidance("g3")])

type Fenced = { taskId: string; id: string; expectedRevision: number; up?: boolean; text?: string }

/** Makes `agent` an owner whose task holds `start` and moves, edits and
 * removes its guidance as asked, answering stale to a revision it moved
 * past, and refusing the agent's own guidance. */
function guiding(agent: OwnerAgent, start: TaskQueue) {
  let queue = start
  agent.answers[TASK_QUEUE_LIST] = () => ({ tasks: [queue] })
  const answer = (change: (items: TaskQueueItem[], at: number) => TaskQueueItem[]) => (params: Fenced) => {
    if (params.expectedRevision !== queue.revision)
      return { outcome: { status: "stale", expectedRevision: params.expectedRevision, actualRevision: queue.revision }, queue }
    const at = queue.items.findIndex((item) => item.id === params.id)
    if (at < 0) return { outcome: { status: "notApplied", reason: "gone" }, queue }
    if (queue.items[at].fromAgent) return { outcome: { status: "notApplied", reason: "fromAgent" }, queue }
    queue = { ...queue, revision: queue.revision + 1, items: change([...queue.items], at) }
    return { outcome: { status: "applied" }, queue }
  }
  agent.answers[TASK_QUEUE_MOVE] = answer((items, at) => {
    const [entry] = items.splice(at, 1)
    items.splice(at - 1, 0, entry)
    return items
  })
  agent.answers[TASK_QUEUE_EDIT] = answer((items, at) => items.map((item, index) => (index === at ? { ...item, text: EDITED } : item)))
  agent.answers[TASK_QUEUE_REMOVE] = answer((items, at) => items.filter((_, index) => index !== at))
  return {
    /** The task reads its first guidance, which moves the revision. */
    read: () => {
      queue = { ...queue, revision: queue.revision + 1, items: queue.items.slice(1) }
      return queue
    },
  }
}

async function guided(start = THREE): Promise<[AppStore, OwnerAgent, ReturnType<typeof guiding>]> {
  const agent = listing([QUEUE_LANES_FEATURE, TASK_QUEUE_FEATURE])
  const owner = guiding(agent, start)
  const [store] = await opened(agent)
  await store.getState().refreshQueue(SESSION)
  return [store, agent, owner]
}

/** Answers the owner's last `method` request with `result`, as an owner slower than its own notifications. */
function answerLate(agent: OwnerAgent, method: string, result: unknown) {
  const { id } = agent.received.findLast((request) => request.method === method) as { id: number }
  agent.push({ id, result })
}

function changed(agent: OwnerAgent, queue: TaskQueue, extra: Record<string, unknown> = {}) {
  agent.push({ method: TASK_QUEUE_CHANGED, params: { sessionId: SESSION, ...queue, ...extra } })
}

const texts = (store: AppStore, taskId = TASK) => shownTaskQueue(controlsOf(store.getState(), SESSION), taskId)?.items.map((item) => item.summary)
const notice = (store: AppStore) => controlsOf(store.getState(), SESSION).taskNotice?.text ?? null

test("the page announces it takes task guidance", async () => {
  const [, agent] = await opened()

  expect(agent.requests("initialize")[0]).toMatchObject({ clientCapabilities: { _meta: { "caudra/taskQueue": true } } })
})

test.each([
  ["lists", [TASK_QUEUE_FEATURE], 1],
  ["never lists", [QUEUE_LANES_FEATURE], 0],
])("a session load %s task guidance as the session offers it", async (_, features, lists) => {
  const agent = listing(features)
  guiding(agent, THREE)
  const [store] = await opened(agent)

  agent.push({ method: SESSION_BOUNDARY, params: { sessionId: SESSION, sequence: 4, runId: RUN } })
  await until(() => agent.requests("session/load").length === 1 && store.getState().sessions[SESSION].readiness === "ready")
  await until(() => agent.requests(TASK_QUEUE_LIST).length === lists && (lists === 0 || texts(store) !== undefined))

  expect(agent.requests(TASK_QUEUE_LIST)).toHaveLength(lists)
  expect(taskWaiting(store.getState(), SESSION, TASK)).toBe(lists === 0 ? null : THREE.items.length)
})

test("a task's guidance changes only forward, and an ended task drops it", async () => {
  const [store, agent] = await guided()

  changed(agent, held([guidance("g2")], REVISION + 2))
  changed(agent, held([guidance("g9")], REVISION + 1))
  changed(agent, held([], REVISION + 3, OTHER_TASK))
  await until(() => texts(store, OTHER_TASK) !== undefined)
  expect(texts(store)).toEqual(["say g2"])

  changed(agent, held([], REVISION + 2), { ended: true })
  await until(() => texts(store) === undefined)
  expect(texts(store, OTHER_TASK)).toEqual([])
})

test("a listing drops the tasks it leaves out", async () => {
  const [store] = await guided()
  store.getState().receiveTaskQueue({ sessionId: SESSION, ...held([guidance("o1")], REVISION, OTHER_TASK) })

  store.getState().receiveTaskQueues(SESSION, [held([guidance("g3")], REVISION + 1)])

  expect(texts(store)).toEqual(["say g3"])
  expect(texts(store, OTHER_TASK)).toBeUndefined()
})

test("guidance the task gave back waits for its message box, joined, and goes once taken", async () => {
  const [store, agent] = await guided()

  changed(agent, held([], REVISION + 1), { withdrawn: [{ id: "g1", text: RETURNED[0] }] })
  changed(agent, held([], REVISION + 2), { ended: true, withdrawn: [{ id: "g2", text: RETURNED[1] }] })
  await until(() => returnedOf(store.getState(), SESSION, TASK)?.length === 2)

  await until(() => itemsOf(store.getState().sessions[SESSION]).some(item => item.type === "notice" && item.text === unreadGuidanceText(TASK)))
  expect(store.getState().takeReturnedGuidance(SESSION, TASK)).toBe(RETURNED.join(RETURNED_SEPARATOR))
  expect(store.getState().takeReturnedGuidance(SESSION, TASK)).toBeNull()
})

test("guidance given back outlives a reload until taken", async () => {
  const saved = memoryStorage()
  const [store, agent] = await opened(listing([TASK_QUEUE_FEATURE]), saved)
  changed(agent, held([], REVISION + 1), { ended: true, withdrawn: [{ id: "g1", text: RETURNED[0] }] })
  await until(() => returnedOf(store.getState(), SESSION, TASK) !== undefined)

  const [reloaded] = await opened(listing([TASK_QUEUE_FEATURE]), saved)

  expect(reloaded.getState().takeReturnedGuidance(SESSION, TASK)).toBe(RETURNED[0])
  const [again] = await opened(listing([TASK_QUEUE_FEATURE]), saved)
  expect(returnedOf(again.getState(), SESSION, TASK)).toBeUndefined()
})

test.each([
  ["a listing", (store: AppStore) => store.getState().receiveTaskQueues(SESSION, [THREE])],
  ["a change", (store: AppStore) => store.getState().receiveTaskQueue({ sessionId: SESSION, ...held([guidance("g1")], REVISION + 5) })],
])("%s that crossed the word a task ended never brings it back", async (_, late) => {
  const [store, agent] = await guided()
  changed(agent, held([], REVISION + 1), { ended: true })
  await until(() => texts(store) === undefined)

  late(store)

  expect(texts(store)).toBeUndefined()
})

test("a change answered after its task ended leaves the task gone and says nothing", async () => {
  const [store, agent] = await guided()
  delete agent.answers[TASK_QUEUE_REMOVE]
  const removing = store.getState().changeTaskQueue(SESSION, TASK, { kind: "remove", id: "g1" })

  changed(agent, held([], REVISION + 1), { ended: true })
  await until(() => texts(store) === undefined && agent.requests(TASK_QUEUE_REMOVE).length === 1)
  answerLate(agent, TASK_QUEUE_REMOVE, { outcome: { status: "applied" }, queue: held([guidance("g2"), guidance("g3")], REVISION + 1) })

  expect(await removing).toBe(false)
  expect(texts(store)).toBeUndefined()
  expect(notice(store)).toBeNull()
})

test("an edit answered stale while its guidance still waits is sent once more, at the new revision", async () => {
  const [store, agent, owner] = await guided()
  owner.read()

  const applied = await store.getState().changeTaskQueue(SESSION, TASK, { kind: "edit", id: "g2", text: EDITED })

  expect(applied).toBe(true)
  expect(agent.requests(TASK_QUEUE_EDIT).map((params) => params.expectedRevision)).toEqual([REVISION, REVISION + 1])
  expect(texts(store)).toEqual([EDITED, "say g3"])
  expect(notice(store)).toBeNull()
})

test("a delete answered stale once the task read the guidance says so and is not sent again", async () => {
  const [store, agent, owner] = await guided()
  owner.read()

  const applied = await store.getState().changeTaskQueue(SESSION, TASK, { kind: "remove", id: "g1" })

  expect(applied).toBe(false)
  expect(agent.requests(TASK_QUEUE_REMOVE)).toHaveLength(1)
  expect(notice(store)).toBe(TASK_QUEUE_REFUSAL_TEXTS.gone)
})

test("a change the owner refuses as the agent's own leaves the guidance as listed and says why", async () => {
  const [store] = await guided(held([guidance("u1"), guidance("u2", { fromAgent: true })]))

  const applied = await store.getState().changeTaskQueue(SESSION, TASK, { kind: "remove", id: "u2" })

  expect(applied).toBe(false)
  expect(texts(store)).toEqual(["say u1", "say u2"])
  expect(notice(store)).toBe(TASK_QUEUE_REFUSAL_TEXTS.fromAgent)
})

test("a place two up shows at once and goes out as two moves, each at the revision listed then", async () => {
  const [store, agent] = await guided()

  const moving = store.getState().moveTaskGuidance(SESSION, TASK, { kind: "place", id: rowIdOf("g3"), before: rowIdOf("g1") })
  expect(texts(store)).toEqual(["say g3", "say g1", "say g2"])

  expect(await moving).toBe(true)
  expect(agent.requests(TASK_QUEUE_MOVE)).toEqual([
    { sessionId: SESSION, taskId: TASK, id: "g3", up: true, expectedRevision: REVISION },
    { sessionId: SESSION, taskId: TASK, id: "g3", up: true, expectedRevision: REVISION + 1 },
  ])
  expect(texts(store)).toEqual(["say g3", "say g1", "say g2"])
  expect(controlsOf(store.getState(), SESSION).taskMoves[TASK]).toEqual([])
})

test("a move the owner refuses snaps back and says why", async () => {
  const [store, agent] = await guided()
  agent.answers[TASK_QUEUE_MOVE] = { outcome: { status: "notApplied", reason: "fromAgent" }, queue: THREE }

  const applied = await store.getState().moveTaskGuidance(SESSION, TASK, { kind: "step", id: rowIdOf("g2"), up: true })

  expect(applied).toBe(false)
  expect(texts(store)).toEqual(["say g1", "say g2", "say g3"])
  expect(notice(store)).toBe(TASK_QUEUE_REFUSAL_TEXTS.fromAgent)
})

test("a move whose place no longer holds after a stale answer stops and says so", async () => {
  const [store, agent, owner] = await guided()
  owner.read()

  const applied = await store.getState().moveTaskGuidance(SESSION, TASK, { kind: "place", id: rowIdOf("g3"), before: rowIdOf("g1") })

  expect(applied).toBe(false)
  expect(agent.requests(TASK_QUEUE_MOVE)).toHaveLength(1)
  expect(notice(store)).toBe(TASK_QUEUE_STALE_TEXT)
})

test("moves past the chain's limit are turned away", async () => {
  const [store] = await guided()
  const step = () => store.getState().moveTaskGuidance(SESSION, TASK, { kind: "step", id: rowIdOf("g3"), up: true })
  const waiting = Array.from({ length: MOVE_CHAIN_LIMIT }, step)

  expect(await step()).toBe(false)
  await Promise.all(waiting)
})

test("an edit saved after the task read its guidance closes and goes to the message box", async () => {
  const [store, , owner] = await guided()
  store.getState().editTaskGuidance(SESSION, TASK, "g1")
  store.getState().setTaskEditText(SESSION, EDITED)
  owner.read()

  const saved = await store.getState().saveTaskEdit(SESSION)

  expect(saved).toBe(false)
  expect(controlsOf(store.getState(), SESSION).taskEdit).toBeNull()
  expect(returnedOf(store.getState(), SESSION, TASK)).toEqual([{ id: "g1", text: EDITED, edited: true }])
})

test.each([
  ["typed over", EDITED, [{ id: "g1", text: EDITED, edited: true }]],
  ["left as it was", "say g1", undefined],
])("an editor whose guidance the task read closes, and text %s goes back", async (_, typed, back) => {
  const [store, agent] = await guided()
  store.getState().editTaskGuidance(SESSION, TASK, "g1")
  store.getState().setTaskEditText(SESSION, typed)

  changed(agent, held([guidance("g2"), guidance("g3")], REVISION + 1))
  await until(() => controlsOf(store.getState(), SESSION).taskEdit === null)

  expect(returnedOf(store.getState(), SESSION, TASK)).toEqual(back)
})

test("an editor open as its task ends, mid-save, gives back the typed text once, over the task's copy", async () => {
  const [store, agent] = await guided()
  delete agent.answers[TASK_QUEUE_EDIT]
  store.getState().editTaskGuidance(SESSION, TASK, "g1")
  store.getState().setTaskEditText(SESSION, EDITED)
  const saving = store.getState().saveTaskEdit(SESSION)

  changed(agent, held([], REVISION + 1), { ended: true, withdrawn: [{ id: "g1", text: "say g1" }, { id: "g2", text: "say g2" }] })
  await until(() => texts(store) === undefined && agent.requests(TASK_QUEUE_EDIT).length === 1)
  answerLate(agent, TASK_QUEUE_EDIT, { outcome: { status: "notApplied", reason: "gone" }, queue: null })

  expect(await saving).toBe(false)
  expect(controlsOf(store.getState(), SESSION).taskEdit).toBeNull()
  expect(store.getState().takeReturnedGuidance(SESSION, TASK)).toBe([EDITED, "say g2"].join(RETURNED_SEPARATOR))
})

test("a listing that leaves a task out drops its moves and its notice", async () => {
  const [store] = await guided()
  store.getState().patchControls(SESSION, { taskNotice: { taskId: TASK, text: TASK_QUEUE_STALE_TEXT }, taskMoves: { [TASK]: [{ move: { kind: "step", id: rowIdOf("g2"), up: true }, sent: null }] } })

  store.getState().receiveTaskQueues(SESSION, [held([], REVISION, OTHER_TASK)])

  expect(controlsOf(store.getState(), SESSION).taskMoves).toEqual({})
  expect(notice(store)).toBeNull()
})
