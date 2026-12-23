import { z } from "zod"

import { computersPath } from "@/computers/api"
import { Refused, signedIn } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import type { PillTone } from "@/lib/state-tone"
import type { Fetch, TokenStorage } from "@/store/shell"

const POST = "POST"
const JSON_HEADERS = { "Content-Type": "application/json" }
export const UPDATES_ROUTE = "_updates"
/** What an older node answers for the update route, which it reads as a computer's name. */
const NOT_FOUND = 404
const NO_UPDATE_ROUTE = new Set([NOT_FOUND, 405])
/** What a node answers a start while another update runs: `RUNNING` in `caudra-serve/src/computers/updates.rs`. */
const CONFLICT = 409
/** How much of a log a page keeps, as much as its node does: `MAX_BYTES` in `caudra-serve/src/computers/update_log.rs`. */
export const MAX_LOG_CHARS = 1024 * 1024
/** The update protocol this page speaks: `PROTOCOL` in `caudra-serve/src/computers/updates.rs`. */
export const UPDATE_PROTOCOL = 1

const targetSchema = z.object({
  id: z.string(),
  name: z.string(),
  /** A template's draft, whose upgrade becomes the template's next version. */
  template: z.boolean(),
  running: z.boolean(),
  /** The linked computers chosen that get this template's update. */
  linked: z.array(z.string()),
})
const skipSchema = z.object({ name: z.string(), reason: z.string() })
/** How the build in a computer that runs Caudra compares with the one its hub needs: `NodeBuild` in
 * `caudra-computer/src/registry/nodes.rs`. */
const nodeTargetSchema = z.object({ id: z.string(), name: z.string(), running: z.boolean(), build: z.enum(["current", "ready", "repair", "missing", "other_hub"]) })
const nodeResultSchema = z.discriminatedUnion("result", [
  z.object({ result: z.literal("up_to_date") }),
  z.object({ result: z.literal("cancelled") }),
  z.object({ result: z.literal("restarted") }),
  z.object({ result: z.literal("staged") }),
  z.object({ result: z.literal("skipped"), reason: z.string() }),
  z.object({ result: z.literal("failed"), error: z.string() }),
])
/** Older machines, whose computers run no Caudra, name none. */
const planNodesSchema = z.array(nodeTargetSchema).default([])
const planSchema = z.object({ targets: z.array(targetSchema), skipped: z.array(skipSchema), nodes: planNodesSchema })
export const UPDATE_PHASES = ["waiting", "starting", "upgrading", "stopping", "sealing", "previewing", "publishing"] as const
/** How one computer's update goes: `UpdateProgress` in `caudra-computer/src/registry/update.rs`. */
const progressSchema = z.object({
  phase: z.enum(UPDATE_PHASES),
  /** The last line the upgrade wrote. */
  line: z.string().nullable(),
})
/** What one computer's update came to: `UpdateResult` in `caudra-computer/src/registry/update.rs`. */
const resultSchema = z.discriminatedUnion("result", [
  z.object({ result: z.literal("updated") }),
  z.object({ result: z.literal("up_to_date") }),
  z.object({ result: z.literal("published"), version: z.number() }),
  z.object({ result: z.literal("unpublished") }),
  z.object({ result: z.literal("skipped"), reason: z.string() }),
  z.object({ result: z.literal("failed"), error: z.string() }),
  z.object({ result: z.literal("cancelled") }),
])
/** A linked computer that follows a template an update published. */
const followerSchema = z.object({ id: z.string(), name: z.string(), boot: z.number(), running: z.boolean() })
const itemSchema = z.object({
  target: targetSchema,
  progress: progressSchema.nullable(),
  result: resultSchema.nullable(),
  /** What the update left undone, whatever its result. Older nodes name none. */
  warning: z.string().nullish(),
  /** The followers the node restarted itself, when the job asked it to. */
  restarted: z.array(z.object({ name: z.string(), error: z.string().nullable() })),
  /** Once its template published a version, the linked computers that follow it. */
  followers: z.array(followerSchema),
})
const jobSchema = z.object({
  protocol: z.literal(UPDATE_PROTOCOL),
  job: z.number(),
  finished: z.boolean(),
  /** Whether the node keeps what each update printed. Older nodes tell only the last line. */
  logs: z.boolean().default(false),
  items: z.array(itemSchema),
  skipped: z.array(skipSchema),
  nodes: z.array(z.object({ target: nodeTargetSchema, result: nodeResultSchema.nullable() })).default([]),
})
const jobsSchema = z.object({ jobs: z.array(jobSchema) })
const refusalSchema = z.object({ error: z.string(), reason: z.string() })
/** Part of what an update printed. Offsets count every byte from its start, dropped ones included. */
const logPartSchema = z.object({ from: z.number(), next: z.number(), end: z.number(), text: z.string() })
const restartedSchema = z.object({ results: z.array(z.object({ id: z.string(), error: z.string().nullable() })) })

/** Why a machine gave no answer to an update across machines. */
const silentSchema = z.object({ node: z.string(), error: z.string() })
/** A linked computer on any machine that follows a template the update publishes. */
const fleetFollowerSchema = z.object({ node: z.string(), id: z.string(), name: z.string(), boot: z.number(), running: z.boolean() })
const fleetPlanSchema = z.object({
  machines: z.array(z.union([planSchema.extend({ node: z.string() }), silentSchema])),
  followers: z.array(fleetFollowerSchema),
  /** The machines with followers that did not answer. */
  unavailable: z.array(z.object({ node: z.string(), error: z.string() })),
})
const fleetStartSchema = z.object({ machines: z.array(z.union([jobSchema.extend({ node: z.string() }), silentSchema])) })

export type UpdateTarget = z.infer<typeof targetSchema>
export type FleetPlan = z.infer<typeof fleetPlanSchema>
export type FleetMachinePlan = FleetPlan["machines"][number]
export type FleetFollower = z.infer<typeof fleetFollowerSchema>
export type FleetStart = z.infer<typeof fleetStartSchema>["machines"]
export type NodeUpdateTarget = z.infer<typeof nodeTargetSchema>
export type NodeUpdateResult = z.infer<typeof nodeResultSchema>
export type UpdateSkip = z.infer<typeof skipSchema>
export type UpdatePlan = z.infer<typeof planSchema>
export type UpdatePhase = (typeof UPDATE_PHASES)[number]
export type UpdateResult = z.infer<typeof resultSchema>
export type UpdateFollower = z.infer<typeof followerSchema>
export type UpdateItem = z.infer<typeof itemSchema>
export type UpdateJob = z.infer<typeof jobSchema>
export type UpdateLogPart = z.infer<typeof logPartSchema>
export type RestartResult = z.infer<typeof restartedSchema>["results"][number]

/** What a page has read of an update's log. */
export interface UpdateLog {
  text: string
  /** Whether the node dropped earlier lines, because the log grew past its limit. */
  cut: boolean
  /** Whether the last read failed. */
  failed: boolean
}

/** A computer to restart, as long as it still runs boot `boot`. */
export interface RestartTarget {
  id: string
  boot: number
}

export interface UpdatesApi {
  /** What updating computers `names`, else every computer, would upgrade and skip, changing nothing. */
  plan: (names: string[] | null) => Promise<UpdatePlan>
  start: (names: string[] | null) => Promise<UpdateJob>
  /** The jobs the node runs and those that ended in the last minutes. */
  list: () => Promise<UpdateJob[]>
  /** Job `job` as it stands, cancelling it first when `cancel`. */
  status: (job: number, cancel: boolean) => Promise<UpdateJob>
  /** What the latest update of computer `id` printed from offset `after` on. */
  log: (id: string, after: number) => Promise<UpdateLogPart>
  restart: (targets: RestartTarget[]) => Promise<RestartResult[]>
}

export const UPDATE = "Update"
export const UPDATE_ALL = "Update all"
export const UPDATING = "Updating…"
export const NO_UPDATE_ROUTE_TEXT = "Update Caudra on this machine to update its computers."
export const UPDATE_DETAIL = "Caudra upgrades the system packages and tools of each computer, a few at a time."
export const READING_PLAN = "Checking what to update…"
export const NOTHING_TO_UPDATE = "None of these computers can be updated."
export const WILL_UPDATE = "To update"
export const NODES = "Caudra in computers"
export const NODES_DETAIL = "Updated after the packages. A running computer keeps running while its Caudra restarts."
export const WILL_SKIP = "Skipped"
export const TEMPLATE = "Template"
export const STOPPED_NOTE = "Stopped. Starts for the update, then stops again."
export const RUNNING_DRAFT_NOTE = "Running, so it gets the upgrade but publishes no version. Stop it first to publish one."
export const CANCEL_UPDATE = "Cancel update"
export const HIDE = "Close"
export const DONE = "Done"
export const SHOW = "Show"
export const DISMISS = "Dismiss"
export const SHOW_LOG = "Show log"
export const HIDE_LOG = "Hide log"
export const LOG_EMPTY = "Nothing printed."
export const LOG_CUT = "The log grew too long, so its first lines are gone."
export const LOG_FAILED = "Can't read the log right now."
export const EMPTY_LOG: UpdateLog = { text: "", cut: false, failed: false }
export const WAITING = "Waiting"
export const UPDATE_GONE = "This update is no longer listed, so its results are gone."
export const RESTART_SELECTED = "Restart selected"
export const RESTARTED = "Restarted"
export const RESTARTING = "Restarting…"
export const RESTART_DETAIL = "They keep running the old version until they restart. A restart ends their programs. Files in /home stay."
export const RUNNING = "Running"
export const STOPPED = "Stopped"
export const STOPPED_FOLLOWER = "Gets the new version at its next start."
const UNPUBLISHED_DETAIL = "The draft was running, so it kept the upgrade but no version was published."
export const PHASE_LABELS: Record<UpdatePhase, string> = {
  waiting: WAITING,
  starting: "Starting",
  upgrading: "Upgrading",
  stopping: "Stopping",
  sealing: "Sealing",
  previewing: "Testing",
  publishing: "Publishing",
}

/** `log` with `part`, which a read from offset `after` answered. A part that starts elsewhere replaces it: its node
 * dropped what came before. */
export function appendLog(log: UpdateLog, part: UpdateLogPart, after: number): UpdateLog {
  const follows = part.from === after
  const text = follows ? log.text + part.text : part.text
  const cut = follows ? log.cut : part.from > 0
  if (text.length <= MAX_LOG_CHARS) return { text, cut, failed: false }
  return { text: text.slice(text.indexOf("\n", text.length - MAX_LOG_CHARS / 2) + 1), cut: true, failed: false }
}

export function logLabel(name: string): string {
  return `Update log of ${name}`
}

export function updatesPath(node: NodeId): string {
  return `${computersPath(node)}/${UPDATES_ROUTE}`
}

/** Whether `error` is how a node too old to update computers answers their route: without a refusal of its own. */
export function outdatedUpdates(error: unknown): boolean {
  return error instanceof Refused && NO_UPDATE_ROUTE.has(error.status) && !refusalSchema.safeParse(error.details).success
}

/** Whether `error` says the node no longer lists the job, as after it restarted. */
export function jobGone(error: unknown): boolean {
  return error instanceof Refused && error.status === NOT_FOUND && refusalSchema.safeParse(error.details).success
}

/** Whether `error` is how a node refuses a start while another update runs. */
export function updateRunning(error: unknown): boolean {
  return error instanceof Refused && error.status === CONFLICT
}

/** `node`'s update route, as the signed-in browser. */
export function updatesApi(fetch: Fetch, storage: TokenStorage, node: NodeId): UpdatesApi {
  const signed = signedIn(fetch, storage)
  const path = updatesPath(node)
  const send = async (body: object) => (await signed(path, { method: POST, headers: JSON_HEADERS, body: JSON.stringify({ protocol: UPDATE_PROTOCOL, ...body }) })).json()
  const named = (names: string[] | null) => (names === null ? {} : { names })
  return {
    plan: async (names) => planSchema.parse(await send({ action: "plan", ...named(names) })),
    start: async (names) => jobSchema.parse(await send({ action: "start", ...named(names) })),
    list: async () => jobsSchema.parse(await send({ action: "list" })).jobs,
    status: async (job, cancel) => jobSchema.parse(await send({ action: cancel ? "cancel" : "status", job })),
    log: async (id, after) => logPartSchema.parse(await send({ action: "log", id, after })),
    restart: async (targets) => restartedSchema.parse(await send({ action: "restart", targets })).results,
  }
}

/** A computer an update across machines names. */
export interface FleetPick {
  node: NodeId
  id: string
}

export interface FleetUpdatesApi {
  /** What updating `items` does on each machine that owns their drafts, and every follower they reach. */
  plan: (items: FleetPick[]) => Promise<FleetPlan>
  /** Starts the update on each machine, restarting `followers` onto the new versions, or none when null. */
  start: (items: FleetPick[], followers: FleetFollower[] | null) => Promise<FleetStart>
}

/** The hub's update route for computers on many machines: `UPDATES` in `caudra-serve/src/computers/transfers.rs`. */
export const FLEET_UPDATES_PATH = "/api/computers/_updates"

export function fleetUpdatesApi(fetch: Fetch, storage: TokenStorage): FleetUpdatesApi {
  const signed = signedIn(fetch, storage)
  const send = async (body: object) => (await signed(FLEET_UPDATES_PATH, { method: POST, headers: JSON_HEADERS, body: JSON.stringify(body) })).json()
  return {
    plan: async (items) => fleetPlanSchema.parse(await send({ action: "plan", items })),
    start: async (items, followers) =>
      fleetStartSchema.parse(await send({ action: "start", items, restart_followers: followers !== null, followers: (followers ?? []).map(({ node, id, boot }) => ({ node, id, boot })) })).machines,
  }
}

/** Whether a machine gave no answer of its own, only why. */
export function silent<T extends object>(machine: T): machine is Extract<T, { error: string }> {
  return "error" in machine
}

export function fleetUpdateTitle(machines: number): string {
  return `Update computers on ${machines} machines`
}

export const FOLLOWERS_ACROSS = "Restart linked computers onto the new versions"
export const FOLLOWERS_ACROSS_DETAIL = "Choose running computers that follow these templates, on any machine. Each restarts once its machine has the new version. A restart ends their programs. Files in /home stay."

export function unavailableText(machine: string, error: string): string {
  return `Can't check ${machine} for linked computers: ${error}`
}

/** The job a page that opens shows: the one still running, if any. */
export function runningJob(jobs: readonly UpdateJob[]): UpdateJob | null {
  return jobs.find((job) => !job.finished) ?? null
}

/** Whether computer `id` waits for or goes through an update of `job` now. */
export function isUpdating(job: UpdateJob | null | undefined, id: string): boolean {
  return job?.finished === false && job.items.some((item) => item.target.id === id && item.result === null)
}

function names(list: readonly string[]): string {
  return list.join(", ")
}

/** What the plan says of a target beside its name. */
export function targetNotes(target: UpdateTarget): string[] {
  const notes: string[] = []
  if (target.template) notes.push(target.linked.length > 0 ? `Publishes a new version. Linked: ${names(target.linked)}` : "Publishes a new version.")
  if (!target.running) notes.push(STOPPED_NOTE)
  else if (target.template) notes.push(RUNNING_DRAFT_NOTE)
  return notes
}

function computers(count: number): string {
  return count === 1 ? "1 computer" : `${count} computers`
}

/** Whether an update has anything to do. */
export function planStarts(plan: UpdatePlan): boolean {
  return plan.targets.length > 0 || plan.nodes.some((node) => node.build === "ready" || node.build === "repair")
}

/** What an update does with Caudra in a computer. */
export function nodeNote(node: NodeUpdateTarget): string {
  switch (node.build) {
    case "current":
      return "Up to date."
    case "ready":
      return node.running ? "Gets this machine's build. Only Caudra restarts." : "Gets this machine's build at its next start."
    case "repair":
      return "Its last restart was never confirmed, so it is installed again."
    case "missing":
      return "This machine has no matching build yet. Download it on the computer's Sessions tab."
    case "other_hub":
      return "It belongs to the hub on another machine. Update it from there."
  }
}

/** How the update of Caudra in a computer reads, null while it waits. */
export function nodeResultText(result: NodeUpdateResult | null): { label: string; tone: PillTone; detail: string | null } {
  if (result === null) return { label: WAITING, tone: "muted", detail: null }
  switch (result.result) {
    case "restarted":
      return { label: "Updated", tone: "ok", detail: null }
    case "staged":
      return { label: "Ready", tone: "ok", detail: "Installed when the computer next starts." }
    default:
      return resultText(result)
  }
}

/** What a plan comes to in one line, such as "Updates 3 computers, 1 of them a template. Skips 1." */
export function planSummary(plan: UpdatePlan): string {
  const count = plan.targets.length
  const templates = plan.targets.filter((target) => target.template).length
  const which = templates === 0 ? "" : count === 1 ? ", a template" : `, ${templates} of them ${templates === 1 ? "a template" : "templates"}`
  const updates = count === 0 ? (planStarts(plan) ? "Updates no system packages." : "Updates nothing.") : `Updates ${computers(count)}${which}.`
  return plan.skipped.length === 0 ? updates : `${updates} Skips ${plan.skipped.length}.`
}

export function startLabel(count: number): string {
  return count === 0 ? UPDATE : `Update ${computers(count)}`
}

export function updateTitle(machine: string | null): string {
  return machine === null ? "Update computers" : `Update computers on ${machine}`
}

/** How a result reads: its label and tone, and what it says beyond them. */
export function resultText(result: UpdateResult): { label: string; tone: PillTone; detail: string | null } {
  switch (result.result) {
    case "updated":
      return { label: "Updated", tone: "ok", detail: null }
    case "up_to_date":
      return { label: "Up to date", tone: "muted", detail: null }
    case "published":
      return { label: `Published v${result.version}`, tone: "ok", detail: null }
    case "unpublished":
      return { label: "Not published", tone: "warn", detail: UNPUBLISHED_DETAIL }
    case "skipped":
      return { label: "Skipped", tone: "muted", detail: result.reason }
    case "failed":
      return { label: "Failed", tone: "error", detail: result.error }
    case "cancelled":
      return { label: "Cancelled", tone: "muted", detail: null }
  }
}

/** How far `job` got, such as "2 of 3 done". */
export function jobProgress(job: UpdateJob): string {
  const steps = [...job.items, ...job.nodes]
  return `${steps.filter((step) => step.result !== null).length} of ${steps.length} done`
}

/** What `job`'s items came to, such as "2 updated, 1 failed". */
export function jobSummary(job: UpdateJob): string {
  const counts = new Map<string, number>()
  for (const item of job.items) {
    const label = item.result === null ? WAITING : resultText(item.result).label
    counts.set(label, (counts.get(label) ?? 0) + 1)
  }
  const nodes = job.nodes.filter(({ result }) => result?.result === "restarted" || result?.result === "staged").length
  const failed = job.nodes.filter(({ result }) => result?.result === "failed").length
  const parts = [...counts].map(([label, count]) => `${count} ${label.toLowerCase()}`)
  if (nodes > 0) parts.push(`Caudra updated in ${computers(nodes)}`)
  if (failed > 0) parts.push(`Caudra not updated in ${computers(failed)}`)
  return parts.join(", ") || "Nothing updated"
}

export function jobBanner(job: UpdateJob): string {
  return job.finished ? `Update finished: ${jobSummary(job)}.` : `Updating ${computers(new Set([...job.items, ...job.nodes].map(({ target }) => target.id)).size)}, ${jobProgress(job)}.`
}

/** The items whose template published a version that linked computers follow, which may restart onto it. */
export function restartable(job: UpdateJob): UpdateItem[] {
  return job.finished ? job.items.filter((item) => item.result?.result === "published" && item.followers.length > 0) : []
}

export function followersTitle(template: string, version: number): string {
  return `Restart computers linked to ${template} onto v${version}`
}

/** The followers chosen that can restart: only those running, each fenced to the boot the page saw. */
export function restartTargets(followers: readonly UpdateFollower[], chosen: ReadonlySet<string>): RestartTarget[] {
  return followers.filter((follower) => follower.running && chosen.has(follower.id)).map(({ id, boot }) => ({ id, boot }))
}

export function restartLabel(name: string): string {
  return `Restart ${name}`
}
