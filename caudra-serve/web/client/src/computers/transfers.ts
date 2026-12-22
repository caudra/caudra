import { z } from "zod"

import { computersPath, type Computer, type TemplateMirror } from "@/computers/api"
import { Refused, signedIn } from "@/lib/api"
import { formatBytes } from "@/lib/bytes"
import type { NodeId } from "@/lib/node"
import type { PillTone } from "@/lib/state-tone"
import type { Fetch, TokenStorage } from "@/store/shell"

const POST = "POST"
const DELETE = "DELETE"
const JSON_HEADERS = { "Content-Type": "application/json" }
/** The hub's transfer routes: `PATH`, `PLAN` and `MIRRORS` in `caudra-serve/src/computers/transfers.rs`. */
export const TRANSFERS_PATH = "/api/computers/_transfers"
const PLAN_PATH = `${TRANSFERS_PATH}/plan`
const HUB_MIRRORS_PATH = "/api/computers/_mirrors"
const NODE_MIRRORS = "_mirrors"
/** What the hub answers a start whose plan changed since the review, or while another transfer runs. */
const CONFLICT = 409
/** What the hub says when the reviewed plan no longer holds: `CHANGED` in `caudra-serve/src/computers/transfers.rs`. */
export const PLAN_CHANGED = "the transfer plan changed; review it again"
const COMPUTER_NAME = /^[a-z][a-z0-9-]{0,62}$/
/** `RESERVED_NAMES` in `caudra-computer/src/name.rs`. */
const RESERVED_NAMES = ["images", "runtime", "agent"]
/** How a machine that lets no hub manage its computers refuses: `NOT_ALLOWED` in `caudra-serve/src/computers/transfers.rs`. */
const NOT_ALLOWED = "does not let this hub manage its computers"
export const NAME_RULES = "Use up to 63 lowercase letters, digits and hyphens, starting with a letter and not ending with a hyphen."

export type TransferMode = "move" | "copy"
export type TemplateMode = "mirror" | "fork"

/** How the copy gets its firewall on the target: `FirewallMapping` in `caudra-computer/src/registry/transfer/independent.rs`. */
const firewallSchema = z.object({
  source: z.discriminatedUnion("kind", [z.object({ kind: z.literal("own") }), z.object({ kind: z.literal("profile"), name: z.string() })]),
  /** `hub_profile` when the copy follows the target's copy of the source's hub profile. */
  destination: z.object({ hub_profile: z.object({ profile: z.string() }).optional() }),
  /** Why the copy's firewall differs from how the source gets its rules. */
  reason: z.string().nullable(),
})
/** A computer the transfer carries: `Planned` in `caudra-serve/src/computers/transfers/plan.rs`. */
const plannedSchema = z.object({
  node: z.string(),
  id: z.string(),
  name: z.string(),
  kind: z.string(),
  running: z.boolean(),
  size_bytes: z.number(),
  target_firewall: firewallSchema,
  proposed_name: z.string(),
  /** Set on a template chosen as a template of its own there, whose draft the transfer copies. */
  template_mode: z.enum(["mirror", "fork"]).optional(),
  /** A relayed transfer passes through the hub between two other machines. */
  route: z.enum(["direct", "relayed"]),
  stops: z.boolean(),
  restarts: z.boolean(),
})
/** A template mirror the target gets: chosen, or installed first for the linked computers that follow it. */
const mirrorPlanSchema = z.object({
  home: z.string(),
  template: z.string(),
  name: z.string(),
  versions: z.array(z.number()),
  size_bytes: z.number(),
  /** The target holds a mirror of it already, which gets the versions it lacks. */
  existing: z.boolean(),
  explicit: z.boolean(),
})
const skippedSchema = z.object({ node: z.string(), id: z.string(), name: z.string(), reason: z.string() })
const planSchema = z.object({
  to: z.string(),
  mode: z.enum(["move", "copy"]),
  items: z.array(plannedSchema),
  mirrors: z.array(mirrorPlanSchema),
  skipped: z.array(skippedSchema),
  /** `send_bytes` is about what the disks hold, `needed_bytes` the room the target may use while it installs them. */
  target: z.object({ arch: z.string(), send_bytes: z.number(), needed_bytes: z.number(), free_bytes: z.number() }),
})
const phaseSchema = z.enum(["preparing", "stopping", "capturing", "sending", "verifying", "registering", "starting", "removing_source"])
/** What one row of a job came to: `Outcome` in `caudra-serve/src/computers/transfers.rs`. */
const outcomeSchema = z.discriminatedUnion("status", [
  z.object({ status: z.literal("copied"), id: z.string() }),
  z.object({ status: z.literal("moved"), id: z.string() }),
  z.object({ status: z.literal("skipped"), reason: z.string() }),
  z.object({ status: z.literal("failed"), error: z.string() }),
  z.object({ status: z.literal("cancelled") }),
])
const jobItemSchema = z.object({
  node: z.string(),
  id: z.string(),
  name: z.string(),
  proposed_name: z.string(),
  /** A template mirror that computers later in the job need first. */
  dependency: z.boolean(),
  phase: phaseSchema,
  bytes: z.number().optional(),
  total: z.number().optional(),
  rate: z.number().optional(),
  result: outcomeSchema.nullable(),
})
const jobSchema = z.object({
  job: z.string(),
  to: z.string(),
  mode: z.enum(["move", "copy"]),
  items: z.array(jobItemSchema),
  done: z.boolean(),
  /** Why the hub cannot record the job's progress, while it retries. */
  recovering: z.string().nullable(),
  /** Rises with every change, which a read waits past. */
  seq: z.number(),
})
/** A handoff the hub could not confirm, which it keeps trying and holds the source fenced for. */
const settlementSchema = z.object({ job: z.string(), index: z.number(), from: z.string(), to: z.string(), name: z.string(), error: z.string() })
const overviewSchema = z.object({ job: jobSchema.nullable(), settlements: z.array(settlementSchema) })
const syncSchema = z.object({ mirrors: z.array(z.object({ home: z.string(), node: z.string(), template: z.string(), error: z.string().nullable() })) })

export type PlannedComputer = z.infer<typeof plannedSchema>
export type MirrorPlan = z.infer<typeof mirrorPlanSchema>
export type TransferSkip = z.infer<typeof skippedSchema>
export type TransferPlan = z.infer<typeof planSchema>
export type TransferPhase = z.infer<typeof phaseSchema>
export type TransferOutcome = z.infer<typeof outcomeSchema>
export type TransferItem = z.infer<typeof jobItemSchema>
export type TransferJob = z.infer<typeof jobSchema>
export type Settlement = z.infer<typeof settlementSchema>
export type TransferOverview = z.infer<typeof overviewSchema>
export type MirrorSync = z.infer<typeof syncSchema>["mirrors"][number]

/** A computer, or a template with how it goes, chosen on a machine. */
export interface TransferPick {
  node: NodeId
  id: string
  kind?: "template"
  template_mode?: TemplateMode
}

/** What a person chose to send: the picks, the machine they go to, and whether they move or copy. */
export interface TransferChoice {
  items: TransferPick[]
  to: NodeId
  mode: TransferMode
}

/** A plan as reviewed: parsed, and as the hub sent it, which a start sends back unchanged. */
export interface ReviewedPlan {
  plan: TransferPlan
  sent: unknown
}

export interface TransfersApi {
  plan: (choice: TransferChoice) => Promise<ReviewedPlan>
  /** Starts the reviewed plan, with `names` for the computers and new mirrors renamed in the review. */
  start: (choice: TransferChoice, reviewed: ReviewedPlan, names: Record<string, string>) => Promise<TransferJob>
  overview: () => Promise<TransferOverview>
  /** Job `job` once its `seq` passes `since`, or after `wait` seconds. */
  status: (job: string, since: number, wait: number) => Promise<TransferJob>
  cancel: (job: string) => Promise<TransferJob>
  cancelItem: (job: string, index: number) => Promise<TransferJob>
  abandon: (job: string, index: number) => Promise<TransferOverview>
  /** Syncs every mirror now. */
  sync: () => Promise<MirrorSync[]>
  stopMirror: (home: NodeId, template: string, node: NodeId) => Promise<MirrorSync[]>
  /** Turns detached mirror `template` on `node` into a template of its own, made from its `revision`. */
  makeIndependent: (node: NodeId, template: string, revision: number) => Promise<void>
}

/** Whether `error` is the hub refusing a start because the plan changed or another transfer runs. */
export function startConflict(error: unknown): boolean {
  return error instanceof Refused && error.status === CONFLICT
}

/** The hub's transfer routes, as the signed-in browser. */
export function transfersApi(fetch: Fetch, storage: TokenStorage): TransfersApi {
  const signed = signedIn(fetch, storage)
  const read = async (path: string, init: RequestInit = {}) => (await signed(path, init)).json()
  const post = (path: string, body: unknown) => read(path, { method: POST, headers: JSON_HEADERS, body: JSON.stringify(body) })
  const remove = (path: string) => read(path, { method: DELETE })
  const job = (id: string) => `${TRANSFERS_PATH}/${encodeURIComponent(id)}`
  const mirrors = async (body: object) => syncSchema.parse(await post(HUB_MIRRORS_PATH, body)).mirrors
  return {
    plan: async (choice) => {
      const sent: unknown = await post(PLAN_PATH, choice)
      return { plan: planSchema.parse(sent), sent }
    },
    start: async (choice, reviewed, names) => jobSchema.parse(await post(TRANSFERS_PATH, { ...choice, plan: reviewed.sent, names })),
    overview: async () => overviewSchema.parse(await read(TRANSFERS_PATH)),
    status: async (id, since, wait) => jobSchema.parse(await read(`${job(id)}?since=${since}&wait=${wait}`)),
    cancel: async (id) => jobSchema.parse(await remove(job(id))),
    cancelItem: async (id, index) => jobSchema.parse(await remove(`${job(id)}/items/${index}`)),
    abandon: async (id, index) => overviewSchema.parse(await remove(`${TRANSFERS_PATH}/settlements/${encodeURIComponent(id)}/${index}`)),
    sync: () => mirrors({ action: "sync" }),
    stopMirror: (home, template, node) => mirrors({ action: "stop", home, template, node }),
    makeIndependent: async (node, template, revision) => {
      await post(`${computersPath(node)}/${NODE_MIRRORS}`, { action: "make_independent", template, revision })
    },
  }
}

export const MOVE_TO = "Move to…"
export const COPY_TO = "Copy to…"
export const COPY_AS_NEW = "Copy as new template…"
export const CHOOSE_MACHINE = "Choose a machine"
export const READING_MACHINES = "Checking each machine…"
export const REVIEWING = "Checking what this transfer does…"
export const NO_OTHER_MACHINE = "Link another machine to move or copy computers to it."
export const REVIEW_AGAIN = "Review again"
export const CHANGED_SINCE = "Something changed since this review. Review it again before you start."
export const BACK = "Back"
export const RELAYED = "Passes through the hub between two other machines, so it may be slow."
export const KEEPS_FIREWALL = "Keeps its firewall rules."
export const COMPUTERS = "Computers"
export const TEMPLATES = "Templates"
export const INSTALLED_FIRST = "Templates installed first"
export const WILL_SKIP = "Skipped"
export const NAME_ON_TARGET = "Name on the new machine"
export const MOVES_REMOVE = "Each computer is removed from its machine once its copy is ready."
export const NEEDS_ATTENTION = "Needs attention"
export const ABANDON = "Abandon…"
export const ABANDON_TITLE = "Abandon this transfer?"
export const ABANDON_DETAIL = "Caudra stops trying to finish it. The source computer stays locked, so you can't start, change or remove it."
export const ABANDON_CONFIRM = "Abandon"
export const CANCEL_ALL = "Cancel all"
export const CANCEL_ITEM = "Cancel"
export const CLOSE = "Close"
export const DONE = "Done"
export const SYNC_NOW = "Sync now"
export const STOP_MIRRORING = "Stop mirroring"
export const MAKE_INDEPENDENT = "Make independent"
export const OPEN_HOME = "Open home"
export const DETACHED = "Detached"
export const DETACHED_DETAIL = "Its home machine no longer sends it versions. Computers keep using the ones it has. Make it independent to edit it here."
export const MIRROR_READ_ONLY = "Change this template on its home machine. Its new versions reach this mirror on their own."
export const WAITING = "Waiting"
const ARRIVING_DETAIL = "You can use it once the transfer finishes."
export const RECOVERING = "Caudra can't save this transfer's progress and keeps trying:"

const PHASE_LABELS: Record<TransferPhase, string> = {
  preparing: WAITING,
  stopping: "Stopping",
  capturing: "Capturing",
  sending: "Sending",
  verifying: "Verifying",
  registering: "Registering",
  starting: "Starting",
  removing_source: "Removing the original",
}

function counted(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? "" : "s"}`
}

function verb(mode: TransferMode): string {
  return mode === "move" ? "Move" : "Copy"
}

/** The templates a plan copies because they were chosen, rather than installed first for linked computers. */
export function chosenMirrors(plan: Pick<TransferPlan, "mirrors">): MirrorPlan[] {
  return plan.mirrors.filter((mirror) => mirror.explicit)
}

/** The computers a plan carries, apart from the templates chosen to become templates of their own there. */
export function plannedComputers(plan: Pick<TransferPlan, "items">): PlannedComputer[] {
  return plan.items.filter((item) => item.template_mode === undefined)
}

/** The templates a plan copies as templates of their own, with no link to where they came from. */
export function plannedForks(plan: Pick<TransferPlan, "items">): PlannedComputer[] {
  return plan.items.filter((item) => item.template_mode === "fork")
}

/** What the plan carries, such as "3 computers" or "2 computers and 1 template". */
function carried(plan: Pick<TransferPlan, "items" | "mirrors">): string {
  const computers = plannedComputers(plan).length
  const templates = chosenMirrors(plan).length + plannedForks(plan).length
  const parts = [computers > 0 && counted(computers, "computer"), templates > 0 && counted(templates, "template")]
  return parts.filter(Boolean).join(" and ")
}

/** The primary button of a review, such as "Move 3 computers to web-2". */
export function startLabel(plan: Pick<TransferPlan, "mode" | "items" | "mirrors">, machine: string): string {
  const what = carried(plan)
  return what === "" ? `${verb(plan.mode)} nothing` : `${verb(plan.mode)} ${what} to ${machine}`
}

export function dialogTitle(mode: TransferMode, machine: string | null): string {
  return machine === null ? `${verb(mode)} to another machine` : `${verb(mode)} to ${machine}`
}

function firewallNote(firewall: PlannedComputer["target_firewall"], machine: string): string {
  if (firewall.reason !== null) return firewall.reason
  if (firewall.destination.hub_profile !== undefined && firewall.source.kind === "profile") return `Follows hub profile ${firewall.source.name} on ${machine}.`
  return KEEPS_FIREWALL
}

/** What a computer goes through, beside its name in the review. */
export function itemNotes(item: Pick<PlannedComputer, "stops" | "restarts" | "route" | "target_firewall">, mode: TransferMode, machine: string): string[] {
  const notes: string[] = []
  if (item.restarts) notes.push(`Stops while it's copied, then runs again here and on ${machine}.`)
  else if (item.stops) notes.push(mode === "move" ? `Stops, then starts again on ${machine}.` : `Stops while it's copied.`)
  notes.push(firewallNote(item.target_firewall, machine))
  if (item.route === "relayed") notes.push(RELAYED)
  return notes
}

/** The versions and size a template mirror gets, such as "v2, v3 · 1.2 GB". */
export function mirrorNotes(mirror: Pick<MirrorPlan, "versions" | "size_bytes" | "existing">): string {
  const versions = mirror.versions.map((version) => `v${version}`).join(", ")
  if (versions === "") return mirror.existing ? "Already up to date" : "No versions to send"
  return `${mirror.existing ? "Adds " : ""}${versions} · ${formatBytes(mirror.size_bytes)}`
}

/** About how much the transfer sends, how much room it may take on the target, and how much the target has. */
export function spaceText(plan: Pick<TransferPlan, "target">, machine: string): string {
  return `Sends about ${formatBytes(plan.target.send_bytes)} and needs up to ${formatBytes(plan.target.needed_bytes)}. ${machine} has ${formatBytes(plan.target.free_bytes)} free.`
}

/** What a machine offers in the picker, such as "arm64 · 120 GB free". */
export function machineFacts(plan: Pick<TransferPlan, "target">): string {
  return `${plan.target.arch} · ${formatBytes(plan.target.free_bytes)} free`
}

/** Why nothing can go to a machine, from a plan that skipped every pick, null when something can. */
export function unusable(plan: Pick<TransferPlan, "items" | "mirrors" | "skipped">): string | null {
  if (plan.items.length > 0 || chosenMirrors(plan).length > 0) return null
  return plan.skipped[0]?.reason ?? "Nothing to send"
}

/** Why a name typed in the review cannot name a computer, null when it can: `caudra_computer::name::validate`. */
export function nameProblem(name: string): string | null {
  return COMPUTER_NAME.test(name) && !name.endsWith("-") && !RESERVED_NAMES.includes(name) ? null : NAME_RULES
}

/** The renames to send: each name the person changed from what the plan proposed. */
export function renames(plan: Pick<TransferPlan, "items" | "mirrors">, names: Readonly<Record<string, string>>): Record<string, string> {
  const proposed = new Map([...plan.items.map((item) => [item.id, item.proposed_name] as const), ...plan.mirrors.filter((mirror) => !mirror.existing).map((mirror) => [mirror.template, mirror.name] as const)])
  return Object.fromEntries(Object.entries(names).filter(([id, name]) => proposed.has(id) && proposed.get(id) !== name))
}

/** Whether `job` still runs. */
export function running(job: TransferJob | null): job is TransferJob {
  return job !== null && !job.done
}

/** The rows that are computers, not mirrors installed for them, and not skipped before the job started. */
function counting(job: TransferJob): TransferItem[] {
  return job.items.filter((item) => !item.dependency && item.result?.status !== "skipped")
}

/** The row moving bytes now, if any. */
function sending(job: TransferJob): TransferItem | undefined {
  return job.items.find((item) => item.result === null && item.phase === "sending")
}

/** How fast bytes go, such as "410 MB/s". */
export function rateText(bytesPerSecond: number): string {
  return `${formatBytes(bytesPerSecond)}/s`
}

/** The header pill of a job, such as "Moving 2 of 3 · 410 MB/s" while it runs. */
export function jobPill(job: TransferJob): string {
  const rows = counting(job)
  if (job.done) {
    const failed = rows.filter((item) => item.result?.status === "failed").length
    return failed > 0 ? `${verb(job.mode)} finished, ${failed} failed` : `${verb(job.mode)} finished`
  }
  const at = Math.min(rows.filter((item) => item.result !== null).length + 1, rows.length)
  const rate = sending(job)?.rate
  const doing = job.mode === "move" ? "Moving" : "Copying"
  return `${doing} ${at} of ${rows.length}${rate ? ` · ${rateText(rate)}` : ""}`
}

export function settlementPill(count: number): string {
  return count === 1 ? "1 transfer needs attention" : `${count} transfers need attention`
}

export function phaseLabel(item: Pick<TransferItem, "phase">): string {
  return PHASE_LABELS[item.phase]
}

/** How a finished row reads: its label, tone, and what it says beyond them. */
export function outcomeText(outcome: TransferOutcome, mode: TransferMode): { label: string; tone: PillTone; detail: string | null } {
  switch (outcome.status) {
    case "moved":
      return { label: "Moved", tone: "ok", detail: null }
    case "copied":
      return { label: mode === "move" ? "Installed" : "Copied", tone: "ok", detail: null }
    case "skipped":
      return { label: "Skipped", tone: "muted", detail: outcome.reason }
    case "failed":
      return { label: "Failed", tone: "error", detail: outcome.error }
    case "cancelled":
      return { label: "Cancelled", tone: "muted", detail: null }
  }
}

/** A row's progress for a bar: bytes while it sends, else none. */
export function bytesOf(item: TransferItem): { done: number; total: number; rate: number | null } | null {
  if (item.phase !== "sending" || item.result !== null || item.total === undefined) return null
  return { done: item.bytes ?? 0, total: item.total, rate: item.rate || null }
}

/** The title of a progress dialog, such as "Moving 3 computers to web-2". */
export function progressTitle(job: TransferJob, machine: string): string {
  const rows = counting(job).length
  if (job.done) return `${verb(job.mode)} to ${machine}`
  return `${job.mode === "move" ? "Moving" : "Copying"} ${counted(rows, "item")} to ${machine}`
}

/** How a transfer holds a computer: sending it, with the job's mode when the page shows the job, or bringing it in. */
export type TransferMark = { kind: "outgoing"; mode: TransferMode | null; to: string } | { kind: "incoming"; from: string }

/** Whether a transfer holds `computer`, so it can't start, change or be removed. */
export function fenced(computer: Pick<Computer, "lifecycle">): boolean {
  return computer.lifecycle?.pending === "export" || Boolean(computer.lifecycle?.transferring_to)
}

/** How `job`, or the fence the machine lists, holds computer `computer` of `node`, null when nothing does. A row still
 * waiting its turn holds nothing yet. A copy on the target shows from its registration until the job lets it go. */
export function transferMark(job: TransferJob | null, node: NodeId, computer: Pick<Computer, "id" | "name" | "lifecycle">): TransferMark | null {
  if (running(job)) {
    const sending = job.items.find((item) => item.node === node && item.id === computer.id && item.result === null && !item.dependency && item.phase !== "preparing")
    if (sending) return { kind: "outgoing", mode: job.mode, to: job.to }
    const arriving = job.to === node && computer.lifecycle?.pending ? job.items.find((item) => item.proposed_name === computer.name && item.result === null && !item.dependency) : undefined
    if (arriving) return { kind: "incoming", from: arriving.node }
  }
  const to = computer.lifecycle?.transferring_to
  return to ? { kind: "outgoing", mode: null, to } : null
}

/** What a computer's card says of `mark`, with `name` naming machines. */
export function markText(mark: TransferMark, name: (node: string) => string): { label: string; detail: string } {
  if (mark.kind === "incoming") return { label: `Arriving from ${name(mark.from)}…`, detail: ARRIVING_DETAIL }
  const machine = name(mark.to)
  if (mark.mode === null) return { label: `Held for ${machine}`, detail: `A transfer to ${machine} holds this computer. Wait for it to finish, or see Needs attention in the transfer.` }
  return { label: `${mark.mode === "move" ? "Moving" : "Copying"} to ${machine}…`, detail: `Its actions come back once the ${mark.mode} ends.` }
}

/** How a mirror stands, as a pill: its label, its tone, and what it says beyond them. */
export function mirrorPill(mirror: Pick<TemplateMirror, "status" | "synced" | "stopping">): { label: string; tone: PillTone; detail: string | null } {
  if (mirror.stopping) return { label: "Stopping", tone: "muted", detail: null }
  const { status } = mirror
  if (status === "synced") return { label: mirror.synced === null ? "Synced" : `Synced v${mirror.synced}`, tone: "ok", detail: null }
  if (status === "syncing") return { label: "Syncing", tone: "busy", detail: null }
  if (status === "offline") return { label: "Offline", tone: "warn", detail: null }
  const { error } = status.failed
  return error.includes(NOT_ALLOWED) ? { label: "Not allowed", tone: "warn", detail: error } : { label: "Failed", tone: "error", detail: error }
}

export function homeText(machine: string): string {
  return `Home: ${machine}`
}

export function mirroredOn(machines: readonly string[]): string {
  return `Mirrored on ${machines.join(", ")}`
}

export function mirrorOf(name: string, machine: string): string {
  return `Mirror of ${name} on ${machine}`
}

/** The home of a mirror that `holder` keeps, as `name` names a node with its recorded label. A mirror's home is never
 * the machine that keeps it, so a home naming `holder` was named by another hub, and only its label still says which. */
export function mirrorHome(holder: string, mirror: { home_node: string; home_label?: string }, name: (node: string, recorded?: string) => string): string {
  return mirror.home_node === holder && mirror.home_label ? mirror.home_label : name(mirror.home_node, mirror.home_label)
}

export function stopMirrorTitle(name: string, machine: string): string {
  return `Stop mirroring ${name} to ${machine}?`
}

export function stopMirrorDetail(machine: string): string {
  return `New versions stop reaching ${machine}. The versions it holds stay, and its linked computers keep running.`
}

