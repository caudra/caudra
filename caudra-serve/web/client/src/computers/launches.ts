import type { AdminAccess, Computer, ComputerImage, ComputerKind, DisposableSource, TaskOutput, Template, TemplateCatalog, TemplateSize } from "@/computers/api"
import { DISPOSABLE_PILL, TEMPLATE_DEFAULTS, templateBases, versionsOf, versionText } from "@/computers/templates"
import type { PillTone } from "@/lib/state-tone"

const MIB_PER_GIB = 1024
const MINUTES_PER_HOUR = 60
/** What a computer name may hold: `MAX_NAME_CHARS` in `caudra-computer/src/name.rs`. */
const MAX_NAME_CHARS = 63
const COPY_SUFFIX = "-copy"
const SHELL = "/bin/sh"
const SHELL_COMMAND = "-c"
/** The lifetimes a disposable computer may take, in minutes, up to `MAX_LIFETIME_MINUTES` in
 * `caudra-computer/src/registry/templates/disposable.rs`. */
export const LIFETIMES = [15, 60, 240, 480, 1440] as const
export const DEFAULT_LIFETIME = 60

export const START_DISPOSABLE = "Start disposable"
export const START_DISPOSABLE_ITEM = "Start disposable…"
export const START_DISPOSABLE_DETAIL = "A fresh computer, deleted when it ends."
export const SOURCE = "Start from"
export const TEMPLATES_GROUP = "Templates"
export const IMAGES_GROUP = "Images"
export const OPEN = "Open"
export const DESKTOP = "Desktop"
export const TERMINAL = "Terminal"
export const RUN_COMMAND = "Run a command"
export const COMMAND = "Command"
export const COMMAND_HINT = "Runs with /bin/sh -c as the computer's user."
export const DESKTOP_DETAIL = "Opens its desktop when it is ready."
export const TERMINAL_DETAIL = "Opens a terminal when it is ready."
export const RUN_COMMAND_DETAIL = "Runs one command and ends when it exits."
export const READING_SOURCES = "Reading this machine's templates and images…"
export const NETWORK = "Network"
export const OFFLINE = "Offline"
export const OFFLINE_DETAIL = "No connections in or out. You still see its desktop and terminals."
export const ENDS_AFTER = "Ends after"
export const AT_THE_LATEST = "At the latest"
export const SIZE = "Size"
export const NO_DISPOSABLE_SOURCE = "Nothing on this machine can start a disposable computer yet. Publish a template version, or create a computer from one of Caudra's Ubuntu images first, which downloads it."
export const LAUNCHES_UNSUPPORTED = "This machine's computer runtime can't start disposable computers."
export const STARTING = "Starting…"
export const OPEN_IT = "Open"
const ENDS_WITH_TASK = "Ends when the command exits"

export const TASK_RUNNING = "Running"
export const TASK_GONE = "This task ended a while ago or the server restarted, so its output is gone."
export const TASK_TRUNCATED = "Only the end of the output is kept."
export const NO_TASK_OUTPUT = "No output yet."
export const CANCEL_TASK = "Cancel task"
export const CANCEL_TASK_DETAIL = "Caudra stops the command and deletes the computer with everything on it."
export const DISMISS = "Dismiss"

export const CLONE = "Clone…"
export const KEEP_COPY = "Keep a copy…"
export const SAVE_FILES = "Save files…"
export const DISCARD_DISPOSABLE_DETAIL = "Caudra stops it and deletes its disks now. Files you saved elsewhere, chat history and anything it already sent out stay."
export const CLONE_DETAIL = "A new independent computer with a copy of its disks. Deleting either one later leaves the other as it is."
export const COPIED = "Copied"
export const NOT_COPIED = "Not copied"
const COPIED_DETAIL = "Files and installed software, including unwanted programs and any saved passwords, keys or tokens."
export const NOT_COPIED_DETAIL = "Running programs, agent permissions, the desktop connection and published ports. The copy gets its own desktop password and machine ID."
export const COPY_NAME = "Name of the copy"
export const COPY_OFFLINE = "The copy starts with no network access."
export const CLONE_ACTION = "Clone"
export const STOP_AND_CLONE = "Stop and clone"
export const STOP_AND_KEEP = "Stop and keep a copy"
export const COPYING = "Copying…"
export const COPY_KEEPS_GOING = "You can close this. The copy goes on and shows in the list when it is ready."
export const CLONE_UNSUPPORTED = "Update Caudra on this machine to clone computers."
export const RETRY_COPY = "Try again"
export const DISCARD_COPY = "Discard copy"
export function discardCopyDetail(kind: ComputerKind, name: string): string {
  if (kind === "disposable") return `Caudra deletes the unfinished copy and ${name}, including all its files. You can't undo this.`
  if (kind === "linked") return `Caudra deletes the unfinished copy and resets ${name}. Only files in /home survive.`
  return `Caudra deletes the unfinished copy. The disks on ${name} stay intact.`
}

export const SAVE_DETAIL = "Choose regular files up to 16 MiB each. Check your browser's downloads before discarding the computer."
export const FILE_PATH = "File path"
export const FILE_PATH_HINT = "An absolute path, such as /home/ubuntu/report.pdf."
export const ADD_PATH = "Add"
export const NOT_ABSOLUTE = "Enter a path that starts with /."
export const NOT_A_FILE = "Enter the path of a file, not a folder."
export const ALREADY_ADDED = "This file is already in the list."
export const SAVED = "Sent to your browser"
export const SAVING = "Saving…"

export const DISPOSABLE_STATUS_DETAIL = "Deleted when it ends, with everything on it. Closing this tab leaves it running."
export const ENDS = "Ends"
export const FROM = "From"

export const INDEPENDENT = "Independent"
export const INDEPENDENT_DETAIL = "Starts from this version once and keeps its whole disk. It never updates."

/** Where a disposable computer may start from, as the start sheet lists it. */
export interface SourceOption {
  key: string
  label: string
  source: DisposableSource
  /** Whether it opens a desktop. */
  desktop: boolean
  current: boolean
  /** The size it starts with unless the person types another. */
  size: TemplateSize
  /** The administrator access a template version sets, null for an image or when the node did not tell it. */
  admin: AdminAccess | null
  /** The memory its image recommends: a version's from its template draft. */
  recommendedMemoryMib: number | undefined
}

/** What opens once a disposable computer is ready, or the command it runs until it exits. */
export type LaunchView = "desktop" | "terminal" | "task"

/** A task the page started, which stays listed with its output after its computer is gone, until dismissed. */
export interface LaunchedTask {
  /** Its computer's ID. */
  id: string
  name: string
  command: string
  deadline: number | null
}

export function sourceKey(source: DisposableSource): string {
  return source.kind === "template" ? `${source.template}@${source.version}` : `image:${source.image}@${source.digest}`
}

function sizeOf(computer: Pick<Computer, "cpus" | "memory_mib" | "disk_gib" | "home_gib"> | undefined): TemplateSize {
  if (!computer) return { size: { cpus: TEMPLATE_DEFAULTS.cpus, memory_mib: TEMPLATE_DEFAULTS.memory_gib * MIB_PER_GIB, disk_gib: TEMPLATE_DEFAULTS.disk_gib }, home_gib: TEMPLATE_DEFAULTS.home_gib }
  return { size: { cpus: computer.cpus, memory_mib: computer.memory_mib, disk_gib: computer.disk_gib }, home_gib: computer.home_gib ?? TEMPLATE_DEFAULTS.home_gib }
}

/** Each published version of each template, newest first after the current one, then each image a template could start
 * from. A version takes its template draft's size and desktop. */
export function disposableSources(templates: Template[], images: ComputerImage[] | null, listing: Computer[] | null): SourceOption[] {
  const fromTemplates = templates.flatMap((template) => {
    const draft = listing?.find((computer) => computer.id === template.id)
    return versionsOf(template)
      .sort((a, b) => Number(b.version === template.current) - Number(a.version === template.current))
      .map((system): SourceOption => {
        const source: DisposableSource = { kind: "template", template: template.id, version: system.version }
        return { key: sourceKey(source), label: `${template.name} ${versionText(system.version)}`, source, desktop: draft?.capabilities.desktop ?? false, current: system.version === template.current, size: sizeOf(draft), admin: system.admin ?? null, recommendedMemoryMib: draft?.capabilities.recommended_memory_mib }
      })
  })
  const fromImages = templateBases(images).map((image): SourceOption => {
    const source: DisposableSource = { kind: "image", image: image.id, digest: image.local_digest }
    return { key: sourceKey(source), label: image.title ?? image.id, source, desktop: image.desktop, current: false, size: sizeOf(undefined), admin: null, recommendedMemoryMib: image.recommended_memory_mib }
  })
  return [...fromTemplates, ...fromImages]
}

/** Whether `catalog` says its node starts disposables and clones in this page's protocol. */
export function launchesOf(catalog: TemplateCatalog | null): boolean {
  return catalog?.state === "ready" && catalog.launches
}

export function launchesOutdated(machine: string): string {
  return `Update Caudra on ${machine} to start disposable computers.`
}

export function lifetimeText(minutes: number): string {
  if (minutes < MINUTES_PER_HOUR) return `${minutes} min`
  const hours = minutes / MINUTES_PER_HOUR
  return `${hours} ${hours === 1 ? "hour" : "hours"}`
}

export function clockText(at: number): string {
  return new Date(at).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })
}

export function sizeText({ size, home_gib }: TemplateSize): string {
  return `${size.cpus} ${size.cpus === 1 ? "CPU" : "CPUs"} · ${size.memory_mib / MIB_PER_GIB} GiB · ${size.disk_gib} GiB disk + ${home_gib} GiB /home`
}

/** When a disposable computer started now with `minutes` ends, and that leaving it does not end it. */
export function endsHint(deadline: number): string {
  return `At ${clockText(deadline)}. Closing the tab leaves it running. Reopen it from Computers.`
}

/** What starting a disposable computer does, said beside its confirmation. */
export function disposableSummary(view: LaunchView, deadline: number): string {
  const end = clockText(deadline)
  if (view === "task") return `Caudra deletes this computer when the command exits or at ${end}, whichever comes first. The last 64 KiB of output stays available for up to 10 minutes.`
  return `Opens its ${view} when ready. Deleted at ${end} or when you discard it. Save files or keep a copy before then to keep anything.`
}

/** `text` as the program and arguments of a task: a shell runs it, so pipes and quotes work as typed. */
export function commandArgv(text: string): string[] {
  return [SHELL, SHELL_COMMAND, text.trim()]
}

/** How a task stands: running, exited with its status, ended without one, or gone from the node. */
export function taskState(output: TaskOutput | null): { label: string; tone: PillTone } {
  if (output === null) return { label: "Output gone", tone: "muted" }
  if (!output.finished) return { label: TASK_RUNNING, tone: "busy" }
  if (output.code === 0) return { label: "Exited", tone: "ok" }
  if (output.code !== null) return { label: `Exited with ${output.code}`, tone: "error" }
  return { label: "Ended", tone: "warn" }
}

export function taskOutputLabel(name: string): string {
  return `Output of ${name}`
}

export function taskLatest(deadline: number): string {
  return `${ENDS_WITH_TASK}, ${clockText(deadline)} at the latest`
}

export function cancelTaskTitle(name: string): string {
  return `Cancel the task on ${name}?`
}

/** The name a copy of `name` gets unless the person types another, within the length a name may have. */
export function copyName(name: string): string {
  return `${name.slice(0, MAX_NAME_CHARS - COPY_SUFFIX.length)}${COPY_SUFFIX}`
}

export function cloneTitle(name: string): string {
  return `Clone ${name}`
}

export function keepTitle(name: string): string {
  return `Keep a copy of ${name}`
}

export function keepDetail(name: string): string {
  return `The copy is an independent computer. ${name} stops for the copy and is deleted once the copy is ready.`
}

/** What a copy of a computer of `kind` holds, naming the template version a linked one runs. */
export function copiedText(kind: ComputerKind, from: string | null): string {
  if (kind !== "linked" || from === null) return COPIED_DETAIL
  return `The ${from} system and /home, including unwanted software and any saved passwords, keys or tokens. The copy won't follow template updates.`
}

/** Why copying `name` while it runs stops it first, and what a stop of a linked computer resets. */
export function stopsFirst(name: string, kind: ComputerKind): string {
  const reset = kind === "linked" ? " Its system resets at its next start, as after any stop. The copy keeps the system as it is now." : ""
  return `${name} is running. Caudra stops it to copy a consistent disk, which ends its programs and closes its terminals and desktop.${reset}`
}

export function copyCost(gib: number, machine: string): string {
  return `The copy takes up to ${gib} GiB on ${machine}.`
}

export function copyBefore(name: string, deadline: number, left: string): string {
  return `The copy must finish before ${name} ends at ${clockText(deadline)}, ${left}.`
}

export function clonedText(copy: string, source: string, kept: boolean): string {
  return kept ? `${copy} is ready. ${source} was deleted.` : `${copy} is ready.`
}

/** What a copy that did not finish leaves, and until when a disposable source waits for it. */
export function pendingCloneText(copy: string, source: string, deadline: number | null, left: string): string {
  const waits = deadline === null ? "" : ` ${source} is kept as it was until ${clockText(deadline)}, ${left}.`
  return `The copy ${copy} didn't finish.${waits} Try again, or discard the copy.`
}

export function discardCopyTitle(copy: string): string {
  return `Discard the copy ${copy}?`
}

export function saveTitle(name: string): string {
  return `Save files from ${name}`
}

export function saveLabel(count: number): string {
  return `Download ${count} ${count === 1 ? "file" : "files"}`
}

export function removePathLabel(path: string): string {
  return `Remove ${path}`
}

export function fileName(path: string): string {
  return path.slice(path.lastIndexOf("/") + 1)
}

/** Why `path` cannot be added to `chosen`, null when it can. */
export function pathProblem(path: string, chosen: string[]): string | null {
  if (!path.startsWith("/")) return NOT_ABSOLUTE
  if (fileName(path) === "") return NOT_A_FILE
  return chosen.includes(path) ? ALREADY_ADDED : null
}

/** What a disposable computer's status reads in its desktop's header. */
export function statusLabel(left: string): string {
  return `${DISPOSABLE_PILL} · ${left}`
}

export function endsSoonText(deadline: number): string {
  return `Ends at ${clockText(deadline)}. Save files or keep a copy to keep anything.`
}
