import type { StateCreator } from "zustand/vanilla"

import {
  AUTOMATION_CONTROL,
  AUTOMATIONS_LISTED,
  AUTOPILOT_CONTROL,
  GOAL_CONTROL,
  LIVE_SWITCH,
  NO_AUTOMATION_WATCH,
  NO_RUNTIME,
  QUEUE_CONTENT_FEATURE,
  QUEUE_PLACE_FEATURE,
  QUEUE_REFUSAL_TEXTS,
  QUEUE_STALE_TEXT,
  RETRY_NOW,
  SESSION_REVERT,
  SESSION_UNREVERT,
  TASK_QUEUE_FEATURE,
  TASK_QUEUE_REFUSAL_TEXTS,
  TASK_QUEUE_STALE_TEXT,
  WORKFLOW_CONTROL,
  applyRuntimeEvent,
  automationList,
  heardFiring,
  listedAutomations,
  sawFailures,
  autopilotReceiptSchema,
  controlResultSchema,
  forkOffer,
  goalClearedSchema,
  goalSetSchema,
  clearedText,
  goalStateOf,
  showDecisionsOf,
  goalText,
  laterGoalState,
  queueOutcomeText,
  restoreOutcomeSchema,
  restoreText,
  sessionFeatureList,
  pendingRevertOf,
  type RevertAnchor,
  type RestoreStatus,
  taskQueueOutcomeText,
  type AutomationWatch,
  type ControlResult,
  type GoalState,
  type OwnerQueue,
  type OwnerQueueChange,
  type OwnerQueueItem,
  type QueueMutation,
  type RuntimeState,
  type TaskQueue,
  type TaskQueueChange,
  type TaskQueueChanged,
  type TaskQueueMutation,
} from "@/acp/controls"
import { EMPTY_DRAFT, draftFromBlocks, promptBlocks, type Draft } from "@/composer/draft"
import { editedEntry, MOVE_CHAIN_LIMIT, moved, placeOf, stepPlace, stillApplies, type QueueMove } from "@/composer/lanes"
import { asTray, guidanceIdOf, stepOf } from "@/composer/task-lanes"
import type { AppState } from "@/store"
import { explained, sessionFeatures } from "@/store/chat"

/** A queued prompt open in the composer, and the draft it set aside. */
export interface QueueEdit {
  id: number
  messageId: string | null
  stash: Draft
}

/** A move made in this tab that the owner has not answered yet. */
export interface PendingMove {
  /** Its own copy, whose identity names this move among the waiting ones. */
  move: QueueMove
  /** What it went out as while in flight, by ids, so a step that already
   * moved the entry is shown once over a listing that took it. */
  sent: QueueMove | null
}

/** Why the last change to the owner's queue did not apply. Each notice is
 * its own object, so the same text said twice is read twice. */
export interface QueueNotice {
  text: string
}

export function noticeOf(text: string | null): QueueNotice | null {
  return text === null ? null : { text }
}

/** What one shared session's native controls know of it. */
export interface SessionControls {
  pendingRevert: boolean
  /** The controls its last load listed, or null before one did. */
  features: string[] | null
  /** The run the page last saw, which a cancel names. */
  runId: number | null
  /** The owner's queue, for a session with `queue/lanes`. */
  queue: OwnerQueue | null
  queueNotice: QueueNotice | null
  /** Moves waiting for the owner, the first in flight, which the tray shows as made. */
  queueMoves: PendingMove[]
  queueEdit: QueueEdit | null
  /** Each task's waiting guidance by task id, for a session with `task/queue`. */
  taskQueues: Record<string, TaskQueue>
  /** Each task's moves waiting for the owner, as `queueMoves`. */
  taskMoves: Record<string, PendingMove[]>
  /** The guidance open for editing in its row. */
  taskEdit: TaskEdit | null
  /** Why the last change to a task's guidance did not apply. */
  taskNotice: TaskNotice | null
  /** The tasks the owner said stopped reading guidance, whose later listings
   * are answers that crossed that word on the way. */
  endedTasks: Record<string, true>
  runtime: RuntimeState
  automations: AutomationWatch
  /** The goal and autopilot as the owner last reported them, for a session with `goal/state`. */
  goalState: GoalState | null
  showDecisions: boolean
  /** What the owner warned of when it forked this session off another. */
  forkWarning: string | null
}

/** Guidance open for editing in its row: what it said then, and what the person typed since. */
export interface TaskEdit {
  taskId: string
  id: string
  original: string
  text: string
}

export interface TaskNotice extends QueueNotice {
  taskId: string
}

export const NO_CONTROLS: SessionControls = {
  pendingRevert: false,
  features: null,
  runId: null,
  queue: null,
  queueNotice: null,
  queueMoves: [],
  queueEdit: null,
  taskQueues: {},
  taskMoves: {},
  taskEdit: null,
  taskNotice: null,
  endedTasks: {},
  runtime: NO_RUNTIME,
  automations: NO_AUTOMATION_WATCH,
  goalState: null,
  showDecisions: true,
  forkWarning: null,
}

export type ControlsChange = Partial<SessionControls> | ((controls: SessionControls) => Partial<SessionControls>)

export type WorkflowRequest =
  | { action: "list" }
  | { action: "start"; name: string; args?: unknown; agentBudget?: number }
  | { action: "status"; runId?: string }
  | { action: "cancel"; runId: string }
  | { action: "resume"; runId: string; agentBudget?: number }
  | { action: "ack"; runId: string; revision: number }

export type AutomationRequest =
  | { action: "list" | "pause" | "resume" }
  | { action: "validate" | "disarm" | "inspect"; name: string }
  | { action: "arm"; name: string; args?: unknown }
  | { action: "history"; name?: string; limit?: number }

export type RestoreMode = "conversation" | "files" | "both"

export interface ControlsState {
  sessionControls: Record<string, SessionControls>
  /** The controller label of each prompt another controller sent, by
   * session and message id. */
  attributions: Record<string, Record<string, string>>
  patchControls: (sessionId: string, change: ControlsChange) => void
  /** Reads which controls a new, load, or fork response lists. */
  receiveSessionMeta: (sessionId: string, meta: unknown) => void
  receiveOwnerQueue: (sessionId: string, queue: OwnerQueue) => void
  receiveRuntime: (sessionId: string, event: unknown) => void
  /** Keeps the later of the held goal state and `state`. Null forgets it. */
  receiveGoalState: (sessionId: string, state: GoalState | null) => void
  attribute: (sessionId: string, messageId: string, label: string) => void
  /** Puts a fork's draft in the child's composer and keeps its warning. */
  receiveFork: (sessionId: string, meta: unknown) => void
  /** Sends `change` at the listed revision. False when the owner did not
   * apply it, which then shows why in one line. */
  changeOwnerQueue: (sessionId: string, change: OwnerQueueChange) => Promise<boolean>
  /** Shows `move` at once and sends it once the moves before it are answered,
   * at the revision listed then. A stale answer retries once when the move
   * still means the same against the new listing; otherwise it drops out and
   * says why, and the moves behind it still run. False when it did not apply,
   * or when `MOVE_CHAIN_LIMIT` moves already wait. */
  moveQueued: (sessionId: string, move: QueueMove) => Promise<boolean>
  /** Opens queued prompt `id` in the composer with its attachments, setting the draft aside. */
  editQueued: (sessionId: string, id: number) => Promise<void>
  /** Saves the composer over the queued prompt it holds. False while the prompt
   * no longer waits or the owner refused, which the tray then says. */
  saveQueueEdit: (sessionId: string) => Promise<boolean>
  cancelQueueEdit: (sessionId: string) => void
  /** Takes in the session's listing of task guidance: the newer of each, and
   * none for a task it leaves out. */
  receiveTaskQueues: (sessionId: string, tasks: readonly TaskQueue[]) => void
  /** Takes in one task's change: the newer listing, none once it ended, and
   * guidance it gave back to this page's message box. */
  receiveTaskQueue: (changed: TaskQueueChanged) => void
  /** Sends `change` to task `taskId`'s guidance at the listed revision, once
   * more when that was stale and its entry still waits. False when the owner
   * did not apply it, which the tray then says. */
  changeTaskQueue: (sessionId: string, taskId: string, change: TaskQueueChange) => Promise<boolean>
  /** Shows `move` at once and sends it as steps, after the task's moves
   * before it, as `moveQueued` does. */
  moveTaskGuidance: (sessionId: string, taskId: string, move: QueueMove) => Promise<boolean>
  editTaskGuidance: (sessionId: string, taskId: string, id: string) => void
  setTaskEditText: (sessionId: string, text: string) => void
  /** Saves the typed text over the guidance open for editing. Once that
   * guidance leaves the listing, read or with its task ended, the editor
   * closes and changed text goes back to the person. */
  saveTaskEdit: (sessionId: string) => Promise<boolean>
  cancelTaskEdit: (sessionId: string) => void
  workflowControl: (sessionId: string, request: WorkflowRequest) => Promise<ControlResult>
  /** Sends `request`; a listing it answers with also counts the armed automations. */
  automationControl: (sessionId: string, request: AutomationRequest) => Promise<ControlResult>
  /** The automations controls showed the failed firings heard so far. */
  sawAutomationFailures: (sessionId: string) => void
  setGoal: (sessionId: string, condition: string) => Promise<string>
  clearGoal: (sessionId: string) => Promise<string>
  engageAutopilot: (sessionId: string, goal?: string) => Promise<string>
  stopAutopilot: (sessionId: string) => Promise<void>
  revert: (sessionId: string, at: RevertAnchor, mode: RestoreMode) => Promise<RestoreStatus>
  unrevert: (sessionId: string) => Promise<string>
  liveSwitch: (sessionId: string, settings: { taskId?: string; model?: string; thinking?: string }) => Promise<void>
  retryNow: (sessionId: string, taskId?: string) => Promise<void>
}

export function controlsOf(state: Pick<ControlsState, "sessionControls">, sessionId: string): SessionControls {
  return state.sessionControls[sessionId] ?? NO_CONTROLS
}

const shownMoves = new WeakMap<PendingMove[], { queue: OwnerQueue; shown: OwnerQueue }>()

/** The queue as the tray draws it: the listing with every waiting move made
 * in order, by ids. A move in flight is made as it went out, which a listing
 * that already took it shows unchanged. */
export function shownQueue(controls: SessionControls): OwnerQueue | null {
  const { queue, queueMoves } = controls
  if (queue === null || queueMoves.length === 0) return queue
  const cached = shownMoves.get(queueMoves)
  if (cached?.queue === queue) return cached.shown
  const shown = queueMoves.reduce((order, { move, sent }) => moved(order, sent ?? move), queue)
  shownMoves.set(queueMoves, { queue, shown })
  return shown
}

export function movesFull(controls: SessionControls): boolean {
  return controls.queueMoves.length >= MOVE_CHAIN_LIMIT
}

const shownTaskMoves = new WeakMap<PendingMove[], { tray: OwnerQueue; shown: OwnerQueue }>()

/** Task `taskId`'s guidance as its tray draws it, every waiting move made,
 * as `shownQueue` draws the owner's. Null while the task holds none. */
export function shownTaskQueue(controls: SessionControls, taskId: string): OwnerQueue | null {
  const queue = controls.taskQueues[taskId]
  if (!queue) return null
  const tray = asTray(queue)
  const moves = controls.taskMoves[taskId]
  if (!moves?.length) return tray
  const cached = shownTaskMoves.get(moves)
  if (cached?.tray === tray) return cached.shown
  const shown = moves.reduce((order, { move, sent }) => moved(order, sent ?? move), tray)
  shownTaskMoves.set(moves, { tray, shown })
  return shown
}

export function taskMovesFull(controls: SessionControls, taskId: string): boolean {
  return (controls.taskMoves[taskId]?.length ?? 0) >= MOVE_CHAIN_LIMIT
}

/** How much guidance task `taskId` has waiting, or null for a session
 * without `task/queue`, whose count only its guide events tell. */
export function taskWaiting(state: Parameters<typeof sessionFeatures>[0], sessionId: string, taskId: string): number | null {
  if (!sessionFeatures(state, sessionId).includes(TASK_QUEUE_FEATURE)) return null
  return controlsOf(state, sessionId).taskQueues[taskId]?.items.length ?? 0
}

/** `controls` with only the tasks in `listed` keeping guidance, moves, or a
 * notice. An open editor stays for `keepEditedText` to settle. */
function onlyTasks(controls: SessionControls, listed: ReadonlySet<string>): Partial<SessionControls> {
  const kept = <T,>(byTask: Record<string, T>) => Object.fromEntries(Object.entries(byTask).filter(([taskId]) => listed.has(taskId)))
  return {
    taskQueues: kept(controls.taskQueues),
    taskMoves: kept(controls.taskMoves),
    ...(controls.taskNotice !== null && !listed.has(controls.taskNotice.taskId) && { taskNotice: null }),
  }
}

/** `controls` without task `taskId`'s guidance, moves, or notice. */
function withoutTask(controls: SessionControls, taskId: string): Partial<SessionControls> {
  const { [taskId]: _queue, ...taskQueues } = controls.taskQueues
  const { [taskId]: _moves, ...taskMoves } = controls.taskMoves
  return { taskQueues, taskMoves, ...(controls.taskNotice?.taskId === taskId && { taskNotice: null }) }
}

/** The listing `queue` makes of task `taskId`'s: the newer one, none once the
 * task holds no queue, and nothing for a task that ended. */
function withTask(controls: SessionControls, taskId: string, queue: TaskQueue | null): Partial<SessionControls> {
  if (controls.endedTasks[taskId]) return {}
  if (queue === null) return withoutTask(controls, taskId)
  return { taskQueues: { ...controls.taskQueues, [taskId]: newerOf(controls.taskQueues[taskId], queue) } }
}

function newerOf(current: TaskQueue | undefined, queue: TaskQueue): TaskQueue {
  return current !== undefined && current.revision > queue.revision ? current : queue
}

function taskNoticeOf(taskId: string, text: string | null): TaskNotice | null {
  return text === null ? null : { taskId, text }
}

/** What the owner is sent for `move` against `items`, or null for a step its lane's end stops. */
function changeOf(move: QueueMove, items: readonly OwnerQueueItem[], place: boolean): OwnerQueueChange | null {
  if (move.kind === "lane") return { kind: "admission", id: move.id, admission: move.admission }
  if (move.kind === "step" && !place) return stepPlace(items, move.id, move.up) === undefined ? null : { kind: "move", id: move.id, up: move.up }
  const resolved = placeOf(items, move)
  return resolved && { kind: "place", id: move.id, before: resolved.before }
}

/** The listing `queue` replaces `controls.queue` with: the newer one. */
function newer(controls: SessionControls, queue: OwnerQueue): Partial<SessionControls> {
  return controls.queue !== null && controls.queue.revision > queue.revision ? {} : { queue }
}

/** Whether the session's own list of controls leaves `feature` out, as an
 * owner without it does. A session that lists none withholds nothing. */
export function withheld(state: Pick<ControlsState, "sessionControls">, sessionId: string, feature: string): boolean {
  const own = controlsOf(state, sessionId).features
  return own !== null && !own.includes(feature)
}

export function createControlsSlice(): StateCreator<AppState, [], [], ControlsState> {
  return (set, get) => {
    function patch(sessionId: string, change: ControlsChange) {
      const current = controlsOf(get(), sessionId)
      const next = typeof change === "function" ? change(current) : change
      set({ sessionControls: { ...get().sessionControls, [sessionId]: { ...current, ...next } } })
    }

    function control(sessionId: string, method: string, params: Record<string, unknown>): Promise<unknown> {
      return explained(get().readyChannel(sessionId).control(sessionId, method, params))
    }

    async function sendChange(sessionId: string, revision: number, change: OwnerQueueChange): Promise<QueueMutation> {
      const answer = await explained(get().readyChannel(sessionId).changeOwnerQueue(sessionId, revision, change))
      get().receiveOwnerQueue(sessionId, answer.queue)
      return answer
    }

    /** The listing the owner holds now, once an answer said ours was stale. */
    const latest = (sessionId: string) => controlsOf(get(), sessionId).queue!

    /** Each queue's moves, chained so one goes out once the one before it is answered, until the chain drains. */
    const moveChains = new Map<string, Promise<void>>()

    function chained(key: string, work: () => Promise<boolean>): Promise<boolean> {
      const turn = (moveChains.get(key) ?? Promise.resolve()).then(work)
      const chain = turn.then(
        () => undefined,
        () => undefined
      )
      moveChains.set(key, chain)
      void chain.then(() => {
        if (moveChains.get(key) === chain) moveChains.delete(key)
      })
      return turn
    }

    /** Sends `move` against the listing current at its turn, and takes it off
     * the waiting moves in the same change that takes in the answer, so the
     * shown order never falls back between answers. */
    async function sendMove(sessionId: string, { move }: PendingMove): Promise<boolean> {
      if (!controlsOf(get(), sessionId).queueMoves.some((pending) => pending.move === move)) return false
      const marked = (controls: SessionControls, sent: QueueMove | null) =>
        controls.queueMoves.map((pending) => (pending.move === move ? { move, sent } : pending))
      const done = (change: (controls: SessionControls) => Partial<SessionControls>) =>
        patch(sessionId, (controls) => ({ ...change(controls), queueMoves: controls.queueMoves.filter((pending) => pending.move !== move) }))
      const gone = (items: readonly OwnerQueueItem[]) => !items.some((item) => item.id === move.id)
      const place = sessionFeatures(get(), sessionId).includes(QUEUE_PLACE_FEATURE)
      for (let retried = false; ; retried = true) {
        const listed = controlsOf(get(), sessionId).queue
        if (listed === null) {
          done(() => ({}))
          return false
        }
        const missed = gone(listed.items) ? QUEUE_REFUSAL_TEXTS.gone : stillApplies(listed.items, move) ? null : QUEUE_STALE_TEXT
        const change = missed === null ? changeOf(move, listed.items, place) : null
        if (change === null) {
          done((controls) => ({ queueNotice: noticeOf(missed) ?? controls.queueNotice }))
          return false
        }
        patch(sessionId, (controls) => ({ queueMoves: marked(controls, placeOf(listed.items, move) ?? move) }))
        let answer: QueueMutation
        try {
          answer = await explained(get().readyChannel(sessionId).changeOwnerQueue(sessionId, listed.revision, change))
        } catch (error) {
          // The moves behind it would fail the same way, so they go with it and only this one says why.
          patch(sessionId, { queueMoves: [] })
          throw error
        }
        const { outcome, queue } = answer
        if (outcome.status === "stale" && !retried && stillApplies(queue.items, move)) {
          patch(sessionId, (controls) => ({ ...newer(controls, queue), queueMoves: marked(controls, null) }))
          continue
        }
        const text = outcome.status === "stale" && gone(queue.items) ? QUEUE_REFUSAL_TEXTS.gone : queueOutcomeText(outcome)
        done((controls) => ({ ...newer(controls, queue), queueNotice: noticeOf(text) ?? controls.queueNotice }))
        return outcome.status === "applied"
      }
    }

    /** Closes the guidance editor once its guidance left the listing, read or
     * with its task ended, and gives back the text typed over it. */
    function keepEditedText(sessionId: string) {
      const { taskEdit, taskQueues } = controlsOf(get(), sessionId)
      if (taskEdit === null || taskQueues[taskEdit.taskId]?.items.some((item) => item.id === taskEdit.id)) return
      patch(sessionId, { taskEdit: null })
      if (taskEdit.text.trim() && taskEdit.text !== taskEdit.original)
        get().returnGuidance(sessionId, taskEdit.taskId, [{ id: taskEdit.id, text: taskEdit.text, edited: true }])
    }

    async function sendTaskChange(sessionId: string, taskId: string, revision: number, change: TaskQueueChange): Promise<TaskQueueMutation> {
      const answer = await explained(get().readyChannel(sessionId).changeTaskQueue(sessionId, taskId, revision, change))
      patch(sessionId, (controls) => withTask(controls, taskId, answer.queue))
      keepEditedText(sessionId)
      return answer
    }

    /** Sends `move` one step at a time, as the owner moves guidance, each at
     * the revision listed then. A step resolves into the place it asks for
     * against the listing at its turn, which the tray shows until the last
     * step lands. A stale answer retries a step once while the place still applies. */
    async function sendTaskMove(sessionId: string, taskId: string, { move }: PendingMove): Promise<boolean> {
      const movesOf = (controls: SessionControls) => controls.taskMoves[taskId] ?? []
      const setMoves = (controls: SessionControls, moves: PendingMove[]) => ({ taskMoves: { ...controls.taskMoves, [taskId]: moves } })
      if (!movesOf(controlsOf(get(), sessionId)).some((pending) => pending.move === move)) return false
      const done = (text: string | null) =>
        patch(sessionId, (controls) => ({
          ...setMoves(controls, movesOf(controls).filter((pending) => pending.move !== move)),
          taskNotice: taskNoticeOf(taskId, text) ?? controls.taskNotice,
        }))
      let place: Extract<QueueMove, { kind: "place" }> | null = null
      let applied = false
      const most = controlsOf(get(), sessionId).taskQueues[taskId]?.items.length ?? 0
      for (let retried = false, sends = 0; ; sends++) {
        const listed = controlsOf(get(), sessionId).taskQueues[taskId]
        const items = listed ? asTray(listed).items : []
        if (!listed || !items.some((item) => item.id === move.id)) {
          done(applied ? null : TASK_QUEUE_REFUSAL_TEXTS.gone)
          return applied
        }
        if (sends > most) {
          done(null)
          return applied
        }
        place ??= placeOf(items, move)
        if (place === null || !stillApplies(items, place)) {
          done(place === null ? null : TASK_QUEUE_STALE_TEXT)
          return applied
        }
        const up = stepOf(items, place)
        if (up === null) {
          done(null)
          return true
        }
        const sent = place
        patch(sessionId, (controls) => setMoves(controls, movesOf(controls).map((pending) => (pending.move === move ? { move, sent } : pending))))
        let answer: TaskQueueMutation
        try {
          answer = await sendTaskChange(sessionId, taskId, listed.revision, { kind: "move", id: guidanceIdOf(move.id)!, up })
        } catch (error) {
          patch(sessionId, (controls) => setMoves(controls, []))
          throw error
        }
        const { outcome } = answer
        if (outcome.status === "applied") {
          applied = true
          retried = false
        } else if (outcome.status === "stale" && !retried) retried = true
        else {
          done(taskQueueOutcomeText(outcome))
          return false
        }
      }
    }

    function finishEdit(sessionId: string, stash: Draft) {
      patch(sessionId, { queueEdit: null })
      get().setDraft(sessionId, stash)
    }

    return {
      sessionControls: {},
      attributions: {},
      patchControls: patch,
      receiveSessionMeta: (sessionId, meta) =>
        patch(sessionId, ({ goalState }) => ({
          features: sessionFeatureList(meta),
          showDecisions: showDecisionsOf(meta),
          pendingRevert: pendingRevertOf(meta),
          goalState: laterGoalState(goalState, goalStateOf(meta)),
        })),
      receiveGoalState: (sessionId, state) => patch(sessionId, ({ goalState }) => ({ goalState: laterGoalState(goalState, state) })),
      receiveOwnerQueue: (sessionId, queue) => patch(sessionId, (controls) => newer(controls, queue)),
      receiveRuntime: (sessionId, event) =>
        patch(sessionId, (controls) => ({ runtime: applyRuntimeEvent(controls.runtime, event), automations: heardFiring(controls.automations, event) })),
      attribute: (sessionId, messageId, label) => {
        const attributions = get().attributions
        if (attributions[sessionId]?.[messageId] === label) return
        set({ attributions: { ...attributions, [sessionId]: { ...attributions[sessionId], [messageId]: label } } })
      },
      receiveFork: (sessionId, meta) => {
        get().receiveSessionMeta(sessionId, meta)
        const offer = forkOffer(meta)
        if (offer === null) return
        if (offer.draft !== null) get().setDraft(sessionId, draftFromBlocks(offer.draft))
        patch(sessionId, { forkWarning: offer.warning })
      },
      changeOwnerQueue: async (sessionId, change) => {
        patch(sessionId, { queueNotice: null })
        for (let retried = false; ; retried = true) {
          const listed = controlsOf(get(), sessionId).queue
          if (listed === null) return false
          const { outcome, queue } = await sendChange(sessionId, listed.revision, change)
          const waits = !("id" in change) || queue.items.some((item) => item.id === change.id)
          if (outcome.status === "stale" && !retried && waits) continue
          const queueNotice = noticeOf(queueOutcomeText(outcome))
          patch(sessionId, { queueNotice })
          return queueNotice === null
        }
      },
      moveQueued: (sessionId, move) => {
        const controls = controlsOf(get(), sessionId)
        if (movesFull(controls)) return Promise.resolve(false)
        const pending: PendingMove = { move: { ...move }, sent: null }
        patch(sessionId, { queueMoves: [...controls.queueMoves, pending], ...(controls.queueMoves.length === 0 && { queueNotice: null }) })
        return chained(sessionId, () => sendMove(sessionId, pending))
      },
      editQueued: async (sessionId, id) => {
        const controls = controlsOf(get(), sessionId)
        const entry = controls.queue?.items.find((item) => item.id === id)
        if (!entry) return
        const prompt = sessionFeatures(get(), sessionId).includes(QUEUE_CONTENT_FEATURE)
          ? await explained(get().readyChannel(sessionId).queueEntry(sessionId, id))
          : [{ type: "text" as const, text: entry.summary }]
        if (prompt === null) {
          patch(sessionId, { queueNotice: noticeOf(QUEUE_REFUSAL_TEXTS.gone) })
          return
        }
        const stash = controlsOf(get(), sessionId).queueEdit?.stash ?? get().drafts[sessionId] ?? EMPTY_DRAFT
        patch(sessionId, { queueEdit: { id, messageId: entry.messageId, stash }, queueNotice: null })
        get().setDraft(sessionId, draftFromBlocks(prompt))
      },
      saveQueueEdit: async (sessionId) => {
        const edit = controlsOf(get(), sessionId).queueEdit
        if (edit === null) return false
        const prompt = promptBlocks(get().drafts[sessionId] ?? EMPTY_DRAFT)
        const replaceAttachments = sessionFeatures(get(), sessionId).includes(QUEUE_CONTENT_FEATURE)
        for (let retried = false; ; retried = true) {
          const listed = latest(sessionId)
          const entry = editedEntry(listed.items, edit)
          if (!entry) return false
          const { outcome } = await sendChange(sessionId, listed.revision, { kind: "edit", id: entry.id, prompt, ...(replaceAttachments && { replaceAttachments }) })
          if (outcome.status === "applied") {
            const current = controlsOf(get(), sessionId).queueEdit
            if (current?.id === edit.id) finishEdit(sessionId, current.stash)
            return true
          }
          if (outcome.status !== "stale" || retried) {
            patch(sessionId, { queueNotice: noticeOf(queueOutcomeText(outcome)) })
            return false
          }
        }
      },
      cancelQueueEdit: (sessionId) => {
        const edit = controlsOf(get(), sessionId).queueEdit
        if (edit !== null) finishEdit(sessionId, edit.stash)
      },
      receiveTaskQueues: (sessionId, tasks) => {
        patch(sessionId, (controls) => {
          const live = tasks.filter((queue) => !controls.endedTasks[queue.taskId])
          return {
            ...onlyTasks(controls, new Set(live.map((queue) => queue.taskId))),
            taskQueues: Object.fromEntries(live.map((queue) => [queue.taskId, newerOf(controls.taskQueues[queue.taskId], queue)])),
          }
        })
        keepEditedText(sessionId)
      },
      receiveTaskQueue: ({ sessionId, taskId, ended, withdrawn, ...listing }) => {
        patch(sessionId, (controls) =>
          ended
            ? { ...withoutTask(controls, taskId), endedTasks: { ...controls.endedTasks, [taskId]: true } }
            : withTask(controls, taskId, { taskId, ...listing })
        )
        get().returnGuidance(sessionId, taskId, (withdrawn ?? []).map(({ id, text }) => ({ id, text, edited: false })))
        keepEditedText(sessionId)
      },
      changeTaskQueue: async (sessionId, taskId, change) => {
        patch(sessionId, { taskNotice: null })
        for (let retried = false; ; retried = true) {
          const listed = controlsOf(get(), sessionId).taskQueues[taskId]
          if (!listed) return false
          const { outcome, queue } = await sendTaskChange(sessionId, taskId, listed.revision, change)
          if (controlsOf(get(), sessionId).endedTasks[taskId]) return false
          const waits = !("id" in change) || queue?.items.some((item) => item.id === change.id) === true
          if (outcome.status === "stale" && !retried && waits) continue
          const taskNotice = taskNoticeOf(taskId, outcome.status === "stale" && !waits ? TASK_QUEUE_REFUSAL_TEXTS.gone : taskQueueOutcomeText(outcome))
          patch(sessionId, { taskNotice })
          return taskNotice === null
        }
      },
      moveTaskGuidance: (sessionId, taskId, move) => {
        const controls = controlsOf(get(), sessionId)
        if (taskMovesFull(controls, taskId)) return Promise.resolve(false)
        const pending: PendingMove = { move: { ...move }, sent: null }
        const moves = controls.taskMoves[taskId] ?? []
        patch(sessionId, { taskMoves: { ...controls.taskMoves, [taskId]: [...moves, pending] }, ...(moves.length === 0 && { taskNotice: null }) })
        return chained(JSON.stringify([sessionId, taskId]), () => sendTaskMove(sessionId, taskId, pending))
      },
      editTaskGuidance: (sessionId, taskId, id) => {
        const original = controlsOf(get(), sessionId).taskQueues[taskId]?.items.find((item) => item.id === id)?.text
        if (original !== undefined) patch(sessionId, { taskEdit: { taskId, id, original, text: original }, taskNotice: null })
      },
      setTaskEditText: (sessionId, text) => patch(sessionId, ({ taskEdit }) => (taskEdit === null ? {} : { taskEdit: { ...taskEdit, text } })),
      saveTaskEdit: async (sessionId) => {
        const edit = controlsOf(get(), sessionId).taskEdit
        if (edit === null) return false
        const applied = await get().changeTaskQueue(sessionId, edit.taskId, { kind: "edit", id: edit.id, text: edit.text })
        if (applied) patch(sessionId, ({ taskEdit }) => (taskEdit?.taskId === edit.taskId && taskEdit.id === edit.id ? { taskEdit: null } : {}))
        return applied
      },
      cancelTaskEdit: (sessionId) => patch(sessionId, { taskEdit: null }),
      workflowControl: async (sessionId, request) =>
        controlResultSchema.parse(await control(sessionId, WORKFLOW_CONTROL, { request })),
      automationControl: async (sessionId, request) => {
        const result = controlResultSchema.parse(await control(sessionId, AUTOMATION_CONTROL, { request }))
        if (result.kind === AUTOMATIONS_LISTED) patch(sessionId, (controls) => ({ automations: listedAutomations(controls.automations, automationList(result)) }))
        return result
      },
      sawAutomationFailures: (sessionId) => patch(sessionId, (controls) => ({ automations: sawFailures(controls.automations) })),
      setGoal: async (sessionId, condition) =>
        goalText(goalSetSchema.parse(await control(sessionId, GOAL_CONTROL, { request: { action: "set", condition } }))),
      clearGoal: async (sessionId) => {
        const finished = controlsOf(get(), sessionId).goalState?.goal?.phase === "finished"
        return clearedText(goalClearedSchema.parse(await control(sessionId, GOAL_CONTROL, { request: { action: "clear" } })), finished)
      },
      engageAutopilot: async (sessionId, goal) => {
        const receipt = autopilotReceiptSchema.parse(
          await control(sessionId, AUTOPILOT_CONTROL, { request: { action: "engage", ...(goal ? { goal } : {}) } })
        )
        const engaged = receipt.engaged ? "Autopilot engaged." : "Autopilot did not engage."
        return receipt.goal === null ? engaged : `${engaged} ${goalText(receipt.goal)}`
      },
      stopAutopilot: async (sessionId) => {
        await control(sessionId, AUTOPILOT_CONTROL, { request: { action: "stop" } })
      },
      revert: async (sessionId, at, mode) =>
        restoreOutcomeSchema.parse(await control(sessionId, SESSION_REVERT, { at, mode })).status,
      unrevert: async (sessionId) =>
        restoreText(restoreOutcomeSchema.parse(await control(sessionId, SESSION_UNREVERT, {})).status),
      liveSwitch: async (sessionId, settings) => {
        await control(sessionId, LIVE_SWITCH, settings)
      },
      retryNow: async (sessionId, taskId) => {
        await control(sessionId, RETRY_NOW, taskId === undefined ? {} : { taskId })
      },
    }
  }
}
