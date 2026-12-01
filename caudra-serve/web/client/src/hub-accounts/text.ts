import { readingAge } from "@/accounts/usage"
import type { HubAccountKind, HubReading, Login, LoginChoice, LoginMethod, QuotaReading } from "@/hub-accounts/api"

const MS_PER_SECOND = 1000
export const HUB_ACCOUNTS = "Accounts"

/** Names for the providers whose slug reads poorly on its own. Every other provider shows its slug. */
const PROVIDER_NAMES: Record<string, string> = {
  anthropic: "Anthropic",
  openai: "OpenAI",
  xai: "xAI",
  copilot: "GitHub Copilot",
  "copilot-enterprise": "GitHub Enterprise",
}
export const METHOD_LABELS: Record<LoginMethod, string> = { subscription: "Subscription", device: "Device code", browser: "Browser", api_key: "API key" }
export const KEY_OPTIONAL = "Key optional"
export const SOURCE_LABELS: Record<LoginChoice["source"], string> = { built_in: "Built-in", custom: "Custom", catalog: "Catalog" }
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
  return PROVIDER_NAMES[provider] ?? provider
}

/** The choices whose name or slug holds every word of `query`, in the order the hub listed them. */
export function matchingChoices(choices: readonly LoginChoice[], query: string): LoginChoice[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  return choices.filter((choice) => {
    const named = `${choice.name} ${choice.provider} ${providerName(choice.provider)}`.toLowerCase()
    return words.every((word) => named.includes(word))
  })
}

export const ENTERPRISE_HOST_EMPTY = "Enter the host name, such as company or company.ghe.com."
export const ENTERPRISE_HOST_INSECURE = "Use https://, or the host name alone."
export const ENTERPRISE_HOST_MALFORMED = "Enter the host name alone, with no path, port, or spaces."
export const ENTERPRISE_HOST_PUBLIC = "github.com is public GitHub. Choose GitHub Copilot instead."
const HOST_NAME = /^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*$/i
const PUBLIC_GITHUB = /^(.+\.)?github\.com$/i
const HTTPS_PREFIX = /^https:\/\//i
const HTTP_PREFIX = /^http:\/\//i

/** Why `host` is no GitHub Enterprise host name, or null when it may be one. The hub checks it again. */
export function enterpriseHostProblem(host: string): string | null {
  const given = host.trim()
  if (HTTP_PREFIX.test(given)) return ENTERPRISE_HOST_INSECURE
  const name = given.replace(HTTPS_PREFIX, "").replace(/\/$/, "")
  if (name === "") return ENTERPRISE_HOST_EMPTY
  if (!HOST_NAME.test(name)) return ENTERPRISE_HOST_MALFORMED
  if (PUBLIC_GITHUB.test(name)) return ENTERPRISE_HOST_PUBLIC
  return null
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
