import type { SessionConfigOption } from "@agentclientprotocol/sdk"

import { awaitsAck, type WorkflowRun } from "@/acp/controls"
import { MODE_OPTION } from "@/acp/wire"
import type { RestoreMode } from "@/store/controls"

export const RESTORE_MODES: Record<RestoreMode, string> = {
  conversation: "Conversation only",
  files: "Files only",
  both: "Conversation and files",
}

export const CONTROL_FAILED = "The session could not do that."
export const UNDO_REVERT_LABEL = "Undo the last revert"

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

export function failure(error: unknown): string {
  return error instanceof Error && error.message ? error.message : CONTROL_FAILED
}
