import type { SessionConfigOption } from "@agentclientprotocol/sdk"

import { awaitsAck, type ActiveGoal, type GoalState, type GoalVerdict, type RuntimeState, type WorkflowEntry, type WorkflowRun } from "@/acp/controls"
import { EFFORT_OPTION, MODE_OPTION, MODEL_OPTION, PERMISSIONS_OPTION } from "@/acp/wire"
import type { ModelCatalog } from "@/composer/catalog"
import type { RestoreMode } from "@/store/controls"

export type SelectOption = Extract<SessionConfigOption, { type: "select" }>

export const CONTROL_FAILED = "The session could not do that."
export const SETTINGS_NOTE = "Changes apply to the next prompt."
export const SWITCHED_TEXT = "Switched. The next request uses it."
export const SWITCH_NOW = "Switch now"
export const RETRY_NOW_LABEL = "Retry now"
export const RETRYING_NOW_TEXT = "Retrying now."
const MS_PER_SECOND = 1000
export const CHOOSE_MODEL = "Choose a model"
export const SEARCH_MODELS = "Search models"
export const NO_MATCHING_MODELS = "No matching models."
const PICKER_ORDER = [MODEL_OPTION, EFFORT_OPTION, MODE_OPTION, PERMISSIONS_OPTION]
const ENDED = new Set(["interrupted", "completed", "cancelled", "failed"])
const RESUMABLE = new Set(["paused", "failed", "cancelled"])

export const RESTORE_MODES: Record<RestoreMode, string> = {
  conversation: "Conversation only",
  files: "Files only",
  both: "Conversation and files",
}

export const UNDO_REVERT_LABEL = "Undo the last revert"
export const SESSION_CONTROLS = "Controls"
export const WORKFLOWS_LABEL = "Workflows"
export const AUTOMATIONS_LABEL = "Automations"
export const RUN_ACTION_LABELS = { cancel: "Cancel", resume: "Resume", ack: "Acknowledge" } as const
export const ARM_LABEL = "Arm"
export const DISARM_LABEL = "Disarm"
export const PAUSE_ALL_LABEL = "Pause all"
export const RESUME_ALL_LABEL = "Resume all"
export const AUTOMATIONS_PAUSED_TEXT = "Automations paused."
export const AUTOMATIONS_RESUMED_TEXT = "Automations resumed."
export const WORKFLOW_STARTED_TEXT = "Workflow started."
const NOT_TRUSTED = " (not trusted)"

export function retryWaitText(retry: NonNullable<RuntimeState["retry"]>): string {
  return `Attempt ${retry.attempt} failed: ${retry.message}. Trying again in ${Math.ceil(retry.delayMs / MS_PER_SECOND)}s.`
}

/** A workflow in the catalog, marked where its project has not trusted it. */
export function workflowEntryLabel(entry: WorkflowEntry): string {
  return entry.trusted ? entry.name : `${entry.name}${NOT_TRUSTED}`
}

/** The session's select options a person picks from, in the pickers' order. */
export function pickerOptions(options: SessionConfigOption[]): SelectOption[] {
  return PICKER_ORDER.flatMap((id) => options.filter((option): option is SelectOption => option.id === id && option.type === "select"))
}

/** The name of the option's current choice, looked up through its groups, or the raw value where none lists it. */
export function choiceName(option: SelectOption): string {
  for (const entry of option.options) {
    const found = "group" in entry ? entry.options.find((choice) => choice.value === option.currentValue) : entry.value === option.currentValue ? entry : undefined
    if (found) return found.name
  }
  return option.currentValue
}

export const modelDetail = (model: ModelCatalog["models"][number]) => `${model.provider} · ${model.contextWindow.toLocaleString()} context`

/** The values of the session's select option `id`, flattened out of their groups. */
export function optionChoices(options: SessionConfigOption[], id: string): { value: string; name: string }[] {
  const option = options.find((entry) => entry.id === id)
  if (option?.type !== "select") return []
  return option.options.flatMap((entry) =>
    "group" in entry ? entry.options.map(({ value, name }) => ({ value, name })) : [{ value: entry.value, name: entry.name }]
  )
}

/** The value of the session's selected mode, or null where it lists no mode. */
export function selectedMode(options: SessionConfigOption[]): string | null {
  const option = options.find((entry) => entry.id === MODE_OPTION)
  return option?.type === "select" ? option.currentValue : null
}

/** The selected mode's name and the name of the mode still in force while a
 * switch to it waits for the session's work, or null once the selected mode
 * is in force. */
export function pendingMode(options: SessionConfigOption[], inForce: string | null): { selected: string; inForce: string } | null {
  const selected = selectedMode(options)
  if (inForce === null || selected === null || selected === inForce) return null
  const choices = optionChoices(options, MODE_OPTION)
  const name = (value: string) => choices.find((choice) => choice.value === value)?.name ?? value
  return { selected: name(selected), inForce: name(inForce) }
}

export const pendingModeText = ({ selected, inForce }: { selected: string; inForce: string }) =>
  `${selected} selected, ${inForce} in force until the work ends`

export const GOAL_STATUS = {
  running: "Working",
  idle: "Idle",
  checking: "Checking",
  waitingForTurn: "Waiting for the current turn to end",
  waitingForBackground: "Waiting for background work",
  waitingToCheck: "Waiting to check again",
  stalled: "Stalled",
  finished: "Finished",
  unknown: "Active",
} as const
export const GOAL_LABEL = "Goal"
export const IDLE_HINT = "Work on it starts again with your next message."
export const SET_BY_AUTOPILOT = "Set by autopilot"
export const AUTOPILOT_ON = "Autopilot is on"
export const AUTOPILOT_LABEL = "Autopilot"
export const AUTOPILOT_STATES = { on: "On", off: "Off" } as const
export const AUTOPILOT_HINT = "Answers prompts, questions, and plans for you, so the session keeps working on its own."
export const AUTOPILOT_SETS_GOAL = " Turning it on also sets the goal you typed."
export const AUTOPILOT_STOPPED_TEXT = "Autopilot stopped."
export const ENGAGE_AUTOPILOT = "Engage autopilot"
export const STOP_AUTOPILOT = "Stop autopilot"
export const GOAL_CONDITION_LABEL = "Goal condition"
export const GOAL_PLACEHOLDER = "What counts as done"
export const SET_GOAL_LABEL = "Set goal"
export const CLEAR_GOAL_LABEL = "Clear goal"
export const REPLACE_GOAL_LABEL = "Replace"
export const REPLACE_GOAL_SUBMIT = "Replace goal"
export const NEW_GOAL_LABEL = "New goal"
export const DISMISS_GOAL_LABEL = "Dismiss"
export const CANCEL_LABEL = "Cancel"
export const VERDICTS: Record<GoalVerdict, string> = { not_met: "Not met yet", met: "Met", impossible: "Impossible" }

/** What the goal is doing, in a word or a short phrase. A finished goal says how its last check judged it. */
export function goalStatus(goal: ActiveGoal): string {
  switch (goal.phase) {
    case "waiting":
      if (goal.kickoffPending) return GOAL_STATUS.waitingForTurn
      return goal.evaluations === 0 ? GOAL_STATUS.waitingForBackground : GOAL_STATUS.waitingToCheck
    case "finished":
      return goal.lastVerdict === null || goal.lastVerdict === "not_met" ? GOAL_STATUS.finished : VERDICTS[goal.lastVerdict]
    case null:
      return GOAL_STATUS.unknown
    default:
      return GOAL_STATUS[goal.phase]
  }
}

export function checksText(evaluations: number): string {
  if (evaluations === 0) return "Not checked yet"
  return evaluations === 1 ? "Checked once" : `Checked ${evaluations} times`
}

/** Why the last check judged as it did, after its verdict while the goal still runs. */
export function lastCheckText(goal: ActiveGoal): string | null {
  if (goal.lastReason === null) return null
  return goal.phase === "finished" || goal.lastVerdict === null ? goal.lastReason : `${VERDICTS[goal.lastVerdict]}. ${goal.lastReason}`
}

/** The goal still being worked toward, which a finished one is not. */
export function pursuedGoal({ goal }: GoalState): ActiveGoal | null {
  return goal?.phase === "finished" ? null : goal
}

/** The pursued goal and autopilot in one line, or null while neither is active. */
export function goalSummary(state: GoalState): string | null {
  const goal = pursuedGoal(state)
  const parts = [goal && `Goal: ${goal.condition}`, goal && goalStatus(goal), state.autopilot.engaged && AUTOPILOT_ON].filter((part) => typeof part === "string")
  return parts.length === 0 ? null : parts.join(". ")
}

export function failure(error: unknown): string {
  return error instanceof Error && error.message ? error.message : CONTROL_FAILED
}

/** What a workflow run takes: a cancel while it has not ended, a resume
 * where its journal can replay, and an ack once it settled unannounced. */
export function runActions(run: WorkflowRun): { cancel: boolean; resume: boolean; ack: boolean } {
  return { cancel: !ENDED.has(run.status), resume: RESUMABLE.has(run.status), ack: awaitsAck(run) }
}

/** The runs a listing named, each replaced by a later snapshot the runtime
 * sent, plus the runs only the runtime has named. */
export function mergedRuns(listed: WorkflowRun[], live: Record<string, WorkflowRun>): WorkflowRun[] {
  const runs = new Map(listed.map((run) => [run.run_id, run]))
  for (const run of Object.values(live)) {
    const earlier = runs.get(run.run_id)
    if (earlier === undefined || earlier.revision <= run.revision) runs.set(run.run_id, run)
  }
  return [...runs.values()]
}
