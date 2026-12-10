import type { Credential } from "@/credentials/api"
import { MANAGEMENT_OFF, NOT_MANAGED, type NodeCredentials } from "@/credentials/fleet"
import { lowestLeft } from "@/credentials/usage"
import { ENV_TITLE } from "@/env/text"
import { LIBRARY_TITLE } from "@/library/text"
import { MEMORY_TITLE } from "@/memory/text"
import type { LinkedNode } from "@/nodes/api"
import { PROVIDERS } from "@/providers/text"

const PERCENT = new Intl.NumberFormat("en", { maximumFractionDigits: 0 })

/** The pages each node has, in the order its tabs show them. */
export const NODE_SECTIONS = ["overview", "usage", "credentials", "models", "providers", "mcp", "env", "library", "memory", "settings"] as const
export type NodeSection = (typeof NODE_SECTIONS)[number]
export const NODE_SECTION_LABELS: Record<NodeSection, string> = { overview: "Overview", usage: "Usage", credentials: "Credentials", models: "Models", providers: PROVIDERS, mcp: "MCP", env: ENV_TITLE, library: LIBRARY_TITLE, memory: MEMORY_TITLE, settings: "Settings" }

/** What a hub may do on a paired node: change its settings and read its credentials, or only work with its sessions. */
export type Management = "managed" | "operational" | "opted_out"
export const MANAGEMENT_TEXT: Record<Management, { label: string; detail: string }> = {
  managed: { label: "Managed", detail: "This server manages the node and reads its credentials." },
  operational: { label: "Operational", detail: NOT_MANAGED },
  opted_out: { label: "Not managed", detail: MANAGEMENT_OFF },
}
export const NEEDS_ATTENTION = "Needs attention"
export const CREDENTIAL_SPENT = "A credential's quota is spent"
export const CREDENTIAL_LOW = "A credential's quota is low"
export const CREDENTIALS_FAILED = "Reading its credentials failed"
export const LOADING_CREDENTIALS = "Loading credentials…"
export const REVOKED_CREDENTIALS = "You revoked this node, so this server no longer reads its credentials."
export const CREDENTIALS_NOT_READ = "This server does not read this machine's credentials."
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

/** One line on a machine's quotas: how many credentials it has and the least any has left. Each machine stands
 * alone, so no figure adds subscriptions of two machines. Null while nothing was read. */
export function quotaSummary(row: NodeCredentials | undefined): string | null {
  const credentials = row?.credentials?.providers.flatMap((provider) => provider.credentials)
  if (credentials === undefined) return row?.problem?.text ?? null
  if (credentials.length === 0) return "No provider credentials"
  const lowest = lowestLeft(credentials)
  const counted = credentials.length === 1 ? "1 credential" : `${credentials.length} credentials`
  return lowest === null ? counted : `${counted} · lowest ${PERCENT.format(lowest)}% left`
}

/** Why a machine needs its owner: a version unlike the hub's, a spent or low quota, or credentials that failed to read. */
export function attention(skew: string | null, row: NodeCredentials | undefined): string[] {
  const states = new Set<Credential["state"]>(row?.credentials?.providers.flatMap((provider) => provider.credentials.map((credential) => credential.state)))
  return [
    skew,
    states.has("spent") && CREDENTIAL_SPENT,
    states.has("low") && CREDENTIAL_LOW,
    row?.problem?.failed && CREDENTIALS_FAILED,
  ].filter((reason): reason is string => typeof reason === "string")
}

/** The rows whose label or id holds every word of `query`. */
export function matchingNodes<T extends { id: string; label: string }>(rows: readonly T[], query: string): T[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  return rows.filter((row) => words.every((word) => `${row.label} ${row.id}`.toLowerCase().includes(word)))
}
