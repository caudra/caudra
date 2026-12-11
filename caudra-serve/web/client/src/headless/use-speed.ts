import { useContext, useEffect, useRef, useState } from "react"
import { ZodError } from "zod"

import { providerAccountsSources, managementRefusal, NODES_AT_ONCE, type ProviderAccountsSource } from "@/provider-accounts/fleet"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import type { SpeedEndpoint } from "@/speed/api"
import { hubName, listedNodes, StoreContext, type AppState } from "@/store"

const POLL_MS = 60_000
const UNSUPPORTED = "Speed estimates are not supported on this node."
const OFFLINE = "Offline."

export interface NodeSpeed {
  node: NodeId
  label: string
  problem: string | null
  endpoints: SpeedEndpoint[]
  canReset: boolean
}

async function readNode(state: AppState, { node, label, skipped }: ProviderAccountsSource, signal: AbortSignal): Promise<NodeSpeed> {
  const unavailable = (problem: string) => ({ node, label, problem, endpoints: [], canReset: false })
  if (skipped) return unavailable(skipped)
  try {
    const ops = await state.settingsClient.operations(node, signal)
    if (!ops.includes("speed.read")) return unavailable(UNSUPPORTED)
    const { endpoints } = await state.speedClient.report(node, signal)
    return { node, label, endpoints, canReset: ops.includes("speed.reset"), problem: null }
  } catch (cause) {
    const refused = managementRefusal(cause, OFFLINE)
    if (refused) return unavailable(refused.text)
    if (cause instanceof Refused && cause.status === 404) return unavailable(UNSUPPORTED)
    if (cause instanceof SyntaxError || cause instanceof ZodError) return unavailable("The node returned unreadable speed data.")
    return unavailable(`Could not load speed estimates: ${errorMessage(cause)}`)
  }
}

export function useSpeed(only: NodeId | undefined, active: boolean) {
  const store = useContext(StoreContext)!
  const [nodes, setNodes] = useState<NodeSpeed[] | null>(null)
  const [total, setTotal] = useState(0)
  const [error, setError] = useState<string | null>(null)
  const refresh = useRef<(node: NodeId) => void>(() => {})
  useEffect(() => {
    if (!active) return
    const cancel = new AbortController()
    const pending = new Map<NodeId, AbortController>()
    const rows = new Map<NodeId, NodeSpeed>()
    let sources: ProviderAccountsSource[] = []
    let waiting: ProviderAccountsSource[] = []
    let timer: ReturnType<typeof setTimeout>
    const publish = () => setNodes(sources.flatMap(({ node }) => rows.get(node) ?? []))
    async function read(source: ProviderAccountsSource) {
      const request = new AbortController()
      pending.set(source.node, request)
      const row = await readNode(store.getState(), source, request.signal)
      if (request.signal.aborted) return
      pending.delete(row.node)
      rows.set(row.node, row)
      publish()
      drain()
    }
    function drain() {
      while (pending.size < NODES_AT_ONCE && waiting.length) void read(waiting.shift()!)
    }
    refresh.current = (node) => {
      const source = sources.find((s) => s.node === node)
      if (!source) return
      pending.get(node)?.abort()
      waiting = waiting.filter((s) => s.node !== node)
      void read(source)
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
  }, [store, only, active])
  return { nodes, total, error, refresh: (node: NodeId) => refresh.current(node) }
}
