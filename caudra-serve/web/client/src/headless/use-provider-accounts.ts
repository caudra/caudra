import { useContext, useEffect, useRef, useState } from "react"

import { QUOTA_POLL_MS as POLL_MS } from "@/attention/quota-store"
import { providerAccountsSources, readProviderAccounts, settledRow, type ProviderAccountsSource, type NodeProviderAccounts } from "@/provider-accounts/fleet"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { hubName, listedNodes, StoreContext, useApp } from "@/store"

const READING_POLL_MS = 1_000
const OWN_LISTING: Listing = { sources: [{ node: SELF_NODE, label: "", skipped: null }], key: "" }

/** The machines a load reads, and what about them makes a change of the live list read again. */
interface Listing {
  sources: ProviderAccountsSource[]
  key: string
}

/** What to read: `fresh` asks the server for its node list first, as a poll or a refresh does. */
type ListSources = (fresh: boolean) => Promise<Listing>

interface Loader {
  load: (requestReading: boolean, fresh: boolean, invalidate?: boolean) => Promise<void>
  /** When the last load started, null before the first. */
  startedAt: () => number | null
  /** Reads again when the live list changed to `key` since the last load listed its machines. */
  changed: (key: string) => void
}

const IDLE: Loader = { load: async () => {}, startedAt: () => null, changed: () => {} }

/**
 * The accounts of each machine `list` names, polled while `active`, each machine shown as soon as it answers, and
 * `sources`, every machine the latest load reads, answered or not. A caller
 * that pauses, as a screen out of focus or an app in the background does, polls again when it resumes, at once if the
 * last load is a poll interval old. A change of `changed` reads again at once. While a machine says it is reading
 * its quota, the list is read again every second, and `busy` stays true. `refreshOnOpen` asks every machine for new
 * readings with the first load. Unmounting cancels every request in flight and every one still waiting its turn.
 */
function usePolledProviderAccounts(active: boolean, list: ListSources, changed: string, refreshOnOpen = false) {
  const client = useApp(state => state.providerAccountsClient)
  const store = useContext(StoreContext)!
  const [result, setResult] = useState({ nodes: null as NodeProviderAccounts[] | null, sources: null as ProviderAccountsSource[] | null, busy: true })
  const cached = useApp(state => result.busy ? null : state.quotaNodes)
  const loader = useRef(IDLE)
  const listNow = useRef(list)
  listNow.current = list
  useEffect(() => {
    const cancel = new AbortController()
    let pending = false
    let startedAt: number | null = null
    let again = false
    let listing = false
    let listedKey: string | null = null
    let read: NodeProviderAccounts[] = []
    async function load(requestReading: boolean, fresh: boolean, invalidate = false) {
      if (pending) {
        again = true
        return
      }
      pending = true
      startedAt = Date.now()
      setResult(previous => ({ ...previous, busy: true }))
      try {
        listing = true
        const { sources, key } = await listNow.current(fresh).finally(() => { listing = false })
        listedKey = key
        let shown = read
        const onRow = (row: NodeProviderAccounts) => {
          shown = settledRow(shown, row, sources)
          setResult({ nodes: shown, sources, busy: true })
        }
        read = await readProviderAccounts({
          refresh: client.refresh,
          list: (node, signal) => {
            const state = store.getState()
            const cached = state.quotaNodes[node]
            if (fresh && !requestReading && cached?.value && !cached.failures && cached.due > Date.now()) return Promise.resolve(cached.value)
            return state.quotaList(node, signal, requestReading || invalidate)
          },
        }, sources, read, requestReading, { signal: cancel.signal, onRow })
        if (!cancel.signal.aborted) setResult({ nodes: read, sources, busy: false })
      } catch (cause) {
        if (!cancel.signal.aborted) throw cause
      } finally {
        pending = false
      }
      if (again && !cancel.signal.aborted) {
        again = false
        await load(false, false)
      }
    }
    setResult({ nodes: null, sources: null, busy: true })
    loader.current = {
      load,
      startedAt: () => startedAt,
      changed: (key) => {
        if (!listing && listedKey !== null && key !== listedKey) void load(false, false)
      },
    }
    return () => {
      cancel.abort()
      loader.current = IDLE
    }
  }, [client, store])
  useEffect(() => {
    if (!active) return
    const { load, startedAt } = loader.current
    const last = startedAt()
    const wait = last === null ? 0 : Math.max(0, last + POLL_MS - Date.now())
    if (wait === 0) void load(refreshOnOpen && last === null, last !== null)
    let timer = setTimeout(function poll() {
      void load(false, true)
      timer = setTimeout(poll, POLL_MS)
    }, wait === 0 ? POLL_MS : wait)
    return () => clearTimeout(timer)
  }, [client, active])
  useEffect(() => {
    if (active) loader.current.changed(changed)
  }, [changed, active])
  const reading = !result.busy && (result.nodes?.some(row => row.problem === null && row.providerAccounts?.refreshing === true) ?? false)
  useEffect(() => {
    if (!active || !reading) return
    const timer = setTimeout(() => void loader.current.load(false, false), READING_POLL_MS)
    return () => clearTimeout(timer)
  }, [active, reading, result])
  return {
    ...result,
    nodes: result.nodes?.map(row => {
      if (!cached) return row
      const current = cached[row.node]
      if (!current?.value) return { ...row, providerAccounts: null, readAt: null }
      return current.value === row.providerAccounts ? row : { ...row, providerAccounts: current.value }
    }) ?? null,
    busy: result.busy || reading,
    refresh: () => void loader.current.load(true, true),
    /** Reads the list again without asking for new readings, as after a change. */
    reload: () => loader.current.load(false, false, true),
  }
}

/** The accounts of the server's own machine, as `/providers` in its TUI lists them. */
export function useProviderAccounts(active = true) {
  const { nodes, busy, refresh } = usePolledProviderAccounts(active, async () => OWN_LISTING, "")
  const own = nodes?.[0]
  return { data: own?.providerAccounts ?? null, error: own?.problem?.text ?? null, busy, refresh }
}

/** What links each paired node, and whether it lets this server manage it: a change reads again. */
function managementKey(nodes: readonly LinkedNode[]): string {
  return nodes.map(node => `${node.id}:${node.online}:${node.managed}:${node.revoked_at}`).join(",")
}

/** The accounts of the server's own machine and of each paired node, or of `only` that machine, read from every
 * node that lets this server manage it. A node that does not, or is offline or incompatible, lists why. Each poll and
 * refresh lists the nodes again first, so a node handed to this server since is read too. `refreshOnOpen` asks for
 * new readings with the first load. */
export function useFleetProviderAccounts(active = true, only?: NodeId, refreshOnOpen = false) {
  const store = useContext(StoreContext)!
  const changed = useApp(state => managementKey(listedNodes(state)))
  return usePolledProviderAccounts(active, async (fresh) => {
    if (fresh || store.getState().nodeListing === null) await store.getState().refreshNodes()
    const state = store.getState()
    const nodes = listedNodes(state)
    const sources = providerAccountsSources(hubName(state), nodes)
    return { sources: only === undefined ? sources : sources.filter(source => source.node === only), key: managementKey(nodes) }
  }, changed, refreshOnOpen)
}
