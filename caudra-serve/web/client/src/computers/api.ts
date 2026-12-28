import { z } from "zod"

import type { FirewallPolicy } from "@/computers/firewall"
import { Refused, signedIn } from "@/lib/api"
import { nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"
import type { SpaceId } from "@/spaces/api"
import type { Fetch, TokenStorage } from "@/store/shell"
import type { TerminalInfo } from "@/terminal/api"

const POST = "POST"
const DELETE = "DELETE"
const JSON_HEADERS = { "Content-Type": "application/json" }
const NOT_FOUND = 404
/** What an older node answers for the templates route, which it reads as a computer's name. */
const NO_TEMPLATE_ROUTE = new Set([400, NOT_FOUND, 405])
const TEMPLATES = "_templates"
const LAUNCHES = "_launches"
const INITIAL_HOME = "_initial_home"
/** The refusal reason for a node whose Caudra predates a requested feature. */
export const OUTDATED = "outdated"
const NO_SIZE_ROUTES = "this machine's Caudra cannot change a computer's size"
const NO_ARCHIVE_ROUTE = "update Caudra on this machine to load an image archive"
/** The refusal reason of a node that runs no computers. */
export const UNAVAILABLE = "unavailable"
/** What the server says when it runs no computers: `UNAVAILABLE_MESSAGE` in `caudra-serve/src/computers/unavailable.rs`. */
const NO_COMPUTERS_HERE = "this server runs no computers"

export const COMPUTER_STATES = ["creating", "starting", "running", "paused", "stopped", "crashed", "missing"] as const
const stateSchema = z.enum(COMPUTER_STATES)
export const TRANSFER_PHASES = ["preparing", "downloading", "reading", "unpacking", "starting"] as const
/** How a create or a download under way goes: `progress.rs` in `caudra-computer`. */
export const progressSchema = z.object({
  phase: z.enum(TRANSFER_PHASES),
  done_bytes: z.number(),
  total_bytes: z.number().nullable(),
  /** Smoothed over the last few seconds, null until measured. */
  bytes_per_second: z.number().nullable(),
  /** Only with a total and a rate, once the phase was measured long enough. */
  seconds_left: z.number().nullable(),
  layers: z.object({ done: z.number(), count: z.number() }).optional(),
  /** The file name of the archive the image loads from. */
  archive: z.string().optional(),
})
const availabilitySchema = z.enum(["local", "download", "unavailable"])
const networkSchema = z.enum(["public", "none"])
export const ADMIN_ACCESS_VALUES = ["allowed", "restricted"] as const
/** Whether programs that run as a computer's user may become root: `AdminAccess` in
 * `caudra-computer/src/registry/admin.rs`. */
const adminSchema = z.enum(ADMIN_ACCESS_VALUES)
const desktopSchema = z.discriminatedUnion("state", [
  z.object({ state: z.literal("starting") }),
  z.object({ state: z.literal("ready") }),
  z.object({ state: z.literal("failed"), reason: z.string() }),
])
/** A computer's CPUs, memory and disk: `Size` in `caudra-computer/src/backend.rs`. */
const sizeSchema = z.object({ cpus: z.number(), memory_mib: z.number(), disk_gib: z.number() })
export const SIZE_FIELDS = ["cpus", "memory_mib", "disk_gib"] as const
const sizeFieldSchema = z.enum(SIZE_FIELDS)
/** When a change reaches a running computer: `ResizeEffect` in `caudra-computer/src/backend.rs`. */
const effectSchema = z.enum(["now", "after_restart", "next_start"])
const sizePlanSchema = z.object({
  /** The size its next start takes now. */
  size: sizeSchema,
  revision: z.number(),
  running: z.boolean(),
  effects: z.array(z.object({ field: sizeFieldSchema, effect: effectSchema })),
  /** Why the change cannot be made as asked. */
  conflicts: z.array(z.string()),
  machine: z.object({ cpus: z.number(), memory_mib: z.number() }).nullable(),
  /** What the machine's other running computers use. */
  in_use: z.object({ cpus: z.number(), memory_mib: z.number() }),
  limits: sizeSchema,
  /** What a restart now would interrupt. */
  interrupts: z.object({
    terminals: z.number(),
    desktop: z.boolean(),
    session: z.object({ id: z.string(), title: z.string().nullable() }).nullable(),
  }),
})

export const COMPUTER_KINDS = ["draft", "independent", "disposable", "linked"] as const
/** How a computer persists, and the template it comes from: `Lifecycle` in `caudra-storage/src/computers/lifecycle.rs`. */
const lifecycleSchema = z.object({
  kind: z.enum(COMPUTER_KINDS),
  /** The template a draft edits or a linked computer follows, null for a preview, whose `system` names it. */
  template: z.string().nullable(),
  /** The version a linked computer stays on, null while it follows the template. */
  pinned: z.number().nullable(),
  /** The system version it booted, while it runs one. */
  system: z.number().nullable(),
  /** Counts its boots, which fence an action to the boot it was asked for. */
  boot: z.number(),
  revision: z.number(),
  /** The operation that did not finish yet. */
  pending: z.string().nullable(),
  /** The machine a transfer sends it to, while one holds it. */
  transferring_to: z.string().nullish(),
  /** When a disposable computer ends. */
  deadline_ms: z.number().nullable(),
  /** Whether a disposable computer runs one foreground task and ends with it. */
  task: z.boolean().optional(),
  preview: z.boolean().optional(),
  /** The copy that did not finish, which retrying or discarding settles. */
  pending_clone: z.object({ clone: z.string(), name: z.string() }).nullish(),
})

export const computerSchema = z.object({
  name: z.string(),
  id: z.string(),
  /** The catalog id or OCI reference it was created from. */
  image: z.string(),
  image_id: z.string().nullable(),
  image_digest: z.string().nullable(),
  /** `missing` when the backend lost the computer's VM. */
  state: stateSchema,
  /** While the server creates it, how that goes. */
  progress: progressSchema.optional(),
  /** The size it runs with, or starts with when stopped. */
  cpus: z.number(),
  memory_mib: z.number(),
  disk_gib: z.number(),
  /** The size saved for its next start, while it runs with another. */
  next_start: sizeSchema.nullable().optional(),
  /** Counts the changes of its size, so a change made from an older one is refused. */
  revision: z.number().optional(),
  network: z.union([networkSchema, z.literal("managed")]),
  project: z.string().nullable(),
  created_by: z.string(),
  created_ms: z.number(),
  used_ms: z.number(),
  capabilities: z.object({
    desktop: z.boolean(),
    a11y: z.boolean(),
    user: z.string().nullable(),
    /** The memory its image recommends: its own label, else the catalog's. Older nodes name none. */
    recommended_memory_mib: z.number().optional(),
  }),
  /** How the desktop of a running desktop computer stands, when this server booted it. */
  desktop: desktopSchema.optional(),
  /** The size of its private `/home` disk, when it has one. Older nodes name none. */
  home_gib: z.number().nullish(),
  /** Older nodes, whose computers are all independent, name none. */
  lifecycle: lifecycleSchema.nullish(),
  /** Older nodes, which cannot restrict it, name none. */
  admin: adminSchema.optional(),
}).transform(({ next_start, revision, capabilities, ...computer }) => ({
  ...computer,
  next_start: next_start ?? null,
  revision: revision ?? 0,
  capabilities: { ...capabilities, ...(revision === undefined || next_start === undefined ? { resize: false } : {}) },
}))
const imageSchema = z.object({
  id: z.string(),
  ref: z.string(),
  digest: z.string().nullable(),
  title: z.string().nullable(),
  description: z.string().nullable(),
  desktop: z.boolean(),
  arch: z.array(z.string()),
  size_bytes: z.number().nullable(),
  /** The memory a computer from it needs to run well, known before the image is pulled. */
  recommended_memory_mib: z.number().optional(),
  /** Older nodes try to pull a missing image on create and do not report what is cached. */
  availability: availabilitySchema.default("download"),
  /** The digest of the copy on this machine, only when a template can start from it. */
  local_digest: z.string().optional(),
})
const failedCreateSchema = z.object({
  /** Names this failure alone, which dismissing it names. Older nodes name none. */
  id: z.string().optional(),
  name: z.string(),
  image: z.string(),
  /** The file name of the archive the image was to load from. */
  archive: z.string().optional(),
  /** The space it was to belong to, General when absent. */
  space: z.string().optional(),
  error: z.string(),
  /** Whether it downloaded any of the image, which trying again keeps. */
  downloaded: z.boolean(),
})
const runtimeSchema = z.object({
  installed: z.boolean(),
  default_network: networkSchema.optional(),
  /** The memory a create that names none gets. Older nodes leave it out. */
  /** Where the kernel a consent downloads comes from, while it is missing. */
  download: z.string().optional(),
  install: z.discriminatedUnion("state", [
    z.object({ state: z.literal("idle") }),
    z.object({
      state: z.literal("downloading"),
      progress: progressSchema.default({ phase: "downloading", done_bytes: 0, total_bytes: null, bytes_per_second: null, seconds_left: null }),
    }),
    z.object({ state: z.literal("failed"), error: z.string() }),
  ]),
  /** Creates that failed after their computer was listed, until tried again or removed. */
  failed: z.array(failedCreateSchema).default([]),
})
const archiveSchema = z.object({
  size_bytes: z.number(),
  references: z.array(z.string()),
  title: z.string().optional(),
  /** Its memory label, else the catalog image's recommendation. */
  recommended_memory_mib: z.number().optional(),
  /** The catalog image from the same repository. */
  image_id: z.string().optional(),
})
const logsSchema = z.object({ output: z.string(), truncated: z.boolean() })
const terminalSchema = z.object({ id: z.number(), cwd: z.string(), command: z.string().nullable(), exited: z.boolean(), computer: z.string() })
const refusalSchema = z.object({ error: z.string(), reason: z.string() })
/** The template protocol this page speaks: `TEMPLATE_PROTOCOL` in `caudra-computer/src/registry/templates/actions.rs`. */
export const TEMPLATE_PROTOCOL = 1
export const SYSTEM_STATES = ["candidate", "tested", "published", "stale", "retired"] as const
const systemSchema = z.object({
  id: z.number(),
  template: z.string(),
  /** Its version number once published. */
  version: z.number().nullable(),
  state: z.enum(SYSTEM_STATES),
  /** The system it was sealed after. */
  parent: z.number().nullable(),
  size_bytes: z.number(),
  notes: z.string(),
  sealed_ms: z.number(),
  published_ms: z.number().nullable(),
  /** The computers that need it, as people name them. */
  references: z.array(z.string()),
  /** What computers that start from it get, null when the node could not read it. Older nodes name none. */
  admin: adminSchema.nullish(),
})
/** Where a template's versions come from: `TemplateSource` in `caudra-storage/src/computers/mirrors.rs`. A mirror keeps the
 * versions of a template on another machine, and a detached one lost that machine. `home_label` names that machine as it
 * was when the hub last installed a version; older nodes send none. */
const templateSourceSchema = z.union([
  z.literal("local"),
  z.literal("detached"),
  z.object({ mirror: z.object({ home_node: z.string(), home_template_id: z.string(), home_label: z.string().optional() }) }),
])
/** How a mirror of a template on another machine stands: `MirrorStatus` in `caudra-storage/src/computers/mirrors.rs`. */
const mirrorStatusSchema = z.union([z.enum(["synced", "syncing", "offline"]), z.object({ failed: z.object({ error: z.string() }) })])
const mirrorSchema = z.object({
  node: z.string(),
  versions: z.array(z.number()),
  /** The newest version the mirror holds. */
  synced: z.number().nullable(),
  status: mirrorStatusSchema,
  stopping: z.boolean(),
})
const templateSchema = z.object({
  /** The ID of its draft computer. */
  id: z.string(),
  name: z.string(),
  /** The version computers that follow it start from next. */
  current: z.number().nullable(),
  /** Counts its changes, so a change made from an older one is refused. */
  revision: z.number(),
  created_ms: z.number(),
  systems: z.array(systemSchema),
  source: templateSourceSchema.default("local"),
  /** The machines that keep a mirror of it, on its home machine. */
  mirrors: z.array(mirrorSchema).default([]),
})
const templatesSchema = z.object({
  protocol: z.literal(TEMPLATE_PROTOCOL),
  supported: z.boolean(),
  /** The launch protocol the node speaks, absent on one that starts no disposable or clone. */
  launches: z.number().optional(),
  initial_home: z.number().optional(),
  /** The admin protocol the node speaks, absent on one that cannot restrict administrator access. */
  admin: z.number().optional(),
  templates: z.array(templateSchema),
})
/** The launch protocol this page speaks: `PROTOCOL` in `caudra-serve/src/computers/launches.rs`. */
export const LAUNCH_PROTOCOL = 1
export const INITIAL_HOME_PROTOCOL = 1
/** The admin protocol this page speaks: `ADMIN_PROTOCOL` in `caudra-computer/src/registry/templates/actions.rs`. */
export const ADMIN_PROTOCOL = 1
const launchAnswerSchema = z.object({ computer: computerSchema.optional() })
/** A foreground task's output so far: `Job::view` in `caudra-serve/src/computers/launches.rs`. */
const taskSchema = z.object({
  /** The end of what it wrote, without terminal control sequences. */
  output: z.string(),
  truncated: z.boolean(),
  finished: z.boolean(),
  /** Its exit status, once it exited. */
  code: z.number().nullable(),
  /** Why it ended without an exit status. */
  error: z.string().nullable(),
})
const exportSchema = z.object({ data: z.string() })
const templateAnswerSchema = z.object({
  computer: computerSchema.optional(),
  system: z.number().optional(),
  version: z.number().optional(),
  revision: z.number().optional(),
})

export type ComputerState = z.infer<typeof stateSchema>
export type ComputerNetwork = z.infer<typeof networkSchema>
export type AdminAccess = z.infer<typeof adminSchema>
export type Computer = z.infer<typeof computerSchema>
export type ComputerImage = z.infer<typeof imageSchema>
export type ImageAvailability = z.infer<typeof availabilitySchema>
export type TransferPhase = z.infer<typeof progressSchema>["phase"]
export type TransferProgress = z.infer<typeof progressSchema>
export type FailedCreate = z.infer<typeof failedCreateSchema>
export type ImageArchive = z.infer<typeof archiveSchema>
export type RuntimeStatus = z.infer<typeof runtimeSchema>
export type ComputerLogs = z.infer<typeof logsSchema>
export type ComputerSize = z.infer<typeof sizeSchema>
export type SizeField = z.infer<typeof sizeFieldSchema>
export type ResizeEffect = z.infer<typeof effectSchema>
export type SizePlan = z.infer<typeof sizePlanSchema>
export type SizeInterrupts = SizePlan["interrupts"]
export type ComputerKind = (typeof COMPUTER_KINDS)[number]
export type Lifecycle = z.infer<typeof lifecycleSchema>
export type TemplateSystem = z.infer<typeof systemSchema>
export type SystemState = TemplateSystem["state"]
export type Template = z.infer<typeof templateSchema>
export type TemplateSource = Template["source"]
export type TemplateMirror = z.infer<typeof mirrorSchema>
export type TemplateAnswer = z.infer<typeof templateAnswerSchema>

export type TaskOutput = z.infer<typeof taskSchema>

/** What a node says of templates: its Caudra predates them, its runtime cannot make them, or the ones it has, whether
 * it starts disposables and clones in this page's launch protocol, and whether it restricts administrator access. */
export type TemplateCatalog = { state: "outdated" } | { state: "unsupported" } | { state: "ready"; templates: Template[]; launches: boolean; initialHome: boolean; admin: boolean }

/** The computer and boot an action was asked for, which the node refuses once it booted again or another took the name. */
export interface Fence {
  id: string
  boot: number
}

/** The space a new computer goes to: General when left out, and for a copy the space of its original. */
interface Homed {
  space?: SpaceId
}

/** A template's size and its `/home` disk, which the draft or the linked computer gets. */
export interface TemplateSize {
  size: ComputerSize
  home_gib: number
}

/** A change to the templates of a node. Each but `pin` and `admin` is made from the template's `revision`, and `pin` from
 * the linked computer's lifecycle revision. `admin` sets the administrator access of a draft, or of an independent
 * computer while it is stopped. */
export type TemplateAction =
  | ({ action: "draft"; name: string; image: string; digest: string } & TemplateSize)
  | ({ action: "link"; name: string; template: string; version: number; follow: boolean; firewall?: FirewallPolicy } & TemplateSize & Homed)
  | { action: "seal"; template: string; revision: number }
  | { action: "preview"; template: string; revision: number; system: number }
  | { action: "publish"; template: string; revision: number; system: number; notes: string }
  | { action: "retire"; template: string; revision: number; system: number }
  | { action: "revert"; template: string; revision: number; version: number }
  | { action: "pin"; id: string; revision: number; version: number | null }
  | { action: "admin"; id: string; admin: AdminAccess }

/** Where a disposable computer starts from: a published template version, whose administrator access it takes, or a base
 * image on the machine. */
export type DisposableSource = { kind: "template"; template: string; version: number } | { kind: "image"; image: string; digest: string; admin?: AdminAccess }

/** A disposable computer's source, size, lifetime in minutes, and the firewall it starts with, offline when left out. */
export type DisposableRequest = { source: DisposableSource; minutes: number; firewall?: FirewallPolicy } & TemplateSize & Homed

/** A launch on a node: a disposable computer, one that runs `command` and ends with it, a computer that starts once from a
 * template version and keeps its whole disk, or a copy of computer `source` made at its `boot` and lifecycle `revision`.
 * A copy that did not finish is retried or discarded from the source's `revision`. */
export type LaunchAction =
  | ({ action: "start" } & DisposableRequest)
  | { action: "run"; request: DisposableRequest; command: string[] }
  | ({ action: "independent"; name: string; template: string; version: number; firewall?: FirewallPolicy } & TemplateSize & Homed)
  | ({ action: "clone"; source: string; boot: number; revision: number; name: string; stop: boolean } & Homed)
  | { action: "retry_clone"; source: string; revision: number }
  | { action: "discard_clone"; source: string; revision: number }

/** The fields of a computer's size that change, the others left out. */
export type SizeChange = Partial<ComputerSize>
/** What a change does to a running computer: what can change now does, else it is refused; it waits for the next start;
 * or the computer restarts with it. */
export type ResizePolicy = "now" | "next_start" | "restart"

/** A change of size of the computer `id`, made from its size at `revision`. */
export interface Resize {
  id: string
  revision: number
  change: SizeChange
  policy: ResizePolicy
}

/** What a new computer starts from and with. Resources left out take the server's defaults. */
export interface CreateComputer extends Homed {
  name: string
  /** A catalog id or an OCI reference. */
  image: string
  cpus?: number
  memory_mib?: number
  disk_gib?: number
  network?: ComputerNetwork | FirewallPolicy
  project?: string
  /** An absolute path of an image archive on the node's machine, loaded first as `image`. */
  archive?: string
  /** Allowed when left out. */
  admin?: AdminAccess
}

/** Why a node refused a computer call: its words, and the `reason` to branch on, null when it gave none. */
export interface ComputerRefusal {
  error: string
  reason: string | null
}

export interface ComputersApi {
  list: () => Promise<Computer[]>
  images: () => Promise<ComputerImage[]>
  runtime: () => Promise<RuntimeStatus>
  /** Downloads the guest kernel, which the user agreed to. */
  install: () => Promise<RuntimeStatus>
  /** Lists the computer as `creating` and answers once the node accepted it, before its image arrives. */
  create: (request: CreateComputer) => Promise<Computer>
  /** Creates again, with the same settings, a computer whose create failed. */
  retry: (name: string) => Promise<Computer>
  /** Stops a create under way, which forgets the computer. */
  cancel: (name: string) => Promise<void>
  /** Reads what an image archive on the node's machine holds. */
  inspect: (archive: string) => Promise<ImageArchive>
  start: (name: string, fence?: Fence) => Promise<Computer>
  stop: (name: string, fence?: Fence) => Promise<Computer>
  /** Removes the computer and its disk, stopping it first when `stop`, else refusing a running one. */
  remove: (name: string, stop: boolean, fence?: Fence) => Promise<void>
  /** Dismisses failed create `id`, which touches no computer. */
  dismissFailed: (id: string) => Promise<void>
  logs: (name: string, bytes?: number) => Promise<ComputerLogs>
  /** Starts a login shell in the computer, which the terminal routes serve from then on, as root in boot `admin` of a
   * template's draft. */
  openTerminal: (name: string, admin?: Fence) => Promise<TerminalInfo>
  /** What changing computer `id`'s size would do, changing nothing. */
  planSize: (name: string, id: string, change: SizeChange) => Promise<SizePlan>
  /** Answers once the node recorded the size the computer then has, whatever it answers. */
  resize: (name: string, resize: Resize) => Promise<Computer>
  /** The node's templates, `outdated` when its Caudra answers none in this page's protocol. */
  templates: () => Promise<TemplateCatalog>
  templateAction: (action: TemplateAction) => Promise<TemplateAnswer>
  /** Answers the computer a launch started or copied, null for a discarded copy. */
  launch: (action: LaunchAction) => Promise<Computer | null>
  /** The output so far of the task disposable computer `id` runs, cancelling it first when `cancel`. */
  task: (id: string, cancel: boolean) => Promise<TaskOutput>
  /** The bytes of the regular file at absolute `path` in computer `name` at boot `fence`. */
  exportFile: (name: string, fence: Fence, path: string) => Promise<Uint8Array>
  initialHome: (body: object) => Promise<unknown>
}

export function computersPath(node: NodeId = SELF_NODE): string {
  return `${nodePrefix(node)}/computers`
}

export function computerPath(name: string, node: NodeId = SELF_NODE): string {
  return `${computersPath(node)}/${encodeURIComponent(name)}`
}

/** What `error` says, with the refusal's reason when a node gave one. */
export function computerRefusal(error: unknown): ComputerRefusal {
  if (error instanceof Refused) {
    const said = refusalSchema.safeParse(error.details)
    return { error: error.message, reason: said.success ? said.data.reason : null }
  }
  return { error: error instanceof Error ? error.message : String(error), reason: null }
}

/** Only a bare 404 means a missing route. A structured refusal can name a missing computer instead. */
async function route(answer: Promise<unknown>, missing?: string): Promise<unknown> {
  try {
    return await answer
  } catch (error) {
    if (error instanceof Refused && error.status === NOT_FOUND && !refusalSchema.safeParse(error.details).success) {
      const message = missing ?? NO_COMPUTERS_HERE
      throw new Refused(message, NOT_FOUND, { error: message, reason: missing === undefined ? UNAVAILABLE : OUTDATED })
    }
    throw error
  }
}

/** The query that fences an action to `fence`, after `stop` when it stops the computer first. */
export function fenced(stop: boolean, fence?: Fence): string {
  const query = new URLSearchParams(stop ? { stop: "true" } : {})
  if (fence) {
    query.set("id", fence.id)
    query.set("boot", String(fence.boot))
  }
  const text = query.toString()
  return text === "" ? "" : `?${text}`
}

/** What `answer` says of templates. Anything but an answer in this page's protocol means an older node, which offers
 * none, never a guess at what it would do. */
async function templateCatalog(answer: Promise<unknown>): Promise<TemplateCatalog> {
  let body: unknown
  try {
    body = await answer
  } catch (error) {
    if (error instanceof Refused && NO_TEMPLATE_ROUTE.has(error.status)) return { state: "outdated" }
    throw error
  }
  const parsed = templatesSchema.safeParse(body)
  if (!parsed.success) return { state: "outdated" }
  return parsed.data.supported ? { state: "ready", templates: parsed.data.templates, launches: parsed.data.launches === LAUNCH_PROTOCOL, initialHome: parsed.data.initial_home === INITIAL_HOME_PROTOCOL, admin: parsed.data.admin === ADMIN_PROTOCOL } : { state: "unsupported" }
}

function decoded(base64: string): Uint8Array {
  return Uint8Array.from(atob(base64), (character) => character.charCodeAt(0))
}

/** `node`'s computer routes, as the signed-in browser. */
export function computersApi(fetch: Fetch, storage: TokenStorage, node: NodeId): ComputersApi {
  const signed = signedIn(fetch, storage)
  const base = computersPath(node)
  const read = async (path: string, init: RequestInit = {}) => (await signed(path, init)).json()
  const post = (path: string, body?: unknown) => read(path, { method: POST, ...(body === undefined ? {} : { headers: JSON_HEADERS, body: JSON.stringify(body) }) })
  const launch = (body: object) => post(`${base}/${LAUNCHES}`, { protocol: LAUNCH_PROTOCOL, ...body })
  return {
    list: async () => z.array(computerSchema).parse(await route(read(base))),
    images: async () => z.array(imageSchema).parse(await route(read(`${base}/images`))),
    runtime: async () => runtimeSchema.parse(await route(read(`${base}/runtime`))),
    install: async () => runtimeSchema.parse(await route(post(`${base}/runtime/install`, { consent: true }))),
    create: async (request) => computerSchema.parse(await route(post(base, request))),
    retry: async (name) => computerSchema.parse(await post(`${computerPath(name, node)}/retry`)),
    cancel: async (name) => {
      await signed(`${computerPath(name, node)}/cancel`, { method: POST })
    },
    inspect: async (archive) => archiveSchema.parse(await route(post(`${base}/images/inspect`, { archive }), NO_ARCHIVE_ROUTE)),
    start: async (name, fence) => computerSchema.parse(await post(`${computerPath(name, node)}/start${fenced(false, fence)}`)),
    stop: async (name, fence) => computerSchema.parse(await post(`${computerPath(name, node)}/stop${fenced(false, fence)}`)),
    remove: async (name, stop, fence) => {
      await signed(`${computerPath(name, node)}${fenced(stop, fence)}`, { method: DELETE })
    },
    dismissFailed: async (id) => {
      await signed(`${base}/runtime/failed/${encodeURIComponent(id)}`, { method: DELETE })
    },
    logs: async (name, bytes) => logsSchema.parse(await read(`${computerPath(name, node)}/logs${bytes === undefined ? "" : `?bytes=${bytes}`}`)),
    openTerminal: async (name, admin) => {
      const terminal = terminalSchema.parse(await post(`${computerPath(name, node)}/terminals`, admin && { admin: true, ...admin }))
      return node === SELF_NODE ? terminal : { ...terminal, node }
    },
    planSize: async (name, id, change) => sizePlanSchema.parse(await route(post(`${computerPath(name, node)}/size/plan`, { id, ...change }), NO_SIZE_ROUTES)),
    resize: async (name, { id, revision, change, policy }) =>
      computerSchema.parse(await route(post(`${computerPath(name, node)}/size`, { id, revision, policy, ...change }), NO_SIZE_ROUTES)),
    templates: () => templateCatalog(read(`${base}/${TEMPLATES}`)),
    templateAction: async (action) => templateAnswerSchema.parse(await post(`${base}/${TEMPLATES}`, { protocol: TEMPLATE_PROTOCOL, ...action })),
    launch: async (action) => launchAnswerSchema.parse(await launch(action)).computer ?? null,
    task: async (id, cancel) => taskSchema.parse(await launch({ action: cancel ? "cancel" : "job", id })),
    exportFile: async (name, fence, path) => decoded(exportSchema.parse(await launch({ action: "export", name, ...fence, path })).data),
    initialHome: (body) => post(`${base}/${INITIAL_HOME}`, body),
  }
}
