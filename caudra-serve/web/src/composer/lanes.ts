import type { Admission, OwnerQueueItem, QueueDelivery, QueueLane } from "@/acp/controls"

export const LANE_NAMES: Record<QueueLane, string> = {
  submitted: "Sent",
  queue: "Up next",
  steer: "Guide",
  interrupt: "Replacing",
  held: "Held until sent",
  compact: "Compact",
}

export const ADMISSION_ACTIONS: Record<Admission, string> = {
  queue: "Move to Up next",
  steer: "Move to Guide",
  interrupt: "Replace current run",
}

export const DELIVERY_NAMES: Record<QueueDelivery, string> = {
  separate: "Separate",
  batch: "Together",
}

export const DELIVERY_TIPS: Record<QueueDelivery, string> = {
  separate: "Separate: each waiting prompt runs in its own turn",
  batch: "Together: compatible waiting prompts share one model turn, then this resets",
}

export const EDITING_TEXT = "Being edited in the TUI"

/** What a queued entry offers, as the TUI's queue actions do for its lane. */
export interface LaneActions {
  edit: boolean
  move: boolean
  remove: boolean
  admissions: Admission[]
}

const NO_ACTIONS: LaneActions = { edit: false, move: false, remove: false, admissions: [] }
const LANE_ACTIONS: Record<QueueLane, LaneActions> = {
  submitted: NO_ACTIONS,
  queue: { edit: true, move: true, remove: true, admissions: ["steer", "interrupt"] },
  steer: { edit: true, move: true, remove: true, admissions: ["queue", "interrupt"] },
  interrupt: { ...NO_ACTIONS, remove: true },
  held: { edit: true, move: true, remove: true, admissions: [] },
  compact: { ...NO_ACTIONS, remove: true },
}

/** An entry open in the TUI's editor offers nothing until it closes there. */
export function laneActions(item: OwnerQueueItem): LaneActions {
  return item.editing ? NO_ACTIONS : LANE_ACTIONS[item.lane]
}

export function otherDelivery(delivery: QueueDelivery): QueueDelivery {
  return delivery === "separate" ? "batch" : "separate"
}
