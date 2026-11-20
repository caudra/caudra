import type { Admission, OwnerQueue, OwnerQueueItem, QueueAttachments, QueueDelivery, QueueLane } from "@/acp/controls"
import { controllerLabel, QUEUE_CONTENT_FEATURE, QUEUE_PLACE_FEATURE, QUEUE_REPLACE_FEATURE, QUEUE_SEND_FEATURE } from "@/acp/controls"

/** The tray's sections, in the order turns claim their entries. */
export const SECTIONS = ["replacing", "guide", "next", "held"] as const
export type Section = (typeof SECTIONS)[number]

export const SECTION_NAMES: Record<Section, string> = {
  replacing: "Replacing",
  guide: "Guide",
  next: "Up next",
  held: "Held until sent",
}

/** Where each lane shows. A `/compact` waits inside Up next at its place; a
 * prompt already shown in the conversation is not in the tray. */
const SECTION_OF: Record<QueueLane, Section | null> = {
  submitted: null,
  interrupt: "replacing",
  steer: "guide",
  queue: "next",
  compact: "next",
  held: "held",
}

/** The lanes a drag moves an entry within or between. */
const DRAGGABLE: ReadonlySet<QueueLane> = new Set(["queue", "steer"])
/** The lanes whose prompts open for editing: a pending replacement can only be dropped, as in the TUI. */
const EDITABLE: ReadonlySet<QueueLane> = new Set(["queue", "steer", "held"])
const SECTION_ADMISSION: Partial<Record<Section, Exclude<Admission, "interrupt">>> = { guide: "steer", next: "queue" }

export const DELIVERY_TIPS: Record<QueueDelivery, string> = {
  separate: "Separate: each waiting prompt runs in its own turn",
  batch: "Together: compatible waiting prompts share one model turn, then this resets",
}

export const MODE_NAMES = { build: "Build", plan: "Plan" } as const

export const EDITING_TEXT = "Being edited in the TUI"
export const COMPACT_TEXT = "Waits here. No prompt moves past it."
export const WAITS_FOR_WORK_TEXT = "Waits for the work to end"
/** The takeover's label on a Plan prompt that waits for work: on an idle session no run is there to replace. */
export const STOP_WORK_LABEL = "Stop work and run"
export const ROW_MENU_LABEL = "Queued prompt actions"
export const TRAY_LABEL = "Prompt queue"
export const COLLAPSE_LABEL = "Collapse the queue"
export const DISMISS_LABEL = "Dismiss"
export const TOGETHER_LABEL = "Together"
export const NOTHING_QUEUED = "Nothing waits in the queue."
const EDITING_HINT = "Editing a queued prompt. Save puts it back in its place"
export const EDITING_QUEUED = `${EDITING_HINT}.`
export const EDITING_QUEUED_WITH_KEY = `${EDITING_HINT}, Esc cancels.`
export const EDIT_GONE = "This prompt started before you saved, so the edit cannot change it. Send it as a new prompt, or cancel."
export const EDIT_SAVE = "Save"
export const EDIT_CANCEL = "Cancel"
export const EDIT_SEND = "Send"
export const MOVES_WAIT_TEXT = "Wait for the last moves."
/** How many moves of one session wait for the owner at most; more are turned away with `MOVES_WAIT_TEXT`. */
export const MOVE_CHAIN_LIMIT = 4

export const QUEUE_ACTIONS = ["send", "edit", "up", "down", "guide", "next", "replace", "delete"] as const
export type QueueAction = (typeof QUEUE_ACTIONS)[number]

export const ACTION_LABELS: Record<QueueAction, string> = {
  send: "Send now",
  edit: "Edit",
  up: "Move up",
  down: "Move down",
  guide: "Move to Guide",
  next: "Move to Up next",
  replace: "Replace current run",
  delete: "Delete",
}

/** The session's mode as the tray weighs an entry: the mode it routes
 * prompts to, and the one still in force while a switch to it waits. */
export interface QueueMode {
  selected: string | null
  inForce: string | null
}

/** Whether `item` is a Plan prompt that waits until the work running outside
 * Plan ends, as a switch into Plan that waits for it says. */
export function waitsForWork(item: OwnerQueueItem, mode: QueueMode): boolean {
  return item.mode === "plan" && mode.selected === "plan" && mode.inForce !== null && mode.inForce !== "plan" && DRAGGABLE.has(item.lane)
}

export function rowMeta(item: OwnerQueueItem, mode: QueueMode): string[] {
  if (item.lane === "compact") return [COMPACT_TEXT]
  if (item.editing) return [EDITING_TEXT]
  return [
    controllerLabel(item.controller),
    item.mode ? MODE_NAMES[item.mode] : null,
    waitsForWork(item, mode) ? WAITS_FOR_WORK_TEXT : null,
    attachmentText(item.attachments),
  ].filter((part): part is string => part !== null)
}

/** The label of `action` in `item`'s menu. */
export function actionLabel(action: QueueAction, item: OwnerQueueItem, mode: QueueMode): string {
  return action === "replace" && waitsForWork(item, mode) ? STOP_WORK_LABEL : ACTION_LABELS[action]
}

/** Whether the session refuses to send `item` now or let it take over, as a
 * Plan prompt kept through a switch out of Plan. */
function missesPlanTarget(item: OwnerQueueItem, mode: QueueMode): boolean {
  return item.mode === "plan" && mode.selected !== null && mode.selected !== "plan"
}

/** What the session lists of the queue controls past `queue/lanes`. */
export interface QueueAbilities {
  place: boolean
  send: boolean
  replace: boolean
  content: boolean
}

export function queueAbilities(features: readonly string[]): QueueAbilities {
  return {
    place: features.includes(QUEUE_PLACE_FEATURE), send: features.includes(QUEUE_SEND_FEATURE),
    replace: features.includes(QUEUE_REPLACE_FEATURE), content: features.includes(QUEUE_CONTENT_FEATURE),
  }
}

/** A tray row: an owner queue entry, or task guidance, which stays where it
 * waits when the agent queued it. */
export type TrayItem = OwnerQueueItem & { fromAgent?: boolean }

/** Whether no entry moves past `item`: a waiting `/compact`, or guidance the agent queued. */
export function isBarrier(item: TrayItem): boolean {
  return item.lane === "compact" || item.fromAgent === true
}

export interface TraySection {
  section: Section
  items: TrayItem[]
}

export type DropTarget =
  | { kind: "place"; section: Section; slot: number; before: number | null; unchanged: boolean }
  | { kind: "lane"; section: Section; slot: number; admission: Exclude<Admission, "interrupt"> }

/** A change a drag or a key asks for, by entry ids: a place before an anchor,
 * a step one place up or down its lane, or a lane change. `from` is the lane
 * the entry waited in when asked. */
export type QueueMove =
  | { kind: "place"; id: number; before: number | null }
  | { kind: "step"; id: number; up: boolean }
  | { kind: "lane"; id: number; admission: Exclude<Admission, "interrupt">; from: QueueLane }

/** The move that takes `item` to Guide or to Up next. */
export function laneMove(item: OwnerQueueItem, action: "guide" | "next"): QueueMove {
  return { kind: "lane", id: item.id, admission: action === "guide" ? "steer" : "queue", from: item.lane }
}

export function sectionOf(item: OwnerQueueItem): Section | null {
  return SECTION_OF[item.lane]
}

/** The tray's sections that hold an entry, each in raw queue order, and
 * `open` even while it holds none, as a drop target. */
export function traySections(items: readonly TrayItem[], open: Section | null = null): TraySection[] {
  return SECTIONS.flatMap((section) => {
    const held = items.filter((item) => sectionOf(item) === section)
    return held.length || section === open ? [{ section, items: held }] : []
  })
}

/** The empty section a drag of `id` can still drop it in: Guide for a prompt
 * in Up next, Up next for guidance. Null for an entry that never moves, or
 * while that section holds an entry and so shows anyway. */
export function openLane(items: readonly OwnerQueueItem[], id: number): Section | null {
  const entry = runOf(items, id)[0]
  const other = entry && (entry.lane === "queue" ? "guide" : "next")
  return other && !items.some((item) => sectionOf(item) === other) ? other : null
}

export function waitingCount(items: readonly OwnerQueueItem[]): number {
  return items.filter((item) => sectionOf(item) !== null).length
}

/** As the TUI's `prompt_defers`: a prompt sent now waits, so it can go next, guide or replace. */
export function promptDefers(running: boolean, queue: OwnerQueue | null): boolean {
  return running || (queue?.items.some((item) => item.lane !== "held") ?? false)
}

/** Whether the Together switch shows: only while Up next holds a prompt, as in the TUI. */
export function offersTogether(items: readonly OwnerQueueItem[]): boolean {
  return items.some((item) => item.lane === "queue")
}

/** The entries of `id`'s lane it can move among, in raw order: a waiting
 * `/compact` in any lane, or the agent's guidance, is a barrier nothing
 * crosses. Empty for an entry that never moves. */
export function runOf(items: readonly TrayItem[], id: number): TrayItem[] {
  const at = items.findIndex((item) => item.id === id)
  const entry = items[at]
  if (!entry || entry.editing || isBarrier(entry) || !DRAGGABLE.has(entry.lane)) return []
  const run = [entry]
  for (let index = at - 1; index >= 0 && !isBarrier(items[index]); index--)
    if (items[index].lane === entry.lane) run.unshift(items[index])
  for (let index = at + 1; index < items.length && !isBarrier(items[index]); index++)
    if (items[index].lane === entry.lane) run.push(items[index])
  return run
}

/** The `before` of a place that moves `id` one step, null for its lane's end, or undefined when it cannot. */
export function stepPlace(items: readonly OwnerQueueItem[], id: number, up: boolean): number | null | undefined {
  const run = runOf(items, id)
  const at = run.findIndex((item) => item.id === id)
  if (at < 0) return undefined
  if (up) return at > 0 ? run[at - 1].id : undefined
  if (at === run.length - 1) return undefined
  return run[at + 2]?.id ?? null
}

/** Whether a text-only edit loses nothing: without `queue/content` it drops images, documents and commits. */
function plainText(attachments: QueueAttachments | undefined): boolean {
  return attachments !== undefined && attachments.images + attachments.documents + attachments.commits === 0
}

/** The menu of `item`, filtered as the TUI's queue actions filter it, and by what the session offers. */
export function queueActions(items: readonly OwnerQueueItem[], item: OwnerQueueItem, abilities: QueueAbilities, mode: QueueMode): QueueAction[] {
  if (item.editing || item.lane === "submitted") return []
  const actions: QueueAction[] = []
  if (item.lane === "held" && abilities.send && !missesPlanTarget(item, mode)) actions.push("send")
  if (EDITABLE.has(item.lane) && (abilities.content || plainText(item.attachments))) actions.push("edit")
  if (stepPlace(items, item.id, true) !== undefined) actions.push("up")
  if (stepPlace(items, item.id, false) !== undefined) actions.push("down")
  if (item.lane === "queue") actions.push("guide")
  if (item.lane === "steer") actions.push("next")
  if (abilities.replace && DRAGGABLE.has(item.lane) && !missesPlanTarget(item, mode)) actions.push("replace")
  actions.push("delete")
  return actions
}

/** Where a drop slot may open for `id`: the slots of its section that stay in its run. */
export function legalSlots(items: readonly OwnerQueueItem[], id: number): { section: Section; first: number; last: number } | null {
  const run = runOf(items, id)
  const section = run[0] && sectionOf(run[0])
  if (!section) return null
  const shown = items.filter((item) => sectionOf(item) === section)
  const first = shown.indexOf(run[0])
  return { section, first, last: shown.indexOf(run[run.length - 1]) + 1 }
}

/** What dropping `id` at `slot` of `section` does, or null where it does nothing.
 * Its own section reorders within the run; Guide and Up next take the other's
 * entries at any place, which changes their lane. The entry keeps its place in
 * the queue, so it lands at the slot its queue order gives it there. */
export function dropTarget(
  items: readonly OwnerQueueItem[],
  id: number,
  section: Section,
  slot: number | null,
  abilities: Pick<QueueAbilities, "place">
): DropTarget | null {
  const legal = legalSlots(items, id)
  if (!legal) return null
  const admission = SECTION_ADMISSION[section]
  const shown = items.filter((item) => sectionOf(item) === section)
  if (section !== legal.section) {
    const at = items.findIndex((item) => item.id === id)
    return admission ? { kind: "lane", section, slot: shown.filter((item) => items.indexOf(item) < at).length, admission } : null
  }
  if (!abilities.place || slot === null || slot < legal.first || slot > legal.last) return null
  const from = shown.findIndex((item) => item.id === id)
  return {
    kind: "place",
    section,
    slot,
    before: slot === legal.last ? null : shown[slot].id,
    unchanged: slot === from || slot === from + 1,
  }
}

/** Whether a drop of `id` at `slot` of its own section is refused because a
 * waiting `/compact` lies between. */
export function barredByCompact(items: readonly OwnerQueueItem[], id: number, section: Section, slot: number): boolean {
  const legal = legalSlots(items, id)
  return legal !== null && section === legal.section && (slot < legal.first || slot > legal.last)
}

/** The move a drop asks for, or null once `id` no longer waits. */
export function moveOf(items: readonly OwnerQueueItem[], id: number, target: DropTarget): QueueMove | null {
  const entry = items.find((item) => item.id === id)
  if (!entry) return null
  if (target.kind === "place") return { kind: "place", id, before: target.before }
  return { kind: "lane", id, admission: target.admission, from: entry.lane }
}

/** The place `move` asks for in `items`: a place as it is, a step resolved
 * there. Null for a lane change, or a step its lane's end stops. */
export function placeOf(items: readonly OwnerQueueItem[], move: QueueMove): Extract<QueueMove, { kind: "place" }> | null {
  if (move.kind === "place") return move
  if (move.kind === "lane") return null
  const before = stepPlace(items, move.id, move.up)
  return before === undefined ? null : { kind: "place", id: move.id, before }
}

/** The listing as it will read once `move` applies: a place moves the entry
 * in raw order, and a lane change keeps its place, as the owner does. */
export function moved(queue: OwnerQueue, move: QueueMove): OwnerQueue {
  const entry = queue.items.find((item) => item.id === move.id)
  if (!entry) return queue
  if (move.kind === "lane") return { ...queue, items: queue.items.map((item) => (item === entry ? { ...item, lane: move.admission } : item)) }
  const place = placeOf(queue.items, move)
  if (!place) return queue
  const anchor = place.before ?? runOf(queue.items, move.id).at(-1)?.id
  const rest = queue.items.filter((item) => item !== entry)
  const at = rest.findIndex((item) => item.id === anchor)
  if (at < 0) return queue
  rest.splice(place.before === null ? at + 1 : at, 0, entry)
  return { ...queue, items: rest }
}

/** Whether `move` still means what it meant against a newer listing: the
 * entry still waits where it did, and so does the entry it goes before. */
export function stillApplies(items: readonly OwnerQueueItem[], move: QueueMove): boolean {
  const run = runOf(items, move.id)
  if (move.kind === "lane") return run[0]?.lane === move.from
  if (move.kind === "step") return run.length > 0
  return run.length > 0 && (move.before === null || run.some((item) => item.id === move.before))
}

/** The entry an edit opened: under its id, or under its message id should it
 * wait under a new id. A takeover gives it one, but it then replaces the run
 * and is no longer editable, so it reads as gone; a refused takeover puts it
 * back under its old id. */
export function editedEntry(
  items: readonly OwnerQueueItem[],
  edit: { id: number; messageId: string | null }
): OwnerQueueItem | undefined {
  const waiting = items.filter((item) => EDITABLE.has(item.lane))
  return (
    waiting.find((item) => item.id === edit.id) ??
    (edit.messageId === null ? undefined : waiting.find((item) => item.messageId === edit.messageId))
  )
}

/** "2 of 4 in Up next". */
export function positionLabel(place: number, count: number, section: Section): string {
  return `${place} of ${count} in ${SECTION_NAMES[section]}`
}

/** "3 queued". */
export function queuedText(count: number): string {
  return `${count} queued`
}

/** "Up next · 2". */
export function sectionHeading(section: Section, count: number): string {
  return `${SECTION_NAMES[section]} · ${count}`
}

/** Where `id` waits, as a screen reader hears it. */
export function positionText(items: readonly OwnerQueueItem[], id: number): string | null {
  const entry = items.find((item) => item.id === id)
  const section = entry && sectionOf(entry)
  if (!section) return null
  const prompts = items.filter((item) => sectionOf(item) === section && item.lane !== "compact")
  return positionLabel(prompts.indexOf(entry) + 1, prompts.length, section)
}

const COUNTED: [keyof QueueAttachments, string, string][] = [
  ["images", "image", "images"],
  ["documents", "document", "documents"],
  ["commits", "commit", "commits"],
  ["mentions", "mention", "mentions"],
]

/** "1 image, 2 documents", or null for none. */
export function attachmentText(attachments: QueueAttachments | undefined): string | null {
  if (!attachments) return null
  const counted = COUNTED.flatMap(([key, one, many]) =>
    attachments[key] ? [`${attachments[key]} ${attachments[key] === 1 ? one : many}`] : []
  )
  return counted.length ? counted.join(", ") : null
}

export function otherDelivery(delivery: QueueDelivery): QueueDelivery {
  return delivery === "separate" ? "batch" : "separate"
}
