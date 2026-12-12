import { useContext, useEffect, useRef, useState } from "react"

import { providerAccountsSources } from "@/provider-accounts/fleet"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import { hubName, listedNodes, StoreContext, useApp } from "@/store"
import type { SessionDetail } from "@/usage/api"
import { mergeUsage, nodesUnlisted, readUsage, sessionProblem, USAGE_OFFLINE, type FleetUsage } from "@/usage/fleet"
import { browserZone, chosenNodes, DEFAULT_SPLIT, loadKey, usageParams, type UsageSearch } from "@/usage/query"

export const USAGE_POLL_MS = 60_000

/** The last usage a load answered, kept while the next one runs, and why the last load failed. */
interface UsageView {
  data: FleetUsage | null
  /** What `data` answered: the search's load key and the machine it was read of. */
  answered: string | null
  busy: boolean
  error: string | null
}

/**
 * The usage `search` asks for, of `only` that machine or of every machine the server reads and the search names,
 * loaded as the page opens, when the search changes what to read, on `refresh`, and every minute while `active`.
 * A load the search outdates is cancelled, and the last answer stays on the page while the next one runs, `stale`
 * when the search asks for something else. A poll waits a minute after the last answer of the same search, and a
 * search with no answer yet loads at once.
 */
export function useUsage(search: UsageSearch, only: NodeId | undefined, active: boolean) {
  const store = useContext(StoreContext)!
  const client = useApp((state) => state.usageClient)
  const [view, setView] = useState<UsageView>({ data: null, answered: null, busy: true, error: null })
  const [generation, setGeneration] = useState(0)
  const searchNow = useRef(search)
  searchNow.current = search
  const answeredAt = useRef<{ id: string; at: number } | null>(null)
  const query = `${loadKey(search)} ${only ?? ""}`
  const id = `${query} ${generation}`

  useEffect(() => {
    if (!active) return
    const cancel = new AbortController()
    let timer: ReturnType<typeof setTimeout> | undefined
    async function load(fresh: boolean) {
      setView((shown) => ({ ...shown, busy: true }))
      try {
        const listing = fresh || store.getState().nodeListing === null
        if (listing) await store.getState().refreshNodes()
        const state = store.getState()
        const unlisted = listing && state.nodesError !== null ? nodesUnlisted(state.nodesError) : null
        const search = searchNow.current
        const sources = chosenNodes(providerAccountsSources(hubName(state), listedNodes(state), USAGE_OFFLINE), only === undefined ? search : { node: [only] })
        const params = usageParams(search, Date.now(), browserZone())
        const { read, coverage } = await readUsage(client, sources, params, cancel.signal)
        if (cancel.signal.aborted) return
        answeredAt.current = { id, at: Date.now() }
        setView({ data: mergeUsage(read, coverage, params, search.split ?? DEFAULT_SPLIT, unlisted), answered: query, busy: false, error: null })
      } catch (cause) {
        if (!cancel.signal.aborted) setView((shown) => ({ ...shown, busy: false, error: errorMessage(cause) }))
      }
    }
    const cycle = (fresh: boolean) => load(fresh).then(() => {
      if (!cancel.signal.aborted) timer = setTimeout(() => void cycle(true), USAGE_POLL_MS)
    })
    const shown = answeredAt.current
    const wait = shown?.id === id ? Math.max(0, shown.at + USAGE_POLL_MS - Date.now()) : 0
    if (wait === 0) void cycle(generation > 0)
    else timer = setTimeout(() => void cycle(true), wait)
    return () => {
      cancel.abort()
      clearTimeout(timer)
    }
  }, [store, client, id, only, active, generation])

  return { ...view, stale: view.answered !== null && view.answered !== query, refresh: () => setGeneration((current) => current + 1) }
}

export type SessionView = { state: "loading" } | { state: "failed"; message: string } | { state: "ready"; detail: SessionDetail }

/** The usage one session on `node` recorded, read when the node or the id changes. */
export function useUsageSession(node: NodeId, id: string): SessionView {
  const client = useApp((state) => state.usageClient)
  const [view, setView] = useState<SessionView>({ state: "loading" })
  useEffect(() => {
    const cancel = new AbortController()
    setView({ state: "loading" })
    client.session(node, id, cancel.signal).then(
      (detail) => { if (!cancel.signal.aborted) setView({ state: "ready", detail }) },
      (cause: unknown) => { if (!cancel.signal.aborted) setView({ state: "failed", message: sessionProblem(cause) }) },
    )
    return () => cancel.abort()
  }, [client, node, id])
  return view
}
