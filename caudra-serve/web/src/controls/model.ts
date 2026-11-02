import type { SessionConfigOption } from "@agentclientprotocol/sdk"

import {
  AUTOMATION_FEATURE,
  AUTOPILOT_FEATURE,
  GOAL_FEATURE,
  LIVE_SWITCH_FEATURE,
  RETRY_NOW_FEATURE,
  UNREVERT_FEATURE,
  WORKFLOW_FEATURE,
  awaitsAck,
  type WorkflowRun,
} from "@/acp/controls"
import type { RestoreMode } from "@/store/controls"

/** The controls the session panel offers, each shown only where the session lists it. */
export const PANEL_FEATURES = [
  GOAL_FEATURE,
  AUTOPILOT_FEATURE,
  WORKFLOW_FEATURE,
  AUTOMATION_FEATURE,
  LIVE_SWITCH_FEATURE,
  RETRY_NOW_FEATURE,
  UNREVERT_FEATURE,
]

export const RESTORE_MODES: Record<RestoreMode, string> = {
  conversation: "Conversation only",
  files: "Files only",
  both: "Conversation and files",
}

export const CONTROL_FAILED = "The session could not do that."

const ENDED = new Set(["interrupted", "completed", "cancelled", "failed"])
const RESUMABLE = new Set(["paused", "failed", "cancelled"])

export function offersControls(features: string[]): boolean {
  return PANEL_FEATURES.some((feature) => features.includes(feature))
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

/** The values of the session's select option `id`, flattened out of their groups. */
export function optionChoices(options: SessionConfigOption[], id: string): { value: string; name: string }[] {
  const option = options.find((entry) => entry.id === id)
  if (option?.type !== "select") return []
  return option.options.flatMap((entry) =>
    "group" in entry ? entry.options.map(({ value, name }) => ({ value, name })) : [{ value: entry.value, name: entry.name }]
  )
}

export function failure(error: unknown): string {
  return error instanceof Error && error.message ? error.message : CONTROL_FAILED
}
