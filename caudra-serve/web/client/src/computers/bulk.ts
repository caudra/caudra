import type { Computer, ComputerRefusal } from "@/computers/api"
import { kindOf } from "@/computers/templates"
import { canStart, isUp } from "@/computers/text"
import type { NodeId } from "@/lib/node"

export type PowerAction = "start" | "stop" | "remove"

/** What a start or stop came to on one computer. */
export interface PowerOutcome {
  name: string
  outcome: "done" | "skipped" | "failed"
  reason: string | null
}

export const SELECTED_COMPUTERS = "Selected computers"
export const CLEAR_SELECTION = "Clear"
export const SELECT_ALL = "Select all"
export const ALREADY_RUNNING = "Already running"
export const ALREADY_STOPPED = "Already stopped"
export const DISCARD_INSTEAD = "Disposable computers are discarded, not stopped."
export const NOT_READY = "Not created yet"
const DONE_LABELS: Record<PowerAction, string> = { start: "Started", stop: "Stopped", remove: "Removed" }
const OUTCOME_ORDER: PowerOutcome["outcome"][] = ["done", "failed", "skipped"]

export function selectedLabel(count: number): string {
  return `${count} selected`
}

export function selectComputer(name: string): string {
  return `Select ${name}`
}

export const SELECTED_PROFILES = "Selected profiles"

export function selectProfile(name: string): string {
  return `Select profile ${name}`
}

export function selectAllComputers(machine: string | null): string {
  return machine === null ? "Select all computers" : `Select all computers on ${machine}`
}

export function selectAllTemplates(machine: string): string {
  return `Select all templates on ${machine}`
}

export function removeManyTitle(count: number): string {
  return count === 1 ? "Remove 1 computer?" : `Remove ${count} computers?`
}

export const REMOVE_MANY_DETAIL = "Caudra stops any that run, then deletes their disks and everything on them. This cannot be undone."

export function stopTitle(count: number): string {
  return count === 1 ? "Stop 1 computer?" : `Stop ${count} computers?`
}

/** What stopping computers resets when some are linked to a template, named in `linked`. */
export function stopDetail(linked: readonly string[]): string {
  return `Programs running in them end. Stopping ${linked.join(", ")} removes installed software and files outside /home, as they are linked to a template. Files in /home stay.`
}

/** Why `action` leaves `computer` as it is, null when it acts on it. */
export function powerSkip(computer: Pick<Computer, "state" | "lifecycle">, action: PowerAction): string | null {
  if (computer.state === "creating") return NOT_READY
  if (action === "remove") return null
  if (action === "start") return canStart(computer) ? null : ALREADY_RUNNING
  if (kindOf(computer) === "disposable") return DISCARD_INSTEAD
  return isUp(computer) ? null : ALREADY_STOPPED
}

/** What a start or stop that `refusal` answered, null for none, came to on computer `name`. */
export function powerOutcome(name: string, refusal: ComputerRefusal | null): PowerOutcome {
  return refusal === null ? { name, outcome: "done", reason: null } : { name, outcome: "failed", reason: refusal.error }
}

/** One item of a selection that spans machines: its machine and its ID there. */
export function itemKey(node: NodeId, id: string | number): string {
  return `${node}/${id}`
}

/** How an item came out, with `done` naming what the action did, such as "Started". */
export function bulkLabel(done: string, outcome: PowerOutcome["outcome"]): string {
  if (outcome === "done") return done
  return outcome === "failed" ? "Failed" : "Skipped"
}

/** How many items came out each way, such as "2 started, 1 failed". */
export function bulkSummary(done: string, outcomes: readonly Pick<PowerOutcome, "outcome">[]): string {
  return OUTCOME_ORDER.flatMap((outcome) => {
    const count = outcomes.filter((item) => item.outcome === outcome).length
    return count === 0 ? [] : [`${count} ${bulkLabel(done, outcome).toLowerCase()}`]
  }).join(", ")
}

export function outcomeLabel(action: PowerAction, outcome: PowerOutcome["outcome"]): string {
  return bulkLabel(DONE_LABELS[action], outcome)
}

export function powerSummary(action: PowerAction, outcomes: readonly PowerOutcome[]): string {
  return bulkSummary(DONE_LABELS[action], outcomes)
}
