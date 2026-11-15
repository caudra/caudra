import type { OwnerQueue, QueueDelivery, TaskQueue, TaskQueueItem } from "@/acp/controls"
import { ACTION_LABELS, runOf, stepPlace, type QueueMove, type TrayItem } from "@/composer/lanes"
import { REPLACE_CURRENT } from "@/orchestration/model"

export const FROM_AGENT_TEXT = "From the agent"
export const GUIDANCE_TRAY_LABEL = "Waiting guidance"
export const GUIDANCE_ROW_MENU_LABEL = "Waiting guidance actions"
export const GUIDANCE_RETURNED_TEXT = "Your guidance did not reach the subagent, so it is back in the message box."
export const GUIDANCE_CAME_BACK = "Unread guidance came back"
/** What sets apart guidance messages that go back in one message box. */
export const RETURNED_SEPARATOR = "\n\n"
/** How many guidance ids keep their row number. The least recently listed go first. */
const ROW_ID_LIMIT = 512
export const TASK_DELIVERY_TIPS: Record<QueueDelivery, string> = {
  separate: "Separate: the subagent reads each message on its own",
  batch: "Together: the subagent reads all waiting guidance at once, then this resets",
}

export const TASK_ACTIONS = ["edit", "up", "down", "replace", "delete"] as const
export type TaskAction = (typeof TASK_ACTIONS)[number]
export const TASK_ACTION_LABELS: Record<TaskAction, string> = { ...ACTION_LABELS, replace: REPLACE_CURRENT }

/** The number each guidance id goes by in the tray, whose rows the drag
 * code keys by number, and the id each number stands for. A number stays
 * with its id while listings keep naming it, so a drag follows its row. */
const rowNumbers = new Map<string, number>()
const guidanceIds = new Map<number, string>()
let nextRow = 0

export function rowIdOf(id: string): number {
  const row = rowNumbers.get(id) ?? nextRow++
  rowNumbers.delete(id)
  rowNumbers.set(id, row)
  guidanceIds.set(row, id)
  if (rowNumbers.size > ROW_ID_LIMIT) {
    const [oldest, oldestRow] = rowNumbers.entries().next().value!
    rowNumbers.delete(oldest)
    guidanceIds.delete(oldestRow)
  }
  return row
}

export function guidanceIdOf(row: number): string | undefined {
  return guidanceIds.get(row)
}

/** Guidance that went back to the person: the task's unread copy, or text
 * they typed over it (`edited`), which the task's copy never replaces. */
export interface ReturnedGuidance {
  id: string
  text: string
  edited: boolean
}

/** `held` with `back` in it, one entry per guidance id. */
export function withReturned(held: readonly ReturnedGuidance[], back: readonly ReturnedGuidance[]): ReturnedGuidance[] {
  return back.reduce<ReturnedGuidance[]>((entries, entry) => {
    const at = entries.findIndex((one) => one.id === entry.id)
    if (at < 0) return [...entries, entry]
    return entries[at].edited && !entry.edited ? entries : entries.with(at, entry)
  }, [...held])
}

function asTrayItem(item: TaskQueueItem): TrayItem {
  return {
    id: rowIdOf(item.id),
    messageId: null,
    lane: item.lane === "replacing" ? "interrupt" : "steer",
    controller: null,
    summary: item.text,
    editing: item.editing,
    fromAgent: item.fromAgent,
  }
}

export type TaskTray = Omit<OwnerQueue, "items"> & { items: TrayItem[] }

const trays = new WeakMap<TaskQueue, TaskTray>()

/** A task's guidance as the tray lays it out: waiting guidance in Guide, the
 * one replacing the task's turn in Replacing. The same listing gives the same tray. */
export function asTray(queue: TaskQueue): TaskTray {
  const cached = trays.get(queue)
  if (cached) return cached
  const tray = { revision: queue.revision, delivery: queue.delivery, items: queue.items.map(asTrayItem) }
  trays.set(queue, tray)
  return tray
}

/** The menu of `item`: none for the agent's guidance or one open in an editor;
 * edit and replace only while it waits in Guide. */
export function taskActions(items: readonly TrayItem[], item: TrayItem): TaskAction[] {
  if (item.editing || item.fromAgent) return []
  const guide = item.lane === "steer"
  return TASK_ACTIONS.filter((action) => {
    switch (action) {
      case "edit":
      case "replace":
        return guide
      case "up":
      case "down":
        return stepPlace(items, item.id, action === "up") !== undefined
      case "delete":
        return true
    }
  })
}

/** Whether the Together switch shows: while some guidance waits in Guide. */
export function offersTaskTogether(items: readonly TrayItem[]): boolean {
  return items.some((item) => item.lane === "steer")
}

/** The step `place` still takes, as the owner moves guidance one place at a
 * time: true up, false down, or null once the entry stands where the place
 * puts it or no longer can move there. */
export function stepOf(items: readonly TrayItem[], place: Extract<QueueMove, { kind: "place" }>): boolean | null {
  const run = runOf(items, place.id)
  const at = run.findIndex((item) => item.id === place.id)
  const before = place.before === null ? run.length : run.findIndex((item) => item.id === place.before)
  if (at < 0 || before < 0) return null
  const to = before > at ? before - 1 : before
  return to === at ? null : to < at
}
