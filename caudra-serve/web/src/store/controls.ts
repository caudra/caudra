import type { StateCreator } from "zustand/vanilla"

import {
  AUTOMATION_CONTROL,
  AUTOPILOT_CONTROL,
  GOAL_CONTROL,
  LIVE_SWITCH,
  NO_RUNTIME,
  QUEUE_CONTENT_FEATURE,
  QUEUE_PLACE_FEATURE,
  QUEUE_REFUSAL_TEXTS,
  QUEUE_STALE_TEXT,
  RETRY_NOW,
  SESSION_REVERT,
  SESSION_UNREVERT,
  WORKFLOW_CONTROL,
  applyRuntimeEvent,
  autopilotReceiptSchema,
  controlResultSchema,
  forkOffer,
  goalClearedSchema,
  goalSetSchema,
  goalText,
  queueOutcomeText,
  restoreOutcomeSchema,
  restoreText,
  sessionFeatureList,
  type ControlResult,
  type OwnerQueue,
  type OwnerQueueChange,
  type OwnerQueueItem,
  type QueueMutation,
  type RuntimeState,
} from "@/acp/controls"
import { EMPTY_DRAFT, draftFromBlocks, promptBlocks, type Draft } from "@/composer/draft"
import { editedEntry, MOVE_CHAIN_LIMIT, moved, placeOf, stepPlace, stillApplies, type QueueMove } from "@/composer/lanes"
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
  runtime: RuntimeState
  /** What the owner warned of when it forked this session off another. */
  forkWarning: string | null
}

export const NO_CONTROLS: SessionControls = {
  features: null,
  runId: null,
  queue: null,
  queueNotice: null,
  queueMoves: [],
  queueEdit: null,
  runtime: NO_RUNTIME,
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
  workflowControl: (sessionId: string, request: WorkflowRequest) => Promise<ControlResult>
  automationControl: (sessionId: string, request: AutomationRequest) => Promise<ControlResult>
  setGoal: (sessionId: string, condition: string) => Promise<string>
  clearGoal: (sessionId: string) => Promise<string>
  engageAutopilot: (sessionId: string, goal?: string) => Promise<string>
  stopAutopilot: (sessionId: string) => Promise<void>
  revert: (sessionId: string, itemId: string, mode: RestoreMode) => Promise<string>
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

    /** Each session's moves, chained so one goes out once the one before it is answered, until the chain drains. */
    const moveChains = new Map<string, Promise<void>>()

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

    function finishEdit(sessionId: string, stash: Draft) {
      patch(sessionId, { queueEdit: null })
      get().setDraft(sessionId, stash)
    }

    return {
      sessionControls: {},
      attributions: {},
      patchControls: patch,
      receiveSessionMeta: (sessionId, meta) =>
        patch(sessionId, { features: sessionFeatureList(meta) }),
      receiveOwnerQueue: (sessionId, queue) => patch(sessionId, (controls) => newer(controls, queue)),
      receiveRuntime: (sessionId, event) =>
        patch(sessionId, (controls) => ({ runtime: applyRuntimeEvent(controls.runtime, event) })),
      attribute: (sessionId, messageId, label) => {
        const attributions = get().attributions
        if (attributions[sessionId]?.[messageId] === label) return
        set({ attributions: { ...attributions, [sessionId]: { ...attributions[sessionId], [messageId]: label } } })
      },
      receiveFork: (sessionId, meta) => {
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
        const turn = (moveChains.get(sessionId) ?? Promise.resolve()).then(() => sendMove(sessionId, pending))
        const chain = turn.then(
          () => undefined,
          () => undefined
        )
        moveChains.set(sessionId, chain)
        void chain.then(() => {
          if (moveChains.get(sessionId) === chain) moveChains.delete(sessionId)
        })
        return turn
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
            finishEdit(sessionId, edit.stash)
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
      workflowControl: async (sessionId, request) =>
        controlResultSchema.parse(await control(sessionId, WORKFLOW_CONTROL, { request })),
      automationControl: async (sessionId, request) =>
        controlResultSchema.parse(await control(sessionId, AUTOMATION_CONTROL, { request })),
      setGoal: async (sessionId, condition) =>
        goalText(goalSetSchema.parse(await control(sessionId, GOAL_CONTROL, { request: { action: "set", condition } }))),
      clearGoal: async (sessionId) => {
        const { cleared } = goalClearedSchema.parse(await control(sessionId, GOAL_CONTROL, { request: { action: "clear" } }))
        return cleared === null ? "There was no goal to clear." : "Goal cleared."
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
      revert: async (sessionId, itemId, mode) =>
        restoreText(restoreOutcomeSchema.parse(await control(sessionId, SESSION_REVERT, { itemId, mode })).status),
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
