import { z } from "zod"

import { Refused, signedIn } from "@/lib/api"
import { nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"
import type { TerminalInfo } from "@/terminal/api"

const POST = "POST"
const DELETE = "DELETE"
const JSON_HEADERS = { "Content-Type": "application/json" }

export const COMPUTER_STATES = ["starting", "running", "paused", "stopped", "crashed", "missing"] as const
const stateSchema = z.enum(COMPUTER_STATES)
const networkSchema = z.enum(["public", "none"])

const computerSchema = z.object({
  name: z.string(),
  id: z.string(),
  /** The catalog id or OCI reference it was created from. */
  image: z.string(),
  image_id: z.string().nullable(),
  image_digest: z.string().nullable(),
  /** `missing` when the backend lost the computer's VM. */
  state: stateSchema,
  cpus: z.number(),
  memory_mib: z.number(),
  disk_gib: z.number(),
  network: networkSchema,
  project: z.string().nullable(),
  created_by: z.string(),
  created_ms: z.number(),
  used_ms: z.number(),
  capabilities: z.object({ desktop: z.boolean(), a11y: z.boolean(), user: z.string().nullable() }),
})
const imageSchema = z.object({
  id: z.string(),
  ref: z.string(),
  digest: z.string().nullable(),
  title: z.string().nullable(),
  description: z.string().nullable(),
  desktop: z.boolean(),
  arch: z.array(z.string()),
  size_bytes: z.number().nullable(),
})
const runtimeSchema = z.object({
  installed: z.boolean(),
  /** Where the kernel a consent downloads comes from, while it is missing. */
  download: z.string().optional(),
  install: z.discriminatedUnion("state", [
    z.object({ state: z.literal("idle") }),
    z.object({ state: z.literal("downloading") }),
    z.object({ state: z.literal("failed"), error: z.string() }),
  ]),
})
const logsSchema = z.object({ output: z.string(), truncated: z.boolean() })
const terminalSchema = z.object({ id: z.number(), cwd: z.string(), command: z.string().nullable(), exited: z.boolean(), computer: z.string() })
const refusalSchema = z.object({ error: z.string(), reason: z.string() })

export type ComputerState = z.infer<typeof stateSchema>
export type ComputerNetwork = z.infer<typeof networkSchema>
export type Computer = z.infer<typeof computerSchema>
export type ComputerImage = z.infer<typeof imageSchema>
export type RuntimeStatus = z.infer<typeof runtimeSchema>
export type ComputerLogs = z.infer<typeof logsSchema>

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
  create: (request: CreateComputer) => Promise<Computer>
  start: (name: string) => Promise<Computer>
  stop: (name: string) => Promise<Computer>
  /** Removes the computer and its disk, stopping it first when `stop`, else refusing a running one. */
  remove: (name: string, stop: boolean) => Promise<void>
  logs: (name: string, bytes?: number) => Promise<ComputerLogs>
  /** Starts a login shell in the computer, which the terminal routes serve from then on. */
  openTerminal: (name: string) => Promise<TerminalInfo>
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

/** `node`'s computer routes, as the signed-in browser. */
export function computersApi(fetch: Fetch, storage: TokenStorage, node: NodeId): ComputersApi {
  const signed = signedIn(fetch, storage)
  const base = computersPath(node)
  const read = async (path: string, init: RequestInit = {}) => (await signed(path, init)).json()
  const post = (path: string, body?: unknown) => read(path, { method: POST, ...(body === undefined ? {} : { headers: JSON_HEADERS, body: JSON.stringify(body) }) })
  return {
    list: async () => z.array(computerSchema).parse(await read(base)),
    images: async () => z.array(imageSchema).parse(await read(`${base}/images`)),
    runtime: async () => runtimeSchema.parse(await read(`${base}/runtime`)),
    install: async () => runtimeSchema.parse(await post(`${base}/runtime/install`, { consent: true })),
    create: async (request) => computerSchema.parse(await post(base, request)),
    start: async (name) => computerSchema.parse(await post(`${computerPath(name, node)}/start`)),
    stop: async (name) => computerSchema.parse(await post(`${computerPath(name, node)}/stop`)),
    remove: async (name, stop) => {
      await signed(`${computerPath(name, node)}${stop ? "?stop=true" : ""}`, { method: DELETE })
    },
    logs: async (name, bytes) => logsSchema.parse(await read(`${computerPath(name, node)}/logs${bytes === undefined ? "" : `?bytes=${bytes}`}`)),
    openTerminal: async (name) => {
      const terminal = terminalSchema.parse(await post(`${computerPath(name, node)}/terminals`))
      return node === SELF_NODE ? terminal : { ...terminal, node }
    },
  }
}
