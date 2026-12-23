import type { ProviderAccount, ProviderAccountPool } from "@/provider-accounts/api"
import { turnDetails } from "@/chat/turn/facts"
import type { UsageTotals } from "@/chat/turns"

const MINUTE = 60
const HOUR = 60 * MINUTE
const DAY = 24 * HOUR
const PERCENT = new Intl.NumberFormat("en", { maximumFractionDigits: 1 })
const DAY_OF_YEAR = new Intl.DateTimeFormat(undefined, { day: "numeric", month: "short" })
const WHOLE = 100

export const providerAccountStates: Record<ProviderAccount["state"], string> = { healthy: "Healthy", low: "Low", spent: "Spent", signed_out: "Signed out", hub_unreachable: "Hub unreachable" }
export const NO_PROVIDER_ACCOUNTS = "This server has no provider accounts."
export const NODE_NO_PROVIDER_ACCOUNTS = "This node has no provider accounts."
export const LEND_ONLY = "Lend only"
export const LEND_ONLY_DETAIL = "This server's own sessions never use it. It still lends it to the nodes you assign it to."

/** An account's name as Caudra lists it: a hub account's own name, marked as the hub's. */
export function providerAccountName(providerAccount: Pick<ProviderAccount, "name" | "hub_provider_account">) {
  return providerAccount.hub_provider_account === undefined ? providerAccount.name : `${providerAccount.hub_provider_account} (hub)`
}

export type QuotaTier = "healthy" | "low" | "spent"
export type Thresholds = Pick<ProviderAccountPool, "switch_below" | "prefer_below">

/** A window's tier as the terminal's `/providers` colours it: spent below the provider's `switch_below` share left,
 * low below `prefer_below`. */
export function quotaTier(usedPercent: number, { switch_below, prefer_below }: Thresholds): QuotaTier {
  const left = Math.min(WHOLE, Math.max(0, WHOLE - usedPercent))
  if (left < switch_below) return "spent"
  return left < prefer_below ? "low" : "healthy"
}

export function windowUsage(label: string, used: number) {
  return `${label} · ${PERCENT.format(used)}% used`
}

function duration(seconds: number) {
  if (seconds < MINUTE) return "less than a minute"
  if (seconds < HOUR) return `${Math.floor(seconds / MINUTE)} min`
  if (seconds < DAY) return `${Math.floor(seconds / HOUR)} h`
  return `${Math.floor(seconds / DAY)} d`
}

export function resetText(at: string | null, now = Date.now()) {
  if (at === null) return "Reset time unknown"
  const seconds = (Date.parse(at) - now) / 1000
  return seconds > 0 ? `Resets in ${duration(seconds)}` : "Reset"
}

export function readingAge(seconds: number | null) {
  return seconds === null ? "No quota reading" : `Read ${duration(seconds)} ago`
}

/** The day an account's login ends or ended, null while its provider has not said. */
export function loginEndDate({ state, login_ends_at }: Pick<ProviderAccount, "state" | "login_ends_at">) {
  if (login_ends_at === undefined) return null
  return `Login ${state === "signed_out" ? "ended" : "ends"} ${DAY_OF_YEAR.format(Date.parse(login_ends_at))}`
}

export function loginEndText({ ended, endsAt }: { ended: boolean; endsAt: number }, now = Date.now()) {
  return ended ? "Login ended" : `Login ends in ${duration(Math.max(0, (endsAt - now) / 1000))}`
}

/** When the page last listed a machine's accounts, which a failed read since leaves shown. */
export function listedAge(readAt: number, now = Date.now()) {
  return `Listed ${duration(Math.max(0, (now - readAt) / 1000))} ago`
}

export function lowestLeft(providerAccounts: readonly Pick<ProviderAccount, "left_percent">[]) {
  let lowest: number | null = null
  for (const { left_percent } of providerAccounts) {
    if (left_percent !== null && (lowest === null || left_percent < lowest)) lowest = left_percent
  }
  return lowest
}

export function sessionUsage(totals?: UsageTotals) {
  if (!totals?.reports) return []
  return turnDetails({ running: false, tokens: totals, costUsd: totals.priced ? totals.costUsd : undefined })
}

/** How full the context window is, as a whole share of 100. */
export function contextPercent(usage: { used: number; size: number }): number {
  return usage.size > 0 ? Math.min(WHOLE, Math.round((usage.used / usage.size) * WHOLE)) : 0
}
