import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import { appliesSchema } from "@/settings/api"
import type { Fetch, TokenStorage } from "@/store/shell"

const PROVIDER_ACCOUNTS_PATH = "/manage/provider-accounts"
const PROVIDER_ACCOUNTS_REFRESH_PATH = "/manage/provider-accounts/refresh"
const SWITCHING_PATH = "/manage/provider-accounts/switching"
const RENAME_SUFFIX = "/rename"
const JSON_TYPE = "application/json"
export const STRATEGIES = ["drain", "ordered", "paced"] as const
export type Strategy = (typeof STRATEGIES)[number]

/** Where the server serves `node`'s accounts, to the hub that manages it. */
export const providerAccountsPath = (node: NodeId) => `${nodePrefix(node)}${PROVIDER_ACCOUNTS_PATH}`
export const providerAccountsRefreshPath = (node: NodeId) => `${nodePrefix(node)}${PROVIDER_ACCOUNTS_REFRESH_PATH}`
export const providerAccountPoolPath = (node: NodeId, provider: string) => `${providerAccountsPath(node)}/${encodeURIComponent(provider)}`
export const providerAccountRenamePath = (node: NodeId, provider: string, name: string) =>
  `${providerAccountPoolPath(node, provider)}/${encodeURIComponent(name)}${RENAME_SUFFIX}`
export const switchingPath = (node: NodeId) => `${nodePrefix(node)}${SWITCHING_PATH}`

const time = z.iso.datetime()

const windowSchema = z.object({
  config_name: z.string().nullish(),
  model_scope: z.string().nullish(),
  /** Such as `5h`, `weekly`, or `weekly opus`. */
  label: z.string(),
  /** 0 to 100, and 0 once the window has reset. */
  used_percent: z.number(),
  resets_at: time.nullable(),
})

const providerAccountSchema = z.object({
  name: z.string(),
  /** The hub's name for an account a hub lends the node. */
  hub_provider_account: z.string().optional(),
  kind: z.enum(["subscription", "api_key", "keyless", "signed_out"]),
  /** `hub_unreachable`: a hub account with no lease while its hub cannot be reached. */
  state: z.enum(["healthy", "low", "spent", "signed_out", "hub_unreachable"]),
  /** The serving process uses it. */
  pinned: z.boolean(),
  /** What a change's `selection` names to pin it: its name, or `hub:HUB/ACCOUNT` for a hub's account. */
  pin: z.string().nullable().optional(),
  /** Signed in, or lent by a hub that lends it now, so a pin may name it. */
  pinnable: z.boolean().optional(),
  /** Its place in the order can change. A hub's account and a key no `providers.toml` entry names come after
   * every one that can. Absent on a node older than account changes from the hub. */
  orderable: z.boolean().optional(),
  /** A key Auto may move a conversation onto once every subscription is spent. */
  fallback: z.boolean(),
  /** A saved key, whose `fallback` a change may turn on or off. */
  takes_fallback: z.boolean().optional(),
  /** The machine's own sessions never use it, though a hub lends it to its nodes. A change may set it on a
   * `takes_lend_only` account and clear it on any `orderable` one. Absent on a node older than lend-only accounts. */
  lend_only: z.boolean().optional(),
  /** Saved by `caudra auth login`, so a change may make it lend only. */
  takes_lend_only: z.boolean().optional(),
  plan: z.string().nullable(),
  /** When its login stops working, which only a new sign-in moves. `state` is `signed_out` once it has. */
  login_ends_at: time.optional(),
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
  /** Auto chooses the account in the serving process, else one is pinned. */
  auto: z.boolean(),
  /** The saved selection: `auto`, or an account's `pin`. */
  selection: z.string().optional(),
  /** The selection the serving process uses, which `--account` or `CAUDRA_ACCOUNT` may hold apart from the saved one. */
  effective_selection: z.string().optional(),
  /** The selection comes from `--account` or `CAUDRA_ACCOUNT`. */
  overridden: z.boolean(),
  /** What `--account` or `CAUDRA_ACCOUNT` chose for the serving process, as `PROVIDER:ACCOUNT` or `PROVIDER:auto`. */
  locked_by: z.string().nullable().optional(),
  strategy: z.enum(STRATEGIES).optional(),
  switch_below: z.number(),
  prefer_below: z.number(),
  /** The windows the thresholds watch, null for every window. */
  windows: z.array(z.string()).nullable().optional(),
  /** The account Auto gives a new session now, for any model, null while none is usable. `exhausted`: it is spent,
   * so the session waits for its quota to reset. */
  next: z.object({ provider_account: z.string(), exhausted: z.boolean() }).nullable().optional(),
  accounts: z.array(providerAccountSchema),
})

export const providerAccountsSchema = z.object({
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
  /** `restart` when `--account` or `CAUDRA_ACCOUNT` holds the serving process to its own choice, `new_session` for the
   * providers to move across, which a running session keeps. */
  applies: appliesSchema,
})

export type QuotaWindow = z.infer<typeof windowSchema>
export type ProviderAccount = z.infer<typeof providerAccountSchema>
export type ProviderAccountPool = z.infer<typeof providerSchema>
export type ProviderAccounts = z.infer<typeof providerAccountsSchema>
export type Changed = z.infer<typeof changedSchema>

/** A change of how Auto chooses among one provider's accounts. Each field left out keeps what is there. */
export interface PoolPatch {
  /** `auto`, or the `pin` of the account to pin. */
  selection?: string
  strategy?: Strategy
  switch_below?: number
  prefer_below?: number
  /** The windows the thresholds watch, null for every window. */
  windows?: string[] | null
  /** Every account whose place can change, first to last. */
  order?: string[]
  fallback?: Record<string, boolean>
  lend_only?: Record<string, boolean>
}

export interface ProviderAccountsWriter {
  /** Changes `provider`'s accounts on `node` while they are still at `revision`. */
  change: (node: NodeId, provider: string, revision: string, patch: PoolPatch) => Promise<Changed>
  /** Sets the providers Auto moves a conversation across, first to last, while the accounts are still at `revision`. */
  changeAcross: (node: NodeId, revision: string, providers: string[]) => Promise<Changed>
  /** Renames `provider`'s account `from` on `node` to `to`, with its pin, history, and lending, while the accounts are still at `revision`. */
  rename: (node: NodeId, provider: string, revision: string, from: string, to: string) => Promise<Changed>
}

export function providerAccountsWriter(fetch: Fetch, storage: TokenStorage): ProviderAccountsWriter {
  const send = signedIn(fetch, storage)
  const write = async (path: string, method: string, revision: string, body: unknown) =>
    changedSchema.parse(await (await send(path, { method, headers: { "Content-Type": JSON_TYPE, "If-Match": `"${revision}"` }, body: JSON.stringify(body) })).json())
  return {
    change: (node, provider, revision, patch) => write(providerAccountPoolPath(node, provider), "PATCH", revision, patch),
    changeAcross: (node, revision, providers) => write(switchingPath(node), "PUT", revision, { providers }),
    rename: (node, provider, revision, from, to) => write(providerAccountRenamePath(node, provider, from), "POST", revision, { to }),
  }
}

/** `node`'s provider accounts, as `/providers` in the TUI lists them there, and where each one's quota stands. */
export async function fetchProviderAccounts(fetch: Fetch, storage: TokenStorage, node: NodeId, signal?: AbortSignal): Promise<ProviderAccounts> {
  const response = await signedIn(fetch, storage)(providerAccountsPath(node), { signal })
  return providerAccountsSchema.parse(await response.json())
}

/** Asks every subscription on `node` for a new reading. The node answers before they do,
 * and the list shows the readings once they arrive. */
export async function refreshProviderAccounts(fetch: Fetch, storage: TokenStorage, node: NodeId, signal?: AbortSignal): Promise<void> {
  await signedIn(fetch, storage)(providerAccountsRefreshPath(node), { method: "POST", signal })
}
