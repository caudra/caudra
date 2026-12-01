import { z } from "zod"

import { Refused, signedIn } from "@/lib/api"
import { nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

const JSON_TYPE = "application/json"
export const LOGINS_PATH = `${nodePrefix(SELF_NODE)}/manage/logins`
const NOTICE_STATUS = 409
export const FLEET_HUB_ACCOUNTS_PATH = "/api/hub-accounts"

export const hubAccountsPath = (node: NodeId) => `/api/nodes/${node}/hub-accounts`
export const loginPath = (id: string) => `${LOGINS_PATH}/${id}`
export const loginFinishPath = (id: string) => `${loginPath(id)}/finish`

const kindSchema = z.enum(["subscription", "api_key"])

const windowSchema = z.object({
  label: z.string(),
  used_percent: z.number(),
  /** Unix milliseconds. */
  resets_at_ms: z.number().optional(),
})

/** One node's latest reading of a hub account's quota. Readings from different nodes are never added up. */
const readingSchema = z.object({
  node: z.string(),
  /** Unix milliseconds. */
  observed_at_ms: z.number(),
  windows: z.array(windowSchema),
})

const listedSchema = z.object({
  provider: z.string(),
  account: z.string(),
  kind: kindSchema,
  /** Whether the hub may lend it at all: never a Copilot account. */
  leasable: z.boolean(),
  /** The node may use it. */
  assigned: z.boolean(),
  /** How many other nodes may use it. */
  shared_with: z.number(),
  usage: readingSchema.optional(),
})

export const hubAccountsReplySchema = z.object({
  revision: z.string(),
  /** Whether this hub manages the node, without which it lends it nothing. */
  managed: z.boolean(),
  accounts: z.array(listedSchema),
  /** The provider's notice, while a consumer subscription this node uses signs in on another machine too. */
  warning: z.string().optional(),
})

const fleetAccountSchema = z.object({
  provider: z.string(),
  account: z.string(),
  kind: kindSchema,
  leasable: z.boolean(),
  nodes: z.array(z.string()),
  readings: z.array(readingSchema),
})

export const fleetReplySchema = z.object({ accounts: z.array(fleetAccountSchema) })

const challengeSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("device_code"), verification_uri: z.string(), user_code: z.string() }),
  z.object({ kind: z.literal("paste"), authorize_url: z.string() }),
  z.object({ kind: z.literal("api_key"), env_hint: z.string() }),
])

export const loginSchema = z.object({
  id: z.string(),
  provider: z.string(),
  state: z.enum(["pending", "in_progress", "done", "cancelled", "expired", "failed"]),
  challenge: challengeSchema,
  /** The account the login saved, once done. */
  account: z.string().optional(),
  /** Why the last answer did not complete it. */
  problem: z.object({ kind: z.string(), error: z.string() }).optional(),
})

export type HubAccountKind = z.infer<typeof kindSchema>
export type QuotaReading = z.infer<typeof readingSchema>
export type ListedHubAccount = z.infer<typeof listedSchema>
export type HubAccountsReply = z.infer<typeof hubAccountsReplySchema>
export type FleetHubAccount = z.infer<typeof fleetAccountSchema>
export type Login = z.infer<typeof loginSchema>
export type LoginMethod = "subscription" | "api_key"
export interface Assignment {
  provider: string
  account: string
}
export type LoginAnswer = { pasted: string } | { api_key: string }

export interface HubAccountsClient {
  fleet: (signal?: AbortSignal) => Promise<FleetHubAccount[]>
  read: (node: NodeId, signal?: AbortSignal) => Promise<HubAccountsReply>
  /** Replaces the accounts `node` may use, while the hub's list is still at `revision`. */
  write: (node: NodeId, revision: string, assigned: Assignment[]) => Promise<HubAccountsReply>
  begin: (provider: string, method: LoginMethod, noticeAccepted: boolean) => Promise<Login>
  login: (id: string) => Promise<Login>
  finish: (id: string, answer: LoginAnswer) => Promise<Login>
  cancel: (id: string) => Promise<void>
}

export function hubAccountsClient(fetch: Fetch, storage: TokenStorage): HubAccountsClient {
  const send = signedIn(fetch, storage)
  const post = (path: string, body: unknown) => send(path, { method: "POST", headers: { "Content-Type": JSON_TYPE }, body: JSON.stringify(body) })
  return {
    fleet: async (signal) => fleetReplySchema.parse(await (await send(FLEET_HUB_ACCOUNTS_PATH, { signal })).json()).accounts,
    read: async (node, signal) => hubAccountsReplySchema.parse(await (await send(hubAccountsPath(node), { signal })).json()),
    write: async (node, revision, assigned) => {
      const written = await send(hubAccountsPath(node), {
        method: "PUT",
        headers: { "Content-Type": JSON_TYPE, "If-Match": `"${revision}"` },
        body: JSON.stringify({ assigned }),
      })
      return hubAccountsReplySchema.parse(await written.json())
    },
    begin: async (provider, method, noticeAccepted) => loginSchema.parse(await (await post(LOGINS_PATH, { provider, method, notice_accepted: noticeAccepted })).json()),
    login: async (id) => loginSchema.parse(await (await send(loginPath(id))).json()),
    finish: async (id, answer) => loginSchema.parse(await (await post(loginFinishPath(id), answer)).json()),
    cancel: async (id) => { await send(loginPath(id), { method: "DELETE" }) },
  }
}

/** The provider's notice a login was refused for, until the user accepts it. */
export function noticeOf(error: unknown): string | null {
  if (!(error instanceof Refused) || error.status !== NOTICE_STATUS) return null
  const notice = (error.details as { notice?: unknown } | undefined)?.notice
  return typeof notice === "string" ? notice : null
}
