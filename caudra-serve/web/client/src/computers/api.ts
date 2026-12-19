import { z } from "zod"

import { Refused, signedIn } from "@/lib/api"
import { nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"
import type { TerminalInfo } from "@/terminal/api"

const POST = "POST"
const DELETE = "DELETE"
const JSON_HEADERS = { "Content-Type": "application/json" }
const NOT_FOUND = 404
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
const progressSchema = z.object({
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

const computerSchema = z.object({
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
  network: networkSchema,
  project: z.string().nullable(),
  created_by: z.string(),
  created_ms: z.number(),
  used_ms: z.number(),
  capabilities: z.object({ desktop: z.boolean(), a11y: z.boolean(), user: z.string().nullable() }),
  /** How the desktop of a running desktop computer stands, when this server booted it. */
  desktop: desktopSchema.optional(),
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
  /** Older nodes try to pull a missing image on create and do not report what is cached. */
  availability: availabilitySchema.default("download"),
})
const failedCreateSchema = z.object({
  /** Names this failure alone, which dismissing it names. Older nodes name none. */
  id: z.string().optional(),
  name: z.string(),
  image: z.string(),
  /** The file name of the archive the image was to load from. */
  archive: z.string().optional(),
  error: z.string(),
  /** Whether it downloaded any of the image, which trying again keeps. */
  downloaded: z.boolean(),
})
const runtimeSchema = z.object({
  installed: z.boolean(),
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
  /** The catalog image from the same repository. */
  image_id: z.string().optional(),
})
const logsSchema = z.object({ output: z.string(), truncated: z.boolean() })
const terminalSchema = z.object({ id: z.number(), cwd: z.string(), command: z.string().nullable(), exited: z.boolean(), computer: z.string() })
const refusalSchema = z.object({ error: z.string(), reason: z.string() })

export type ComputerState = z.infer<typeof stateSchema>
export type ComputerNetwork = z.infer<typeof networkSchema>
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
export interface CreateComputer {
  name: string
  /** A catalog id or an OCI reference. */
  image: string
  cpus?: number
  memory_mib?: number
  disk_gib?: number
  network?: ComputerNetwork
  project?: string
  /** An absolute path of an image archive on the node's machine, loaded first as `image`. */
  archive?: string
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
  start: (name: string) => Promise<Computer>
  stop: (name: string) => Promise<Computer>
  /** Removes the computer and its disk, stopping it first when `stop`, else refusing a running one. */
  remove: (name: string, stop: boolean) => Promise<void>
  /** Dismisses failed create `id`, which touches no computer. */
  dismissFailed: (id: string) => Promise<void>
  logs: (name: string, bytes?: number) => Promise<ComputerLogs>
  /** Starts a login shell in the computer, which the terminal routes serve from then on. */
  openTerminal: (name: string) => Promise<TerminalInfo>
  /** What changing computer `id`'s size would do, changing nothing. */
  planSize: (name: string, id: string, change: SizeChange) => Promise<SizePlan>
  /** Answers once the node recorded the size the computer then has, whatever it answers. */
  resize: (name: string, resize: Resize) => Promise<Computer>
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

/** `node`'s computer routes, as the signed-in browser. */
export function computersApi(fetch: Fetch, storage: TokenStorage, node: NodeId): ComputersApi {
  const signed = signedIn(fetch, storage)
  const base = computersPath(node)
  const read = async (path: string, init: RequestInit = {}) => (await signed(path, init)).json()
  const post = (path: string, body?: unknown) => read(path, { method: POST, ...(body === undefined ? {} : { headers: JSON_HEADERS, body: JSON.stringify(body) }) })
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
    start: async (name) => computerSchema.parse(await post(`${computerPath(name, node)}/start`)),
    stop: async (name) => computerSchema.parse(await post(`${computerPath(name, node)}/stop`)),
    remove: async (name, stop) => {
      await signed(`${computerPath(name, node)}${stop ? "?stop=true" : ""}`, { method: DELETE })
    },
    dismissFailed: async (id) => {
      await signed(`${base}/runtime/failed/${encodeURIComponent(id)}`, { method: DELETE })
    },
    logs: async (name, bytes) => logsSchema.parse(await read(`${computerPath(name, node)}/logs${bytes === undefined ? "" : `?bytes=${bytes}`}`)),
    openTerminal: async (name) => {
      const terminal = terminalSchema.parse(await post(`${computerPath(name, node)}/terminals`))
      return node === SELF_NODE ? terminal : { ...terminal, node }
    },
    planSize: async (name, id, change) => sizePlanSchema.parse(await route(post(`${computerPath(name, node)}/size/plan`, { id, ...change }), NO_SIZE_ROUTES)),
    resize: async (name, { id, revision, change, policy }) =>
      computerSchema.parse(await route(post(`${computerPath(name, node)}/size`, { id, revision, policy, ...change }), NO_SIZE_ROUTES)),
  }
}
