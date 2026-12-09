import { useContext, useEffect, useState } from "react"
import { ZodError } from "zod"

import { credentialsSources, eachAtMost, managementRefusal, NODES_AT_ONCE } from "@/credentials/fleet"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import type { SpeedEndpoint } from "@/speed/api"
import { hubName, listedNodes, StoreContext } from "@/store"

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

export function useSpeed(only: NodeId | undefined, active: boolean) {
  const store = useContext(StoreContext)!
  const [nodes, setNodes] = useState<NodeSpeed[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [revision, setRevision] = useState(0)
  useEffect(() => {
    if (!active) return
    const cancel = new AbortController()
    const { signal } = cancel
    let timer: ReturnType<typeof setTimeout>
    async function load() {
      try {
        await store.getState().refreshNodes()
        signal.throwIfAborted()
        const state = store.getState()
        const sources = credentialsSources(hubName(state), listedNodes(state), OFFLINE).filter(({ node }) => !only || node === only)
        const result = await eachAtMost(sources, NODES_AT_ONCE, async ({ node, label, skipped }): Promise<NodeSpeed> => {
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
        }, signal)
        if (!signal.aborted) {
          setNodes(result)
          setError(state.nodesError ? `Could not list linked nodes: ${state.nodesError}` : null)
        }
      } catch (cause) {
        if (!signal.aborted) setError(errorMessage(cause))
      } finally {
        if (!signal.aborted) timer = setTimeout(() => void load(), POLL_MS)
      }
    }
    void load()
    return () => { cancel.abort(); clearTimeout(timer) }
  }, [store, only, active, revision])
  return { nodes, error, refresh: () => setRevision((value) => value + 1) }
}
