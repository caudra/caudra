import type { Account } from "@/accounts/api"
import { MANAGEMENT_OFF, NOT_MANAGED, type NodeAccounts } from "@/accounts/fleet"
import { lowestLeft } from "@/accounts/usage"
import type { LinkedNode } from "@/nodes/api"

const PERCENT = new Intl.NumberFormat("en", { maximumFractionDigits: 0 })

/** The pages each node has, in the order its tabs show them. */
export const NODE_SECTIONS = ["overview", "accounts", "models", "mcp", "settings"] as const
export type NodeSection = (typeof NODE_SECTIONS)[number]
export const NODE_SECTION_LABELS: Record<NodeSection, string> = { overview: "Overview", accounts: "Accounts", models: "Models", mcp: "MCP", settings: "Settings" }

/** What a hub may do on a paired node: change its settings and read its accounts, or only work with its sessions. */
export type Management = "managed" | "operational" | "opted_out"
export const MANAGEMENT_TEXT: Record<Management, { label: string; detail: string }> = {
  managed: { label: "Managed", detail: "This server manages the node and reads its accounts." },
  operational: { label: "Operational", detail: NOT_MANAGED },
  opted_out: { label: "Not managed", detail: MANAGEMENT_OFF },
}
export const NEEDS_ATTENTION = "Needs attention"
export const ACCOUNT_SPENT = "An account's quota is spent"
export const ACCOUNT_LOW = "An account's quota is low"
export const ACCOUNTS_FAILED = "Reading its accounts failed"
export const LOADING_ACCOUNTS = "Loading accounts…"
export const REVOKED_ACCOUNTS = "You revoked this node, so this server no longer reads its accounts."
export const ACCOUNTS_NOT_READ = "This server does not read this machine's accounts."
export const LOADING_SETTINGS = "Loading settings…"
export const NODE_PAGES = "Pages of nodes"
export const selectNode = (label: string) => `Select ${label}`
/** The box that chooses every node a search leaves, on every page, saying how many. */
export const selectAll = (count: number, searching: boolean) => `Select all ${count}${searching ? " matching" : ""}`

/** How far the hub manages `node`: null for a process of its own machine, which it always does. */
export function management(node: Pick<LinkedNode, "kind" | "managed" | "no_manage">): Management | null {
  if (node.kind === "local") return null
  if (node.managed) return "managed"
  return node.no_manage ? "opted_out" : "operational"
}

/** One line on a machine's quotas: how many accounts it has and the least any has left. Each machine stands
 * alone, so no figure adds subscriptions of two machines. Null while nothing was read. */
export function quotaSummary(row: NodeAccounts | undefined): string | null {
  const accounts = row?.accounts?.providers.flatMap((provider) => provider.accounts)
  if (accounts === undefined) return row?.problem?.text ?? null
  if (accounts.length === 0) return "No provider accounts"
  const lowest = lowestLeft(accounts)
  const counted = accounts.length === 1 ? "1 account" : `${accounts.length} accounts`
  return lowest === null ? counted : `${counted} · lowest ${PERCENT.format(lowest)}% left`
}

/** Why a machine needs its owner: a version unlike the hub's, a spent or low quota, or accounts that failed to read. */
export function attention(skew: string | null, row: NodeAccounts | undefined): string[] {
  const states = new Set<Account["state"]>(row?.accounts?.providers.flatMap((provider) => provider.accounts.map((account) => account.state)))
  return [
    skew,
    states.has("spent") && ACCOUNT_SPENT,
    states.has("low") && ACCOUNT_LOW,
    row?.problem?.failed && ACCOUNTS_FAILED,
  ].filter((reason): reason is string => typeof reason === "string")
}

/** The rows whose label or id holds every word of `query`. */
export function matchingNodes<T extends { id: string; label: string }>(rows: readonly T[], query: string): T[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  return rows.filter((row) => words.every((word) => `${row.label} ${row.id}`.toLowerCase().includes(word)))
}
