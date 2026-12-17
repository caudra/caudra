import type { StateCreator } from "zustand/vanilla"

import type { FleetReply } from "@/hub-provider-accounts/api"
import { Refused } from "@/lib/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { ProviderAccounts } from "@/provider-accounts/api"
import { managementRefusal, NODES_AT_ONCE, NO_LONGER_MANAGED } from "@/provider-accounts/fleet"
import type { AppState } from "@/store"
import { SignedOut } from "@/store/shell"

export const QUOTA_POLL_MS = 60_000
const MAX_FAILURES = 4
const FORBIDDEN = 403
const NOT_FOUND = 404

interface Snapshot<T> {
  value?: T
  failures: number
  due: number
}

export interface QuotaState {
  quotaHub: Snapshot<FleetReply> | null
  quotaNodes: Partial<Record<NodeId, Snapshot<ProviderAccounts>>>
  quotaList: (node: NodeId, signal?: AbortSignal, invalidate?: boolean) => Promise<ProviderAccounts>
  quotaFleet: (signal?: AbortSignal, invalidate?: boolean) => Promise<FleetReply>
}

interface Flight<T> {
  promise: Promise<T>
  cancel: AbortController
  consumers: number
}

function quotaAccessLost(cause: unknown) {
  return cause instanceof SignedOut || (cause instanceof Refused && [FORBIDDEN, NOT_FOUND].includes(cause.status)) || managementRefusal(cause)?.text === NO_LONGER_MANAGED
}

function snapshot<T>(previous: Snapshot<T> | null | undefined, value?: T): Snapshot<T> {
  const failures = value === undefined ? Math.min(MAX_FAILURES, (previous?.failures ?? 0) + 1) : 0
  return { failures, value: value ?? previous?.value, due: Date.now() + QUOTA_POLL_MS * 2 ** failures }
}

/** A GET belongs to all its readers. Closing a page shouldn't cancel the shell's copy, or vice versa.
 * A read after a write/refresh supersedes the earlier generation, even for transports ignoring abort. */
export const createQuotaSlice: StateCreator<AppState, [], [], QuotaState> = (set, get, store) => {
  const flights = new Map<NodeId | null, Flight<unknown>>()
  const waiting: (() => void)[] = []
  let running = 0
  async function bounded<T>(read: () => Promise<T>): Promise<T> {
    if (running >= NODES_AT_ONCE) await new Promise<void>(resolve => waiting.push(resolve))
    else running++
    try {
      return await read()
    } finally {
      const next = waiting.shift()
      if (next) next()
      else running--
    }
  }

  function clear() {
    for (const flight of flights.values()) flight.cancel.abort()
    flights.clear()
    set({ quotaNodes: {}, quotaHub: null })
  }
  store.subscribe((state, before) => {
    if ((state.connection === "signed-out" && before.connection !== "signed-out") || state.info?.node_id !== before.info?.node_id) {
      clear()
      return
    }
    if (state.nodeListing === before.nodeListing || !state.nodeListing) return
    const allowed = new Set([SELF_NODE])
    if (state.nodeListing.kind === "listed") {
      for (const node of state.nodeListing.nodes) if (node.managed && node.revoked_at === null) allowed.add(node.id)
    }
    for (const [node, pending] of flights) if (node && !allowed.has(node)) pending.cancel.abort()
    const nodes = { ...state.quotaNodes }
    let changed = false
    for (const node of Object.keys(nodes) as NodeId[]) {
      if (!allowed.has(node)) {
        delete nodes[node]
        changed = true
      }
    }
    if (changed) set({ quotaNodes: nodes })
  })

  async function shared<T>(node: NodeId | null, signal: AbortSignal | undefined, invalidate: boolean | undefined, read: (signal: AbortSignal) => Promise<T>, publish: (result?: T, denied?: boolean) => void): Promise<T> {
    signal?.throwIfAborted()
    if (get().connection === "signed-out") throw new SignedOut()
    let flight = flights.get(node) as Flight<T> | undefined
    if (invalidate) flight?.cancel.abort()
    if (!flight || flight.cancel.signal.aborted) {
      const cancel = new AbortController()
      const run = async () => {
        cancel.signal.throwIfAborted()
        const value = await read(cancel.signal)
        cancel.signal.throwIfAborted()
        publish(value)
        return value
      }
      const promise = (node === null ? run() : bounded(run)).catch((error: unknown) => {
        if (!cancel.signal.aborted) {
          if (error instanceof SignedOut) {
            clear()
            void get().refresh()
          } else publish(undefined, quotaAccessLost(error))
        }
        throw error
      }).finally(() => {
        if (flights.get(node)?.cancel === cancel) flights.delete(node)
      })
      flight = { promise, cancel, consumers: 0 }
      flights.set(node, flight)
    }
    flight.consumers++
    const release = () => { if (--flight.consumers === 0 && flights.get(node) === flight) flight.cancel.abort() }
    signal?.addEventListener("abort", release, { once: true })
    try {
      const result = await flight.promise
      signal?.throwIfAborted()
      return result
    } finally {
      signal?.removeEventListener("abort", release)
      if (!signal?.aborted) release()
    }
  }

  return {
    quotaHub: null,
    quotaNodes: {},
    quotaList: (node, signal, invalidate) => shared(node, signal, invalidate,
      cancel => get().providerAccountsClient.list(node, cancel),
      (value, denied) => set(state => ({ quotaNodes: { ...state.quotaNodes, [node]: snapshot(denied ? null : state.quotaNodes[node], value) } }))),
    quotaFleet: (signal, invalidate) => shared(null, signal, invalidate,
      cancel => get().hubProviderAccountsClient.fleet(cancel),
      (value, denied) => set(state => ({ quotaHub: snapshot(denied ? null : state.quotaHub, value) }))),
  }
}
