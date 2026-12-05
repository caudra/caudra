import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import { appliesSchema } from "@/settings/api"
import type { Fetch, TokenStorage } from "@/store/shell"

const MCP_PATH = "/manage/mcp"
const JSON_TYPE = "application/json"
export const FLEET_MCP_PATH = "/api/hub-mcp"
/** The operations a node lists for what this page may do with its MCP servers. */
export const MCP_READ_OPERATION = "mcp.read"
export const MCP_WRITE_OPERATION = "mcp.write"
export const MCP_AUTH_OPERATION = "mcp.auth"

export const mcpPath = (node: NodeId) => `${nodePrefix(node)}${MCP_PATH}`
export const serverPath = (node: NodeId, name: string) => `${mcpPath(node)}/${encodeURIComponent(name)}`
export const reconnectPath = (node: NodeId, name: string) => `${serverPath(node, name)}/reconnect`
export const authPath = (node: NodeId, name: string) => `${serverPath(node, name)}/auth`
export const finishPath = (node: NodeId, name: string, flow: string) => `${authPath(node, name)}/${encodeURIComponent(flow)}/finish`

export const transportSchema = z.enum(["stdio", "http"])
export type Transport = z.infer<typeof transportSchema>

/** How many running sessions stand where with one server, by state: `connected`, `connecting`, `awaiting_trust`,
 * `disabled`, `failed`, `needs_auth`, or `refused`. */
const liveSchema = z.record(z.string(), z.number())
export type Live = z.infer<typeof liveSchema>

/** A value the node sends the server, by name only, with the `{env:}` or `{file:}` reference that holds it. */
const entrySchema = z.object({ name: z.string(), reference: z.string().optional() })
export type Entry = z.infer<typeof entrySchema>

const oauthSchema = z.object({
  client_id: z.string(),
  /** Present while one is saved, never with its value. */
  client_secret: z.object({ reference: z.string().optional() }).optional(),
  callback_port: z.number().optional(),
  callback_path: z.string().optional(),
  callback_hostname: z.string().optional(),
})
export type OauthListed = z.infer<typeof oauthSchema>

/** Whether the node holds tokens for the server, never the tokens. */
const signInSchema = z.object({ signed_in: z.boolean(), issuer: z.string().optional(), expires_at_ms: z.number().optional() })
export type SignInState = z.infer<typeof signInSchema>

/** One server of the node's global mcp.toml as written. `command` is a summary for display, with `…` for an
 * argument that could hold a secret, so a save never sends it back. */
const serverSchema = z.object({
  name: z.string(),
  enabled: z.boolean(),
  timeout: z.number(),
  transport: transportSchema,
  command: z.array(z.string()).optional(),
  url: z.string().optional(),
  environment: z.array(entrySchema).default([]),
  headers: z.array(entrySchema).default([]),
  oauth: oauthSchema.optional(),
  sign_in: signInSchema.optional(),
  /** The URL reads an `{env:}` or `{file:}` reference, which a sign-in from here would show, so only the node signs in. */
  url_reference: z.boolean().optional(),
  live: liveSchema,
})
export type McpServer = z.infer<typeof serverSchema>

export const trustSchema = z.enum(["not_required", "trusted", "untrusted", "unknown"])
export type Trust = z.infer<typeof trustSchema>

const projectServerSchema = z.object({
  name: z.string(),
  enabled: z.boolean(),
  transport: transportSchema,
  command: z.array(z.string()).optional(),
  url: z.string().optional(),
  environment: z.array(z.string()).default([]),
  headers: z.array(z.string()).default([]),
  trust: trustSchema,
  /** The managing hub lends a server by this name, which runs in its place. */
  replaced_by_hub: z.boolean().default(false),
})
export type ProjectServer = z.infer<typeof projectServerSchema>

const projectSchema = z.object({ root: z.string(), servers: z.array(projectServerSchema), problem: z.enum(["unreadable", "outside_roots"]).optional() })
export type McpProject = z.infer<typeof projectSchema>

const lentSchema = z.object({
  hub: z.string(),
  /** `url` is left out when the hub's mcp.toml reads the address from a variable or a file, which the node never shows. */
  servers: z.array(z.object({ name: z.string(), url: z.string().optional(), timeout: z.number(), live: liveSchema })),
  refused: z.array(z.object({ name: z.string(), code: z.string() })).default([]),
})
export type Lent = z.infer<typeof lentSchema>

/** The running sessions a command reached, and the sets of servers they share. */
const reachedSchema = z.object({ sessions: z.number(), server_sets: z.number() })
export type Reached = z.infer<typeof reachedSchema>

export const mcpReplySchema = reachedSchema.extend({
  revision: z.string(),
  applies: appliesSchema,
  servers: z.array(serverSchema),
  projects: z.array(projectSchema),
  projects_omitted: z.number(),
  lent: lentSchema.optional(),
})
export type McpReply = z.infer<typeof mcpReplySchema>

const savedSchema = reachedSchema.extend({ revision: z.string() })
const signedInSchema = reachedSchema.extend({ sign_in: signInSchema })
const begunSchema = z.object({ flow: z.string(), authorize_url: z.string(), redirect_uri: z.string() })
export type Begun = z.infer<typeof begunSchema>

/** A server as the form sends it. A value sent as `null` keeps the saved one while the command or URL stays, and a
 * `command` or `url` of `null` keeps the saved one as written. `enabled` and `timeout` left out keep what is saved. */
export interface McpDraft {
  enabled?: boolean
  timeout?: number
  command?: string[] | null
  environment?: Record<string, string | null>
  url?: string | null
  headers?: Record<string, string | null>
  oauth?: { client_id: string; client_secret?: string | null; callback_port?: number; callback_path?: string; callback_hostname?: string }
  allow_http?: boolean
}

/** What a write did: the revision after it, when it has one, and the running sessions it reached. */
export type Written = Reached & { revision?: string }

export const hubMcpAuthSchema = z.enum(["none", "headers", "oauth"])
export type HubMcpAuth = z.infer<typeof hubMcpAuthSchema>
export const hubSignInSchema = z.enum(["signed_in", "signed_out", "refused"])
export type HubSignIn = z.infer<typeof hubSignInSchema>

/** One of the hub's own MCP servers across the fleet. `nodes` holds the nodes it is assigned to, which may not use
 * it yet, and `shared_identity` says more than one of them signs in as the hub. */
const fleetServerSchema = z.object({
  name: z.string(),
  transport: z.string(),
  url: z.string().optional(),
  auth: hubMcpAuthSchema.optional(),
  allow_private: z.boolean(),
  lendable: z.boolean(),
  unlendable: z.string().optional(),
  reason: z.string().optional(),
  headers: z.array(z.string()).default([]),
  sign_in: hubSignInSchema.optional(),
  url_reference: z.boolean().optional(),
  unresolved: z.array(z.string()).default([]),
  nodes: z.array(z.string()),
  shared_identity: z.boolean(),
})
export type FleetMcpServer = z.infer<typeof fleetServerSchema>
export const fleetMcpReplySchema = z.object({ servers: z.array(fleetServerSchema) })

export interface McpClient {
  read: (node: NodeId, signal?: AbortSignal) => Promise<McpReply>
  /** Adds or replaces `name` while the node's servers are still at `revision`. */
  save: (node: NodeId, revision: string, name: string, draft: McpDraft) => Promise<Written>
  toggle: (node: NodeId, revision: string, name: string, enabled: boolean) => Promise<Written>
  remove: (node: NodeId, revision: string, name: string) => Promise<Written>
  reconnect: (node: NodeId, name: string) => Promise<Written>
  /** Begins a sign-in, answering the page to open and the flow the pasted redirect finishes. */
  beginSignIn: (node: NodeId, name: string) => Promise<Begun>
  finishSignIn: (node: NodeId, name: string, flow: string, redirectUrl: string) => Promise<Written>
  signOut: (node: NodeId, name: string) => Promise<Written>
  fleet: (signal?: AbortSignal) => Promise<FleetMcpServer[]>
}

export function mcpClient(fetch: Fetch, storage: TokenStorage): McpClient {
  const send = signedIn(fetch, storage)
  const write = async (path: string, method: string, revision: string | null, body?: unknown): Promise<Written> => {
    const headers: Record<string, string> = revision === null ? {} : { "If-Match": `"${revision}"` }
    if (body !== undefined) headers["Content-Type"] = JSON_TYPE
    const written = await send(path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) })
    return savedSchema.partial({ revision: true }).parse(await written.json())
  }
  return {
    read: async (node, signal) => mcpReplySchema.parse(await (await send(mcpPath(node), { signal })).json()),
    save: (node, revision, name, draft) => write(serverPath(node, name), "PUT", revision, draft),
    toggle: (node, revision, name, enabled) => write(serverPath(node, name), "PATCH", revision, { enabled }),
    remove: (node, revision, name) => write(serverPath(node, name), "DELETE", revision),
    reconnect: (node, name) => write(reconnectPath(node, name), "POST", null),
    beginSignIn: async (node, name) => begunSchema.parse(await (await send(authPath(node, name), { method: "POST" })).json()),
    finishSignIn: async (node, name, flow, redirectUrl) => {
      const finished = await send(finishPath(node, name, flow), { method: "POST", headers: { "Content-Type": JSON_TYPE }, body: JSON.stringify({ redirect_url: redirectUrl }) })
      return signedInSchema.parse(await finished.json())
    },
    signOut: (node, name) => write(authPath(node, name), "DELETE", null),
    fleet: async (signal) => fleetMcpReplySchema.parse(await (await send(FLEET_MCP_PATH, { signal })).json()).servers,
  }
}
