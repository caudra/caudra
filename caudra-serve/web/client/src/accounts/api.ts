import { z } from "zod"

import { signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"

export const ACCOUNTS_PATH = "/api/accounts"
export const ACCOUNTS_REFRESH_PATH = "/api/accounts/refresh"

const time = z.iso.datetime()

const windowSchema = z.object({
  /** Such as `5h`, `weekly`, or `weekly opus`. */
  label: z.string(),
  /** 0 to 100, and 0 once the window has reset. */
  used_percent: z.number(),
  resets_at: time.nullable(),
})

const accountSchema = z.object({
  name: z.string(),
  kind: z.enum(["subscription", "api_key", "keyless", "signed_out"]),
  state: z.enum(["healthy", "low", "spent", "signed_out"]),
  pinned: z.boolean(),
  /** A key Auto may move a conversation onto once every subscription is spent. */
  fallback: z.boolean(),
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
  /** Auto chooses the account, else one is pinned. */
  auto: z.boolean(),
  /** The selection comes from `--account` or `CAUDRA_ACCOUNT`. */
  overridden: z.boolean(),
  switch_below: z.number(),
  prefer_below: z.number(),
  accounts: z.array(accountSchema),
})

export const accountsSchema = z.object({ providers: z.array(providerSchema) })

export type QuotaWindow = z.infer<typeof windowSchema>
export type Account = z.infer<typeof accountSchema>
export type ProviderAccounts = z.infer<typeof providerSchema>
export type Accounts = z.infer<typeof accountsSchema>

/** The server's provider accounts, as `/accounts` in the TUI lists them, and where each one's quota stands. */
export async function fetchAccounts(fetch: Fetch, storage: TokenStorage): Promise<Accounts> {
  const response = await signedIn(fetch, storage)(ACCOUNTS_PATH)
  return accountsSchema.parse(await response.json())
}

/** Asks every subscription for a new reading. The server answers before they do,
 * and the list shows the readings once they arrive. */
export async function refreshAccounts(fetch: Fetch, storage: TokenStorage): Promise<void> {
  await signedIn(fetch, storage)(ACCOUNTS_REFRESH_PATH, { method: "POST" })
}
