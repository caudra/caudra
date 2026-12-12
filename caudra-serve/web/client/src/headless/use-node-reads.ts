import { useContext, useEffect, useRef, useState } from "react"

import { providerAccountsSources, NODES_AT_ONCE, type ProviderAccountsSource } from "@/provider-accounts/fleet"
import type { NodeId } from "@/lib/node"
import { hubName, listedNodes, StoreContext, type AppState } from "@/store"

const POLL_MS = 60_000
export const OFFLINE = "Offline."

export type NodeRead<Row, Params> = (state: AppState, source: ProviderAccountsSource, params: Params, signal: AbortSignal) => Promise<Row>

/** Reads every node the server lists, or only `only`, a few at a time, and again each minute while `active`. A
 * change of `params`, which must survive JSON, starts over. `read` answers each node, its failure included. */
export function useNodeReads<Row extends { node: NodeId }, Params>(only: NodeId | undefined, active: boolean, read: NodeRead<Row, Params>, params: Params) {
  const store = useContext(StoreContext)!
  const [nodes, setNodes] = useState<Row[] | null>(null)
  const [total, setTotal] = useState(0)
  const [error, setError] = useState<string | null>(null)
  const refresh = useRef<(node: NodeId) => void>(() => {})
  const key = JSON.stringify(params)
  useEffect(() => {
    if (!active) return
    const asked = JSON.parse(key) as Params
    const cancel = new AbortController()
    const pending = new Map<NodeId, AbortController>()
    const rows = new Map<NodeId, Row>()
    let sources: ProviderAccountsSource[] = []
    let waiting: ProviderAccountsSource[] = []
    let timer: ReturnType<typeof setTimeout>
    const publish = () => setNodes(sources.flatMap(({ node }) => rows.get(node) ?? []))
    async function readOne(source: ProviderAccountsSource) {
      const request = new AbortController()
      pending.set(source.node, request)
      const row = await read(store.getState(), source, asked, request.signal)
      if (request.signal.aborted) return
      pending.delete(row.node)
      rows.set(row.node, row)
      publish()
      drain()
    }
    function drain() {
      while (pending.size < NODES_AT_ONCE && waiting.length) void readOne(waiting.shift()!)
    }
    refresh.current = (node) => {
      const source = sources.find((s) => s.node === node)
      if (!source) return
      pending.get(node)?.abort()
      waiting = waiting.filter((s) => s.node !== node)
      void readOne(source)
    }
    async function poll() {
      await store.getState().refreshNodes(cancel.signal)
      if (cancel.signal.aborted) return
      const state = store.getState()
      const next = providerAccountsSources(hubName(state), listedNodes(state), OFFLINE).filter(({ node }) => !only || node === only)
      for (const old of sources) {
        if (next.some((s) => s.node === old.node && s.label === old.label && s.skipped === old.skipped)) continue
        pending.get(old.node)?.abort()
        pending.delete(old.node)
        rows.delete(old.node)
      }
      sources = next
      setTotal(sources.length)
      setError(state.nodesError ? `Could not list linked nodes: ${state.nodesError}` : null)
      publish()
      waiting = sources.filter(({ node }) => !pending.has(node))
      drain()
      timer = setTimeout(() => void poll(), POLL_MS)
    }
    setNodes(null)
    void poll()
    return () => {
      cancel.abort()
      for (const request of pending.values()) request.abort()
      clearTimeout(timer)
      refresh.current = () => {}
    }
  }, [store, only, active, read, key])
  return { nodes, total, error, refresh: (node: NodeId) => refresh.current(node) }
}
