import { z } from "zod"

import { Refused, signedIn } from "@/lib/api"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import { CONNECT_INTERFACE, pairInterfaceSchema } from "@/lib/pair-interface"
import { qrSchema } from "@/lib/qr"
import { routeSchema } from "@/lib/route"
import type { Fetch, ServerInfo, TokenStorage } from "@/store/shell"

export const NODES_PATH = "/api/nodes"
export const INVITATIONS_PATH = "/api/nodes/invitations"
export const HUB_PATH = "/api/hub"
/** What the server answers while it links no process, with why in its body. */
export const LINKING_UNAVAILABLE = 503
export const NO_LINKING = "This server links no processes now."
/** What a hub grants a paired node, in the order the hub lists them. */
export const NODE_SCOPES = ["sessions", "workbench", "terminal", "browser", "mail", "mail:wake", "memory", "mail:control"] as const
export type NodeScope = (typeof NODE_SCOPES)[number]

const millis = z.number().int().nonnegative()

const policySchema = z.object({
  revision: z.number().int().nonnegative(),
  paused: z.boolean(),
  allow_new_sessions: z.boolean(),
  max_permission_mode: z.string(),
  services: z.array(z.string()),
  /** The directories a hub may start sessions in, each resolved by the node. */
  roots: z.array(z.string()),
})

export const instanceSchema = z.object({
  instance: z.string(),
  process_kind: z.enum(["tui", "headless", "server"]),
  pid: z.number().int().positive(),
  app_version: z.string(),
  linked_at: millis,
  policy: policySchema,
  /** How the instance's link reaches the hub: absent from a hub too old to
   * say, or in a shape this page does not know. */
  route: routeSchema.optional().catch(undefined),
})

/** How far a linked machine follows the hub's spaces: the revision it applied, and why it opens no sessions while it
 * does not. Null while the hub uses no spaces. */
export const nodeSpacesSchema = z.object({ confirmed: z.number().nullable(), blocked: z.string().nullable() }).nullable()

export const nodeSchema = z.object({
  id: nodeIdSchema,
  label: z.string(),
  /** A paired machine, or a process of the server's own machine. */
  kind: z.enum(["remote", "local"]),
  online: z.boolean(),
  instances: z.array(instanceSchema),
  sessions: z.object({ total: z.number().int().nonnegative(), offline: z.number().int().nonnegative() }),
  /** What the hub grants the node; every scope for a process of its own machine. */
  scopes: z.array(z.string()),
  /** The node names this hub its managing hub, so the hub reads its accounts. */
  managed: z.boolean().optional(),
  /** The node lets no hub manage it until its owner hands one management. */
  no_manage: z.boolean().optional(),
  /** A process of the node last tried to link speaking another link wire version, so one side needs an update. */
  incompatible: z.boolean().optional(),
  spaces: nodeSpacesSchema.optional(),
  created_at: millis.nullable(),
  last_seen: millis.nullable(),
  revoked_at: millis.nullable(),
})

export const invitationSchema = z.object({
  /** Direct URLs followed by connect, all for the same single use. */
  urls: z.array(z.string()).min(1),
  /** Interfaces for direct URLs only, in the same order. */
  interfaces: z.array(pairInterfaceSchema),
  /** One QR code for every URL, including connect. */
  qr_codes: z.array(qrSchema),
  expires_at: millis,
})

export type LinkedNode = z.infer<typeof nodeSchema>
export type NodeInstance = LinkedNode["instances"][number]
export type NodePolicy = z.infer<typeof policySchema>
export type Invitation = z.infer<typeof invitationSchema>

export const PROCESS_KINDS: Record<NodeInstance["process_kind"], string> = { tui: "Terminal UI", headless: "Headless", server: "Server" }

export function invitationChoices(invitation: Invitation) {
  return invitation.urls.map((url, index) => {
    const address = new URL(url)
    const connect = new URLSearchParams(address.hash.slice(1)).get("via") === "connect"
    return {
      interface: connect ? CONNECT_INTERFACE : invitation.interfaces[index].interface,
      address: connect ? `${address.hostname}:${address.port || "443"}` : invitation.interfaces[index].address,
      url,
      qr: invitation.qr_codes[index],
    }
  }).sort((left, right) => Number(right.interface === CONNECT_INTERFACE) - Number(left.interface === CONNECT_INTERFACE))
}

/** The server cannot link processes now, and `message` says why and how to fix it. */
export class LinkingUnavailable extends Error {}

export interface NodesApi {
  list: (signal?: AbortSignal) => Promise<LinkedNode[]>
  invite: () => Promise<Invitation>
  rename: (id: NodeId, label: string) => Promise<LinkedNode>
  grant: (id: NodeId, scopes: string[]) => Promise<LinkedNode>
  revoke: (id: NodeId) => Promise<void>
  remove: (id: NodeId) => Promise<void>
  /** Names the hub `label`, or by its host name for null, and answers the server's info. */
  renameHub: (label: string | null) => Promise<ServerInfo>
}

export function nodePath(id: NodeId): string {
  return `${NODES_PATH}/${encodeURIComponent(id)}`
}

/** The command a node runs to redeem one URL of an invitation. */
export function linkCommand(url: string): string {
  return `caudra link '${url}'`
}

/** The hub's node registry, as the signed-in browser. */
export function nodesApi(fetch: Fetch, storage: TokenStorage): NodesApi {
  const signed = signedIn(fetch, storage)
  async function send(path: string, init?: RequestInit): Promise<Response> {
    try {
      return await signed(path, init)
    } catch (error) {
      if (error instanceof Refused && error.status === LINKING_UNAVAILABLE) {
        throw new LinkingUnavailable(error.message)
      }
      throw error
    }
  }
  async function change(id: NodeId, body: { label: string } | { scopes: string[] }): Promise<LinkedNode> {
    const changed = await send(nodePath(id), {
      method: "PATCH",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    })
    return nodeSchema.parse(await changed.json())
  }
  return {
    list: async (signal) => z.array(nodeSchema).parse(await (await send(NODES_PATH, { signal })).json()),
    invite: async () => invitationSchema.parse(await (await send(INVITATIONS_PATH, { method: "POST" })).json()),
    rename: (id, label) => change(id, { label }),
    grant: (id, scopes) => change(id, { scopes }),
    revoke: async (id) => {
      await send(nodePath(id), { method: "DELETE" })
    },
    remove: async (id) => {
      await send(`${nodePath(id)}/remove`, { method: "POST" })
    },
    renameHub: async (label) => {
      const renamed = await signed(HUB_PATH, {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ label }),
      })
      return (await renamed.json()) as ServerInfo
    },
  }
}
