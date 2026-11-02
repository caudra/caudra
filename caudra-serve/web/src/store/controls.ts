import type { StateCreator } from "zustand/vanilla"

import {
  AUTOMATION_CONTROL,
  AUTOPILOT_CONTROL,
  GOAL_CONTROL,
  LIVE_SWITCH,
  NO_RUNTIME,
  RETRY_NOW,
  SESSION_REVERT,
  SESSION_UNREVERT,
  WORKFLOW_CONTROL,
  applyRuntimeEvent,
  autopilotReceiptSchema,
  cancelText,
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
  type RuntimeState,
} from "@/acp/controls"
import { draftFromBlocks } from "@/composer/draft"
import type { AppState } from "@/store"
import { explained } from "@/store/chat"

/** What one shared session's native controls know of it. */
export interface SessionControls {
  /** The controls its last load listed, or null before one did. */
  features: string[] | null
  /** The run the page last saw, which a cancel names. */
  runId: number | null
  /** The owner's queue, for a session with `queue/lanes`. */
  queue: OwnerQueue | null
  /** Why the last change to the owner's queue did not apply. */
  queueNotice: string | null
  runtime: RuntimeState
  /** What the owner warned of when it forked this session off another. */
  forkWarning: string | null
}

export const NO_CONTROLS: SessionControls = {
  features: null,
  runId: null,
  queue: null,
  queueNotice: null,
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
  /** Stops the run the page last saw, and says why nothing stopped when
   * that run had already ended. */
  cancelRun: (sessionId: string) => Promise<string | null>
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

    return {
      sessionControls: {},
      attributions: {},
      patchControls: patch,
      receiveSessionMeta: (sessionId, meta) =>
        patch(sessionId, { features: sessionFeatureList(meta) }),
      receiveOwnerQueue: (sessionId, queue) =>
        patch(sessionId, (controls) =>
          controls.queue !== null && controls.queue.revision > queue.revision ? {} : { queue }
        ),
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
        const listed = controlsOf(get(), sessionId).queue
        if (listed === null) return false
        const { outcome, queue } = await explained(
          get().readyChannel(sessionId).changeOwnerQueue(sessionId, listed.revision, change)
        )
        get().receiveOwnerQueue(sessionId, queue)
        const queueNotice = queueOutcomeText(outcome)
        patch(sessionId, { queueNotice })
        return queueNotice === null
      },
      cancelRun: async (sessionId) => {
        const { runId } = controlsOf(get(), sessionId)
        const outcome = await explained(get().readyChannel(sessionId).cancelRun(sessionId, runId))
        return outcome === null ? null : cancelText(outcome)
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
