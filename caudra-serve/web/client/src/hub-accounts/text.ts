import { readingAge } from "@/accounts/usage"
import type { HubAccountKind, HubReading, Login, LoginMethod, QuotaReading } from "@/hub-accounts/api"

const MS_PER_SECOND = 1000
export const HUB_ACCOUNTS = "Accounts"

/** The providers a login from the page signs in to, and the ways each one offers. */
export const LOGIN_PROVIDERS: readonly { provider: string; name: string; methods: readonly LoginMethod[] }[] = [
  { provider: "anthropic", name: "Anthropic", methods: ["subscription", "api_key"] },
  { provider: "openai", name: "OpenAI", methods: ["subscription", "api_key"] },
  { provider: "xai", name: "xAI", methods: ["subscription", "api_key"] },
  { provider: "copilot", name: "GitHub Copilot", methods: ["subscription"] },
]
export const METHOD_LABELS: Record<LoginMethod, string> = { subscription: "Subscription", api_key: "API key" }
export const KIND_LABELS: Record<HubAccountKind, string> = { subscription: "Subscription", api_key: "API key" }
export const LOGIN_ENDED: Record<Exclude<Login["state"], "pending" | "in_progress" | "done">, string> = {
  cancelled: "The login was cancelled.",
  expired: "The login expired before it finished.",
  failed: "The login failed.",
}
export const NO_READING = "No node has read its quota yet."
export const HUB_READER = "This server"
export const STALE = "Stale"
export const STALE_DETAIL = "Read more than 10 minutes ago. Refresh to read it again."
/** What the hub's own reading says while it holds no windows. */
export const HUB_READING_STATES: Record<Exclude<HubReading["state"], "read" | "failed">, string> = {
  not_read: "Not read yet. Refresh to read it.",
  unsupported: "The provider reports no quota for this account.",
}
export const READING_NOW = "Reading…"
export const NEVER_LENT = "Never lent"
export const NEVER_LENT_DETAIL = "A Copilot account signs in with its GitHub token, which a hub never lends."

export function providerName(provider: string): string {
  return LOGIN_PROVIDERS.find((listed) => listed.provider === provider)?.name ?? provider
}

/** When a window of a reading resets, as the accounts list states it. */
export function resetsAt(window: QuotaReading["windows"][number]): string | null {
  return window.resets_at_ms === undefined ? null : new Date(window.resets_at_ms).toISOString()
}

export function readingAgeOf(reading: Pick<QuotaReading, "observed_at_ms">, now = Date.now()): string {
  return readingAge(Math.max(0, (now - reading.observed_at_ms) / MS_PER_SECOND))
}

export function sharedWith(others: number): string | null {
  if (others === 0) return null
  return others === 1 ? "Also lent to 1 other node" : `Also lent to ${others} other nodes`
}
