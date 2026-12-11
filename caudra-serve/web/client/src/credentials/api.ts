import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import { appliesSchema } from "@/settings/api"
import type { Fetch, TokenStorage } from "@/store/shell"

const CREDENTIALS_PATH = "/manage/provider-accounts"
const CREDENTIALS_REFRESH_PATH = "/manage/provider-accounts/refresh"
const SWITCHING_PATH = "/manage/provider-accounts/switching"
const JSON_TYPE = "application/json"
export const STRATEGIES = ["drain", "ordered", "paced"] as const
export type Strategy = (typeof STRATEGIES)[number]

/** Where the server serves `node`'s credentials, to the hub that manages it. */
export const credentialsPath = (node: NodeId) => `${nodePrefix(node)}${CREDENTIALS_PATH}`
export const credentialsRefreshPath = (node: NodeId) => `${nodePrefix(node)}${CREDENTIALS_REFRESH_PATH}`
export const providerCredentialsPath = (node: NodeId, provider: string) => `${credentialsPath(node)}/${encodeURIComponent(provider)}`
export const switchingPath = (node: NodeId) => `${nodePrefix(node)}${SWITCHING_PATH}`

const time = z.iso.datetime()

const windowSchema = z.object({
  /** Such as `5h`, `weekly`, or `weekly opus`. */
  label: z.string(),
  /** 0 to 100, and 0 once the window has reset. */
  used_percent: z.number(),
  resets_at: time.nullable(),
})

const credentialSchema = z.object({
  name: z.string(),
  /** The hub's name for a credential a hub lends the node. */
  hub_provider_account: z.string().optional(),
  kind: z.enum(["subscription", "api_key", "keyless", "signed_out"]),
  /** `hub_unreachable`: a hub credential with no lease while its hub cannot be reached. */
  state: z.enum(["healthy", "low", "spent", "signed_out", "hub_unreachable"]),
  /** The serving process uses it. */
  pinned: z.boolean(),
  /** What a change's `selection` names to pin it: its name, or `hub:HUB/CREDENTIAL` for a hub's credential. */
  pin: z.string().nullable().optional(),
  /** Signed in, or lent by a hub that lends it now, so a pin may name it. */
  pinnable: z.boolean().optional(),
  /** Its place in the order can change. A hub's credential and a key no `providers.toml` entry names come after
   * every one that can. Absent on a node older than credential changes from the hub. */
  orderable: z.boolean().optional(),
  /** A key Auto may move a conversation onto once every subscription is spent. */
  fallback: z.boolean(),
  /** A saved key, whose `fallback` a change may turn on or off. */
  takes_fallback: z.boolean().optional(),
  /** The machine's own sessions never use it, though a hub lends it to its nodes. A change may set it on a
   * `takes_lend_only` credential and clear it on any `orderable` one. Absent on a node older than lend-only credentials. */
  lend_only: z.boolean().optional(),
  /** Saved by `caudra auth login`, so a change may make it lend only. */
  takes_lend_only: z.boolean().optional(),
  plan: z.string().nullable(),
  /** Percent left in the tightest window that counts, when one is known. */
  left_percent: z.number().nullable(),
  windows: z.array(windowSchema),
  observed_at: time.nullable(),
  /** Seconds since `observed_at` by the server's clock. */
  reading_age_secs: z.number().nullable(),
  rate_limited_until: time.nullable(),
})

const providerSchema = z.object({
  /** The provider's id, such as `anthropic`. */
  provider: z.string(),
  name: z.string(),
  /** Auto chooses the credential in the serving process, else one is pinned. */
  auto: z.boolean(),
  /** The saved selection: `auto`, or a credential's `pin`. */
  selection: z.string().optional(),
  /** The selection the serving process uses, which `--credential` or `CAUDRA_CREDENTIAL` may hold apart from the saved one. */
  effective_selection: z.string().optional(),
  /** The selection comes from `--credential` or `CAUDRA_CREDENTIAL`. */
  overridden: z.boolean(),
  /** What `--credential` or `CAUDRA_CREDENTIAL` chose for the serving process, as `PROVIDER:CREDENTIAL` or `PROVIDER:auto`. */
  locked_by: z.string().nullable().optional(),
  strategy: z.enum(STRATEGIES).optional(),
  switch_below: z.number(),
  prefer_below: z.number(),
  /** The windows the thresholds watch, null for every window. */
  windows: z.array(z.string()).nullable().optional(),
  /** The credential Auto gives a new session now, for any model, null while none is usable. `exhausted`: it is spent,
   * so the session waits for its quota to reset. */
  next: z.object({ provider_account: z.string(), exhausted: z.boolean() }).nullable().optional(),
  accounts: z.array(credentialSchema),
})

export const credentialsSchema = z.object({
  /** What a change names in `If-Match`. A node that leaves it out takes no changes from the hub. */
  revision: z.string().optional(),
  providers: z.array(providerSchema),
  /** The providers Auto moves a conversation across, first to last. Empty keeps each on its provider. */
  across: z.array(z.string()).optional(),
  /** The node is asking its providers for new readings. A node older than this field never says so. */
  refreshing: z.boolean().optional(),
})

const changedSchema = z.object({
  revision: z.string(),
  /** `restart` when `--credential` or `CAUDRA_CREDENTIAL` holds the serving process to its own choice, `new_session` for the
   * providers to move across, which a running session keeps. */
  applies: appliesSchema,
})

export type QuotaWindow = z.infer<typeof windowSchema>
export type Credential = z.infer<typeof credentialSchema>
export type ProviderCredentials = z.infer<typeof providerSchema>
export type Credentials = z.infer<typeof credentialsSchema>
export type Changed = z.infer<typeof changedSchema>

/** A change of how Auto chooses among one provider's credentials. Each field left out keeps what is there. */
export interface PoolPatch {
  /** `auto`, or the `pin` of the credential to pin. */
  selection?: string
  strategy?: Strategy
  switch_below?: number
  prefer_below?: number
  /** The windows the thresholds watch, null for every window. */
  windows?: string[] | null
  /** Every credential whose place can change, first to last. */
  order?: string[]
  fallback?: Record<string, boolean>
  lend_only?: Record<string, boolean>
}

export interface CredentialsWriter {
  /** Changes `provider`'s credentials on `node` while they are still at `revision`. */
  change: (node: NodeId, provider: string, revision: string, patch: PoolPatch) => Promise<Changed>
  /** Sets the providers Auto moves a conversation across, first to last, while the credentials are still at `revision`. */
  changeAcross: (node: NodeId, revision: string, providers: string[]) => Promise<Changed>
}

export function credentialsWriter(fetch: Fetch, storage: TokenStorage): CredentialsWriter {
  const send = signedIn(fetch, storage)
  const write = async (path: string, method: string, revision: string, body: unknown) =>
    changedSchema.parse(await (await send(path, { method, headers: { "Content-Type": JSON_TYPE, "If-Match": `"${revision}"` }, body: JSON.stringify(body) })).json())
  return {
    change: (node, provider, revision, patch) => write(providerCredentialsPath(node, provider), "PATCH", revision, patch),
    changeAcross: (node, revision, providers) => write(switchingPath(node), "PUT", revision, { providers }),
  }
}

/** `node`'s provider credentials, as `/credentials` in the TUI lists them there, and where each one's quota stands. */
export async function fetchCredentials(fetch: Fetch, storage: TokenStorage, node: NodeId, signal?: AbortSignal): Promise<Credentials> {
  const response = await signedIn(fetch, storage)(credentialsPath(node), { signal })
  return credentialsSchema.parse(await response.json())
}

/** Asks every subscription on `node` for a new reading. The node answers before they do,
 * and the list shows the readings once they arrive. */
export async function refreshCredentials(fetch: Fetch, storage: TokenStorage, node: NodeId, signal?: AbortSignal): Promise<void> {
  await signedIn(fetch, storage)(credentialsRefreshPath(node), { method: "POST", signal })
}
