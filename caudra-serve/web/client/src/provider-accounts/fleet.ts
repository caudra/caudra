import { ZodError } from "zod"

import type { ProviderAccounts } from "@/provider-accounts/api"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"

/** How many machines the page asks for their accounts at once. */
export const NODES_AT_ONCE = 4
const NODE_OFFLINE_STATUS = 503
const NOT_MANAGING_KIND = "not_managing"

export const NODE_OFFLINE = "Offline. Its accounts show once it links again."
export const NODE_INCOMPATIBLE = "This node runs a Caudra this server cannot link with. Update Caudra on both machines."
export const NOT_MANAGED = "Another server manages this node."
export const MANAGEMENT_OFF = "No server manages this node. Run caudra link manage on it to hand it to this one."
export const NO_LONGER_MANAGED = "This server no longer manages this node."
export const UNREADABLE = "The server returned unreadable account data."

export interface ProviderAccountsClient {
  list: (node: NodeId, signal?: AbortSignal) => Promise<ProviderAccounts>
  /** Asks the node's subscriptions for new readings. */
  refresh: (node: NodeId, signal?: AbortSignal) => Promise<void>
}

/** A machine the page lists accounts for: the server's own, or a paired node. */
export interface ProviderAccountsSource {
  node: NodeId
  label: string
  /** Why the page asks it nothing now, null when it asks. */
  skipped: string | null
}

/** One machine's accounts as the page last read them. Each machine stands
 * alone: no total adds subscriptions of two machines together. */
export interface NodeProviderAccounts {
  node: NodeId
  label: string
  /** The last list read, kept while a later read fails. */
  providerAccounts: ProviderAccounts | null
  /** When `providerAccounts` was read, by the page's clock. */
  readAt: number | null
  /** Why the latest list is missing, null once it arrived. */
  problem: ProviderAccountsProblem | null
}

/** Why a machine's accounts are missing: `failed` when a read went wrong, not when the machine shares none now. */
export interface ProviderAccountsProblem {
  text: string
  failed: boolean
}

/** The server's own machine, named `hub`, then each paired node that is not revoked. `offline` says why an
 * offline node is skipped, in the words of what the page reads. */
export function providerAccountsSources(hub: string, nodes: readonly LinkedNode[], offline = NODE_OFFLINE): ProviderAccountsSource[] {
  const paired = nodes
    .filter((node) => node.kind === "remote" && node.revoked_at === null)
    .map((node) => ({ node: node.id, label: node.label, skipped: skipReason(node, offline) }))
  return [{ node: SELF_NODE, label: hub, skipped: null }, ...paired]
}

function skipReason(node: LinkedNode, offline: string): string | null {
  if (node.incompatible === true && !node.online) return NODE_INCOMPATIBLE
  if (!node.managed) return node.no_manage ? MANAGEMENT_OFF : NOT_MANAGED
  return node.online ? null : offline
}

/** Why a management read was refused when the node is offline or no longer managed, the reasons that are no
 * failure, else null. */
export function managementRefusal(cause: unknown, offline = NODE_OFFLINE): ProviderAccountsProblem | null {
  if (!(cause instanceof Refused)) return null
  if (cause.status === NODE_OFFLINE_STATUS) return { text: offline, failed: false }
  if (refusedKind(cause.details) === NOT_MANAGING_KIND) return { text: NO_LONGER_MANAGED, failed: false }
  return null
}

/** What a failed read of a machine's accounts tells the user. */
function providerAccountsProblem(cause: unknown): ProviderAccountsProblem {
  const refused = managementRefusal(cause)
  if (refused !== null) return refused
  const text = cause instanceof ZodError || cause instanceof SyntaxError ? UNREADABLE : `Could not load account usage: ${errorMessage(cause)}`
  return { text, failed: true }
}

function refusedKind(details: unknown): unknown {
  return typeof details === "object" && details !== null && "kind" in details ? details.kind : undefined
}

/** Runs `work` on every item, at most `limit` at a time, answering in the items' order. Once `signal`
 * aborts, no item starts and the run rejects with its reason. */
export async function eachAtMost<T, R>(items: readonly T[], limit: number, work: (item: T) => Promise<R>, signal?: AbortSignal): Promise<R[]> {
  const results: R[] = new Array(items.length)
  let next = 0
  async function worker() {
    while (next < items.length && !signal?.aborted) {
      const index = next++
      results[index] = await work(items[index]!)
    }
  }
  await Promise.all(Array.from({ length: Math.min(limit, items.length) }, worker))
  signal?.throwIfAborted()
  return results
}

export interface ReadOptions {
  /** Stops every read and reading request not yet sent, and rejects the whole read. */
  signal?: AbortSignal
  /** Hears each machine's row as soon as it settles, before the rest. */
  onRow?: (row: NodeProviderAccounts) => void
  now?: () => number
}

/** Reads the accounts of every source not skipped, [`NODES_AT_ONCE`] at a time, first asking
 * each for new readings when `requestReading`. A machine that fails keeps what `previous` read of it. */
export function readProviderAccounts(
  client: ProviderAccountsClient,
  sources: readonly ProviderAccountsSource[],
  previous: readonly NodeProviderAccounts[],
  requestReading: boolean,
  { signal, onRow, now = Date.now }: ReadOptions = {},
): Promise<NodeProviderAccounts[]> {
  async function read({ node, label, skipped }: ProviderAccountsSource): Promise<NodeProviderAccounts> {
    const before = previous.find((row) => row.node === node)
    const kept = { node, label, providerAccounts: before?.providerAccounts ?? null, readAt: before?.readAt ?? null }
    if (skipped !== null) return { ...kept, problem: { text: skipped, failed: false } }
    try {
      if (requestReading) await client.refresh(node, signal)
      const providerAccounts = await client.list(node, signal)
      return { node, label, providerAccounts, readAt: now(), problem: null }
    } catch (cause) {
      return { ...kept, problem: providerAccountsProblem(cause) }
    }
  }
  return eachAtMost(sources, NODES_AT_ONCE, async (source) => {
    const row = await read(source)
    if (!signal?.aborted) onRow?.(row)
    return row
  }, signal)
}

/** `rows` with `row` settled in it, in the order of `sources`. A source with no row yet stays out. */
export function settledRow(rows: readonly NodeProviderAccounts[], row: NodeProviderAccounts, sources: readonly ProviderAccountsSource[]): NodeProviderAccounts[] {
  const settled = new Map(rows.map(held => [held.node, held]))
  settled.set(row.node, row)
  const ordered: NodeProviderAccounts[] = []
  for (const { node } of sources) {
    const shown = settled.get(node)
    if (shown) ordered.push(shown)
  }
  return ordered
}
