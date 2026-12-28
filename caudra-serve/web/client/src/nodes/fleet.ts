import type { ProviderAccount } from "@/provider-accounts/api"
import { MANAGEMENT_OFF, NOT_MANAGED, type NodeProviderAccounts } from "@/provider-accounts/fleet"
import { lowestLeft } from "@/provider-accounts/usage"
import { ENV_TITLE, NODE_ENV_TITLE } from "@/env/text"
import { SELF_NODE } from "@/lib/node"
import { LIBRARY_TITLE } from "@/library/text"
import { MEMORY_TITLE } from "@/memory/text"
import type { LinkedNode } from "@/nodes/api"
import { PROVIDERS } from "@/providers/text"

const PERCENT = new Intl.NumberFormat("en", { maximumFractionDigits: 0 })

/** The pages each node has, in the order its tabs show them. */
export const NODE_SECTIONS = ["overview", "usage", "providers", "models", "mcp", "env", "library", "memory", "settings"] as const
export type NodeSection = (typeof NODE_SECTIONS)[number]
const NODE_SECTION_LABELS: Record<NodeSection, string> = { overview: "Overview", usage: "Usage", models: "Models", providers: PROVIDERS, mcp: "MCP", env: NODE_ENV_TITLE, library: LIBRARY_TITLE, memory: MEMORY_TITLE, settings: "Settings" }

/** The name of `section` on the pages of `node`. The hub's secrets have a page of their own, so its variables are named alone. */
export const nodeSectionLabel = (section: NodeSection, node: string | null) =>
  section === "env" && node === SELF_NODE ? ENV_TITLE : NODE_SECTION_LABELS[section]

/** What a hub may do on a paired node: change its settings and read its accounts, or only work with its sessions. */
export type Management = "managed" | "operational" | "opted_out"
export const MANAGEMENT_TEXT: Record<Management, { label: string; detail: string }> = {
  managed: { label: "Managed", detail: "This server manages the node and reads its provider accounts." },
  operational: { label: "Operational", detail: NOT_MANAGED },
  opted_out: { label: "Not managed", detail: MANAGEMENT_OFF },
}
export const NEEDS_ATTENTION = "Needs attention"
export const PROVIDER_ACCOUNT_SPENT = "A provider account's quota is spent"
export const PROVIDER_ACCOUNT_LOW = "A provider account's quota is low"
export const PROVIDER_ACCOUNTS_FAILED = "Reading its provider accounts failed"
export const LOADING_PROVIDER_ACCOUNTS = "Loading accounts…"
export const REVOKED_PROVIDER_ACCOUNTS = "You revoked this node, so this server no longer reads its provider accounts."
export const PROVIDER_ACCOUNTS_NOT_READ = "This server does not read this machine's provider accounts."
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
export function quotaSummary(row: NodeProviderAccounts | undefined): string | null {
  const providerAccounts = row?.providerAccounts?.providers.flatMap((provider) => provider.accounts)
  if (providerAccounts === undefined) return row?.problem?.text ?? null
  if (providerAccounts.length === 0) return "No provider accounts"
  const lowest = lowestLeft(providerAccounts)
  const counted = providerAccounts.length === 1 ? "1 provider account" : `${providerAccounts.length} provider accounts`
  return lowest === null ? counted : `${counted} · lowest ${PERCENT.format(lowest)}% left`
}

/** Why a machine needs its owner: a version unlike the hub's, a spent or low quota, or accounts that failed to read. */
export function attention(skew: string | null, row: NodeProviderAccounts | undefined): string[] {
  const states = new Set<ProviderAccount["state"]>(row?.providerAccounts?.providers.flatMap((provider) => provider.accounts.map((providerAccount) => providerAccount.state)))
  return [
    skew,
    states.has("spent") && PROVIDER_ACCOUNT_SPENT,
    states.has("low") && PROVIDER_ACCOUNT_LOW,
    row?.problem?.failed && PROVIDER_ACCOUNTS_FAILED,
  ].filter((reason): reason is string => typeof reason === "string")
}

/** The rows whose label or id holds every word of `query`. */
export function matchingNodes<T extends { id: string; label: string }>(rows: readonly T[], query: string): T[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  return rows.filter((row) => words.every((word) => `${row.label} ${row.id}`.toLowerCase().includes(word)))
}
