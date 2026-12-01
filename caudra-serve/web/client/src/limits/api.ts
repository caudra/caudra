import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

const LIMITS_PATH = "/manage/limits"
const JSON_TYPE = "application/json"
/** The operations a node lists once it serves its link limits. */
export const LIMITS_READ_OPERATION = "limits.read"
export const LIMITS_WRITE_OPERATION = "limits.write"
export const PERMISSION_MODES = ["ask", "auto", "yolo"] as const
export type PermissionMode = (typeof PERMISSION_MODES)[number]
export const LINK_SERVICES = ["workbench", "terminal", "browser", "mail", "memory"] as const
export type LinkService = (typeof LINK_SERVICES)[number]

export const limitsPath = (node: NodeId) => `${nodePrefix(node)}${LIMITS_PATH}`

/** The limits as one party set them. Null leaves a key at every process's default. */
export const linkLimitsSchema = z.object({
  roots: z.array(z.string()).nullable(),
  allow_new_sessions: z.boolean().nullable(),
  max_permission_mode: z.enum(PERMISSION_MODES).nullable(),
  services: z.array(z.enum(LINK_SERVICES)).nullable(),
})
export type LinkLimits = z.infer<typeof linkLimitsSchema>

export const limitsReplySchema = z.object({
  revision: z.string(),
  /** Whose limits hold: the node's own, or those of the hub that manages it. */
  source: z.enum(["own", "managed"]),
  /** The policy that locks the limits, always null until policies can lock them. */
  locked_by: z.string().nullable(),
  effective: linkLimitsSchema,
  own: linkLimitsSchema,
  /** What the managing hub set, null until it sets them. */
  managed: linkLimitsSchema.nullable(),
  /** Whether a hub other than this one manages the node, so this hub cannot change its limits. */
  managed_elsewhere: z.boolean(),
  /** After a write, whether the node's process holds its hubs to the saved limits. */
  applied: z.boolean().optional(),
})
export type LimitsReply = z.infer<typeof limitsReplySchema>

export interface LimitsClient {
  read: (node: NodeId, signal?: AbortSignal) => Promise<LimitsReply>
  /** Replaces the limits this hub sets, while the node's store is still at `revision`. */
  write: (node: NodeId, revision: string, limits: LinkLimits) => Promise<LimitsReply>
}

export function limitsClient(fetch: Fetch, storage: TokenStorage): LimitsClient {
  const send = signedIn(fetch, storage)
  return {
    read: async (node, signal) => limitsReplySchema.parse(await (await send(limitsPath(node), { signal })).json()),
    write: async (node, revision, limits) => {
      const written = await send(limitsPath(node), {
        method: "PATCH",
        headers: { "Content-Type": JSON_TYPE, "If-Match": `"${revision}"` },
        body: JSON.stringify({ limits }),
      })
      return limitsReplySchema.parse(await written.json())
    },
  }
}
