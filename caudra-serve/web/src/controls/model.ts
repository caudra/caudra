import { awaitsAck, type WorkflowRun } from "@/acp/controls"
import { relativeTime } from "#web/workbench/source-control/graph/format"
import type { RestoreMode } from "@/store/controls"

export const RESTORE_MODES: Record<RestoreMode, string> = {
  conversation: "Conversation only",
  files: "Files only",
  both: "Conversation and files",
}

export const UNDO_REVERT_LABEL = "Undo the last revert"
const SECOND_MS = 1000
const MINUTE_S = 60

const ENDED = new Set(["interrupted", "completed", "cancelled", "failed"])
const RESUMABLE = new Set(["paused", "failed", "cancelled"])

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

/** When the goal was set, to the minute: "Set just now", "Set 5 minutes ago", "Set yesterday". */
export function setAtText(setAtMs: number, now: number): string {
  return now - setAtMs < MINUTE_S * SECOND_MS ? "Set just now" : `Set ${relativeTime(setAtMs / SECOND_MS, now)}`
}
