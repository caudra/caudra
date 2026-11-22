import { relativeTime } from "#web/workbench/source-control/graph/format"

const SECOND_MS = 1000
const MINUTE_S = 60
export const AUTOMATION_STATES = { armed: "Armed", off: "Off" } as const
export const CANCEL_RUN = "Cancel run"
export const CONTROLS_DETAIL = "Display and live controls for this session."
export const GOAL_ACTIONS = "Goal actions"
export const CLEAR_GOAL_TITLE = "Clear the goal?"
export const CLEAR_GOAL_DETAIL = "The session stops working toward it."
export const NO_WORKFLOWS = "No workflows to start."
export const NO_AUTOMATIONS = "No automations."

/** When the goal was set, to the minute: "Set just now", "Set 5 minutes ago", "Set yesterday". */
export function setAtText(setAtMs: number, now: number): string {
  return now - setAtMs < MINUTE_S * SECOND_MS ? "Set just now" : `Set ${relativeTime(setAtMs / SECOND_MS, now)}`
}
