import { SIZE_FIELDS, type Computer, type ComputerKind, type ComputerSize, type ComputerState, type ResizeEffect, type ResizePolicy, type SizeChange, type SizeField, type SizeInterrupts, type SizePlan } from "@/computers/api"
import { memoryText } from "@/computers/text"

const MIB_PER_GIB = 1024
/** How many decimals of a GiB a memory size that is no whole GiB shows. */
const GIB_DECIMALS = 1000
/** What the disk's add chip grows it by. */
export const DISK_STEP_GIB = 16

export const CHANGE_SIZE = "Change size…"
export const SIZE_DETAIL = "Each change says when it takes effect."
export const SAVE = "Save"
export const APPLY_NOW = "Apply now"
export const SAVE_FOR_NEXT_START = "Save for next start"
export const LIVE_ONLY = "A preview takes only changes it can make while it runs."
export const SAVE_AND_RESTART = "Save and restart…"
export const RESTART_CONFIRM = "Save and restart"
export const SAVING = "Saving…"
export const RESTARTING = "Restarting…"
export const GROWING_DISK = "Growing disk…"
export const ADD_DISK = `+${DISK_STEP_GIB} GiB`
export const DOUBLE_DISK = "×2"
export const DISK_ONLY_GROWS = "Disks only grow. To get a smaller one, create a new computer."
export const DISK_GROWTH_FINAL = "Growing the disk can't be undone."
export const WHOLE_NUMBER = "Enter a whole number above zero."
export const GIB_NUMBER = "Enter a size in GiB above zero, such as 8 or 1.5."
export const DISCARD_TITLE = "Discard changes?"
export const DISCARD_DETAIL = "The new size isn't saved."
export const DISCARD = "Discard"
export const REVIEW = "Review"
export const RELOAD = "Reload"
export const START = "Start"
export const SHOW_LOGS = "Show logs"
export const HIDE_LOGS = "Hide logs"
export const CHANGED_WHILE_RESTARTING = "Someone else changed this computer while it restarted."
export const RESTART_FAILED = "Couldn't start with the new size or the old one, so it's stopped."
export const RESTART_STOPS_ALL = "Restarting stops everything running in it."
export const UNTITLED_SESSION = "an untitled session"
export const SIZE_LABELS: Record<SizeField, string> = { cpus: "CPUs", memory_mib: "Memory", disk_gib: "Disk" }
export const SIZE_UNITS: Record<SizeField, string> = { cpus: "CPUs", memory_mib: "GiB", disk_gib: "GiB" }
const EFFECT_TEXT: Record<ResizeEffect, string> = { now: "now", after_restart: "after a restart", next_start: "next start" }
const BLOCKED: Partial<Record<ComputerState, string>> = {
  creating: "It's still being created. Save once it runs.",
  starting: "It's starting. Save once it runs.",
  paused: "It's paused. Save once it runs or stops.",
  missing: "Its VM is missing, so its size can't change.",
}

/** What the person typed in each field, memory in GiB. */
export type SizeDraft = Record<SizeField, string>

/** A change of size the fields ask for, and why the fields that ask for none the server takes are refused. */
export interface SizeEdit {
  change: SizeChange
  problems: Partial<Record<SizeField, string>>
}

/** What the page offers for a change: the safest action, and whether a restart is offered beside it. */
export interface SizeActions {
  primary: { label: string; policy: ResizePolicy }
  restart: boolean
  /** Why the change cannot be made at all. */
  unavailable?: string
}

/** The size its next start takes: the one saved for it, else the one it has. */
export function savedSize(computer: Pick<Computer, "cpus" | "memory_mib" | "disk_gib" | "next_start">): ComputerSize {
  return computer.next_start ?? { cpus: computer.cpus, memory_mib: computer.memory_mib, disk_gib: computer.disk_gib }
}

function gibText(mib: number): string {
  return String(Math.round((mib / MIB_PER_GIB) * GIB_DECIMALS) / GIB_DECIMALS)
}

export function draftOf(size: ComputerSize): SizeDraft {
  return { cpus: String(size.cpus), memory_mib: gibText(size.memory_mib), disk_gib: String(size.disk_gib) }
}

/** What `text` asks field `field` to be, null when the server takes no such value. */
export function sizeValue(field: SizeField, text: string): number | null {
  const trimmed = text.trim()
  const number = Number(trimmed)
  if (trimmed === "" || !Number.isFinite(number)) return null
  const value = field === "memory_mib" ? number * MIB_PER_GIB : number
  return Number.isInteger(value) && value > 0 ? value : null
}

/** `value` of `field` alone, as a diff shows it. */
function valueText(field: SizeField, value: number): string {
  return field === "cpus" ? String(value) : field === "memory_mib" ? memoryText(value) : `${value} GiB`
}

/** `value` of `field` with its unit, as "8 CPUs" or "16 GiB". */
export function amountText(field: SizeField, value: number): string {
  return field === "cpus" ? `${value} ${value === 1 ? "CPU" : "CPUs"}` : valueText(field, value)
}

/** `value` of `field` in a sentence, as "8 CPUs", "16 GiB of memory" or "a 64 GiB disk". */
function sizeAmount(field: SizeField, value: number): string {
  return field === "cpus" ? amountText(field, value) : field === "memory_mib" ? `${memoryText(value)} of memory` : `a ${value} GiB disk`
}

/** `parts` as one list in a sentence: "a", "a and b", "a, b and c". */
export function listed(parts: string[]): string {
  return parts.length < 2 ? (parts[0] ?? "") : `${parts.slice(0, -1).join(", ")} and ${parts.at(-1)}`
}

export function atMost(field: SizeField, limit: number): string {
  return `The most is ${amountText(field, limit)}.`
}

/** `draft`, which was made from `from`, moved onto `theirs`: the fields the person edited keep what they typed, and the
 * others take `theirs`, so the change never undoes what another device changed. */
export function rebasedDraft(draft: SizeDraft, from: ComputerSize, theirs: ComputerSize): SizeDraft {
  const original = draftOf(from)
  const next = draftOf(theirs)
  return Object.fromEntries(SIZE_FIELDS.map((field) => [field, draft[field].trim() === original[field] ? next[field] : draft[field]])) as SizeDraft
}

/** The change `draft` makes to `base`, leaving out fields it leaves as they were, and refusing a smaller disk or one past
 * `limits`. A memory size that is no whole GiB stays as it is while its text does. */
export function sizeEdit(draft: SizeDraft, base: ComputerSize, limits: ComputerSize | null): SizeEdit {
  const original = draftOf(base)
  const change: SizeChange = {}
  const problems: SizeEdit["problems"] = {}
  for (const field of SIZE_FIELDS) {
    if (draft[field].trim() === original[field]) continue
    const value = sizeValue(field, draft[field])
    if (value === null) problems[field] = field === "memory_mib" ? GIB_NUMBER : WHOLE_NUMBER
    else if (field === "disk_gib" && value < base.disk_gib) problems[field] = DISK_ONLY_GROWS
    else if (limits !== null && value > limits[field]) problems[field] = atMost(field, limits[field])
    else if (value !== base[field]) change[field] = value
  }
  return { change, problems }
}

export function isEmptyChange(change: SizeChange): boolean {
  return SIZE_FIELDS.every((field) => change[field] === undefined)
}

/** `draft` with `field` moved by `steps` CPUs or GiB, never below one, nor the disk below `base`. A memory size that is no
 * whole GiB moves to the next whole GiB that way. */
export function stepped(draft: SizeDraft, field: SizeField, steps: number, base: ComputerSize): SizeDraft {
  const current = sizeValue(field, draft[field]) ?? base[field]
  if (field !== "memory_mib") {
    const floor = field === "disk_gib" ? base.disk_gib : 1
    return { ...draft, [field]: String(Math.max(floor, current + steps)) }
  }
  const gib = current / MIB_PER_GIB
  const next = Math.max(1, (steps > 0 ? Math.floor(gib) : Math.ceil(gib)) + steps)
  return { ...draft, memory_mib: gibText(next * MIB_PER_GIB) }
}

/** `draft` with its disk grown by {@link DISK_STEP_GIB}, or doubled. */
export function grownDisk(draft: SizeDraft, base: ComputerSize, double: boolean): SizeDraft {
  const current = sizeValue("disk_gib", draft.disk_gib) ?? base.disk_gib
  return { ...draft, disk_gib: String(double ? current * 2 : current + DISK_STEP_GIB) }
}

/** One line per changed field, as "CPUs 4 → 8 · after a restart", once `plan` says when. */
export function diffLines(base: ComputerSize, change: SizeChange, plan: SizePlan | null): string[] {
  return SIZE_FIELDS.flatMap((field) => {
    const value = change[field]
    if (value === undefined) return []
    const line = `${SIZE_LABELS[field]} ${valueText(field, base[field])} → ${valueText(field, value)}`
    const effect = plan?.effects.find((planned) => planned.field === field)?.effect
    return [effect ? `${line} · ${EFFECT_TEXT[effect]}` : line]
  })
}

/** Stopped, it saves. Running, it applies now when everything can, else saves for the next start and offers a restart. */
export function sizeActions(running: boolean, plan: SizePlan | null, kind: ComputerKind = "independent"): SizeActions {
  if (!running) return { primary: { label: SAVE, policy: "now" }, restart: false }
  const live = plan !== null && plan.effects.length > 0 && plan.effects.every(({ effect }) => effect === "now")
  if (live) return { primary: { label: APPLY_NOW, policy: "now" }, restart: false }
  if (kind === "disposable") return { primary: { label: APPLY_NOW, policy: "now" }, restart: false, ...(plan && { unavailable: LIVE_ONLY }) }
  return { primary: { label: SAVE_FOR_NEXT_START, policy: "next_start" }, restart: kind !== "linked" }
}

/** What a restart stops, as "Restarting stops 2 terminals, the desktop and the agent in", which the session's name ends. */
export function interruptsLead({ terminals, desktop, session }: SizeInterrupts): string {
  const parts = [terminals > 0 && `${terminals} ${terminals === 1 ? "terminal" : "terminals"}`, desktop && "the desktop", session && "the agent in"].filter((part) => typeof part === "string")
  if (parts.length === 0) return RESTART_STOPS_ALL
  return `Restarting stops ${listed(parts)}${session ? "" : "."}`
}

export function restartTitle(name: string): string {
  return `Restart ${name}?`
}

export function changeSizeTitle(name: string): string {
  return `Change size of ${name}`
}

/** What a change that went through did, naming the fields it changed with the values `computer` has now. */
export function resizedText(computer: Computer, change: SizeChange, policy: ResizePolicy, wasRunning: boolean): string {
  const size = policy === "next_start" ? savedSize(computer) : computer
  const described = listed(SIZE_FIELDS.filter((field) => change[field] !== undefined).map((field) => sizeAmount(field, size[field])))
  if (policy === "restart" && wasRunning) return `Restarted ${computer.name} with ${described}.`
  if (policy === "next_start" && wasRunning) return `${computer.name} gets ${described} at its next start.`
  return `${computer.name} now has ${described}.`
}

/** Why a restart went back to the old size: `size` is the size it runs with again. */
export function rolledBackText(size: ComputerSize, diskGrown: boolean): string {
  const old = `Couldn't start with the new size, so it restarted with the old one (${amountText("cpus", size.cpus)}, ${memoryText(size.memory_mib)}).`
  return diskGrown ? `${old} The disk stays at ${size.disk_gib} GiB.` : old
}

function fieldsText(size: ComputerSize, fields: SizeField[]): string {
  return fields.map((field) => `${SIZE_LABELS[field]} ${valueText(field, size[field])}`).join(", ")
}

/** What another device changed from `base` to `now`, as "Changed on another device: CPUs 8". */
export function changedElsewhereText(base: ComputerSize, now: ComputerSize): string {
  const fields = SIZE_FIELDS.filter((field) => base[field] !== now[field])
  return fields.length === 0 ? "Changed on another device." : `Changed on another device: ${fieldsText(now, fields)}`
}

/** The values the person asked for, as "Yours: CPUs 12". */
export function yoursText(base: ComputerSize, change: SizeChange): string {
  const fields = SIZE_FIELDS.filter((field) => change[field] !== undefined)
  return `Yours: ${fieldsText({ ...base, ...change }, fields)}`
}

/** What its next start changes, as "Next start: 8 CPUs", null when nothing waits for it. */
export function nextStartText(computer: Pick<Computer, "cpus" | "memory_mib" | "disk_gib" | "next_start">): string | null {
  const next = computer.next_start
  if (next === null) return null
  const fields = SIZE_FIELDS.filter((field) => next[field] !== computer[field])
  return fields.length === 0 ? null : `Next start: ${fields.map((field) => amountText(field, next[field])).join(", ")}`
}

/** Why a computer in `state` cannot change size now, null when it can. */
export function blockedText(state: ComputerState): string | null {
  return BLOCKED[state] ?? null
}

/** Where `wanted` asks more of `machine` than it has beside what its other running computers use. */
export function machineWarnings(machine: string, plan: Pick<SizePlan, "machine" | "in_use">, wanted: ComputerSize): string[] {
  const { machine: has, in_use: used } = plan
  if (has === null) return []
  const warnings: string[] = []
  if (wanted.memory_mib + used.memory_mib > has.memory_mib) {
    const using = used.memory_mib > 0 ? ` Other running computers already use ${memoryText(used.memory_mib)}.` : ""
    warnings.push(`${machine} has ${memoryText(has.memory_mib)}.${using}`)
  }
  if (wanted.cpus + used.cpus > has.cpus) {
    const using = used.cpus > 0 ? ` Other running computers already use ${used.cpus}.` : ""
    warnings.push(`${machine} has ${amountText("cpus", has.cpus)}.${using}`)
  }
  return warnings
}

/** Why `memoryMib` may be too little for an image that recommends `recommendedMib`, null when it is enough or either is
 * unknown. A warning only: the computer still gets the memory asked for. */
export function memoryWarning(recommendedMib: number | undefined, memoryMib: number | null | undefined): string | null {
  if (recommendedMib === undefined || memoryMib == null || memoryMib >= recommendedMib) return null
  return `Browsers and other large apps may crash with less than ${memoryText(recommendedMib)} of memory.`
}

export function updateCaudraOn(machine: string): string {
  return `Update Caudra on ${machine} to change size.`
}

export function offlineDraft(machine: string): string {
  return `${machine} is offline. Your changes stay here until it reconnects.`
}
