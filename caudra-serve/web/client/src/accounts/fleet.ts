import { ZodError } from "zod"

import type { Accounts } from "@/accounts/api"
import { featureNotice } from "@/connection/compatibility"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"

/** How many machines the page asks for their accounts at once. */
export const NODES_AT_ONCE = 4
const NODE_OFFLINE_STATUS = 503
const NOT_FOUND_STATUS = 404
const NOT_MANAGING_KIND = "not_managing"

export const NODE_OFFLINE = "Offline. Its accounts show once it links again."
export const NODE_INCOMPATIBLE = "This node runs a Caudra this server cannot link with. Update Caudra on both machines."
export const NOT_MANAGED = "Another server manages this node."
export const MANAGEMENT_OFF = "This node does not let a server manage it. Run caudra link manage on it to hand it to this one."
export const UNREADABLE = "The server returned unreadable account data."

export interface AccountsClient {
  list: (node: NodeId, signal?: AbortSignal) => Promise<Accounts>
  /** Asks the node's subscriptions for new readings. */
  refresh: (node: NodeId, signal?: AbortSignal) => Promise<void>
}

/** A machine the page lists accounts for: the server's own, or a paired node. */
export interface AccountsSource {
  node: NodeId
  label: string
  /** Why the page asks it nothing now, null when it asks. */
  skipped: string | null
}

/** One machine's accounts as the page last read them. Each machine stands
 * alone: no total adds subscriptions of two machines together. */
export interface NodeAccounts {
  node: NodeId
  label: string
  /** The last list read, kept while a later read fails. */
  accounts: Accounts | null
  /** When `accounts` was read, by the page's clock. */
  readAt: number | null
  /** Why the latest list is missing, null once it arrived. */
  problem: AccountsProblem | null
}

/** Why a machine's accounts are missing: `failed` when a read went wrong, not when the machine shares none now. */
export interface AccountsProblem {
  text: string
  failed: boolean
}

/** The server's own machine, named `hub`, then each paired node that is not revoked. */
export function accountsSources(hub: string, nodes: readonly LinkedNode[]): AccountsSource[] {
  const paired = nodes
    .filter((node) => node.kind === "remote" && node.revoked_at === null)
    .map((node) => ({ node: node.id, label: node.label, skipped: skipReason(node) }))
  return [{ node: SELF_NODE, label: hub, skipped: null }, ...paired]
}

function skipReason(node: LinkedNode): string | null {
  if (node.incompatible === true && !node.online) return NODE_INCOMPATIBLE
  if (!node.managed) return node.no_manage ? MANAGEMENT_OFF : NOT_MANAGED
  return node.online ? null : NODE_OFFLINE
}

/** What a failed read of `node`'s accounts tells the user. Only the server's own machine can lack the route: a
 * node old enough to lack it speaks another wire version, which the hub lists as incompatible and this skips. */
export function accountsProblem(cause: unknown, node: NodeId): AccountsProblem {
  if (cause instanceof Refused) {
    if (cause.status === NODE_OFFLINE_STATUS) return { text: NODE_OFFLINE, failed: false }
    if (cause.status === NOT_FOUND_STATUS && node === SELF_NODE) return { text: featureNotice("account usage"), failed: false }
    if (refusedKind(cause.details) === NOT_MANAGING_KIND) return { text: NOT_MANAGED, failed: false }
  }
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
  onRow?: (row: NodeAccounts) => void
  now?: () => number
}

/** Reads the accounts of every source not skipped, [`NODES_AT_ONCE`] at a time, first asking
 * each for new readings when `requestReading`. A machine that fails keeps what `previous` read of it. */
export function readAccounts(
  client: AccountsClient,
  sources: readonly AccountsSource[],
  previous: readonly NodeAccounts[],
  requestReading: boolean,
  { signal, onRow, now = Date.now }: ReadOptions = {},
): Promise<NodeAccounts[]> {
  async function read({ node, label, skipped }: AccountsSource): Promise<NodeAccounts> {
    const before = previous.find((row) => row.node === node)
    const kept = { node, label, accounts: before?.accounts ?? null, readAt: before?.readAt ?? null }
    if (skipped !== null) return { ...kept, problem: { text: skipped, failed: false } }
    try {
      if (requestReading) await client.refresh(node, signal)
      const accounts = await client.list(node, signal)
      return { node, label, accounts, readAt: now(), problem: null }
    } catch (cause) {
      return { ...kept, problem: accountsProblem(cause, node) }
    }
  }
  return eachAtMost(sources, NODES_AT_ONCE, async (source) => {
    const row = await read(source)
    if (!signal?.aborted) onRow?.(row)
    return row
  }, signal)
}

/** `rows` with `row` settled in it, in the order of `sources`. A source with no row yet stays out. */
export function settledRow(rows: readonly NodeAccounts[], row: NodeAccounts, sources: readonly AccountsSource[]): NodeAccounts[] {
  return sources.flatMap(({ node }) => {
    const shown = node === row.node ? row : rows.find((held) => held.node === node)
    return shown ? [shown] : []
  })
}
