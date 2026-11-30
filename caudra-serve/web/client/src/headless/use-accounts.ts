import { useEffect, useRef, useState } from "react"

import { accountsSources, readAccounts, type AccountsSource, type NodeAccounts } from "@/accounts/fleet"
import { SELF_NODE } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { hubName, useApp } from "@/store"

const POLL_MS = 60_000
const NO_NODES: LinkedNode[] = []
const OWN_SOURCES: AccountsSource[] = [{ node: SELF_NODE, label: "", skipped: null }]

interface Loader {
  load: (requestReading: boolean) => Promise<void>
  /** When the last load started, null before the first. */
  startedAt: () => number | null
}

const IDLE: Loader = { load: async () => {}, startedAt: () => null }

/**
 * The accounts of each machine `sources` names, polled while `active`. A caller that pauses, as a screen out of focus
 * or an app in the background does, polls again when it resumes, at once if the last load is a poll interval old.
 * A change of `changed` lists again at once.
 */
function usePolledAccounts(active: boolean, sources: () => AccountsSource[], changed: string) {
  const client = useApp(state => state.accountsClient)
  const [result, setResult] = useState({ nodes: null as NodeAccounts[] | null, busy: true })
  const loader = useRef(IDLE)
  const sourcesNow = useRef(sources)
  sourcesNow.current = sources
  useEffect(() => {
    let mounted = true
    let pending = false
    let startedAt: number | null = null
    let again = false
    let read: NodeAccounts[] = []
    async function load(requestReading: boolean) {
      if (pending) {
        again = true
        return
      }
      pending = true
      startedAt = Date.now()
      setResult(previous => ({ ...previous, busy: true }))
      try {
        read = await readAccounts(client, sourcesNow.current(), read, requestReading)
        if (mounted) setResult({ nodes: read, busy: false })
      } finally {
        pending = false
      }
      if (again && mounted) {
        again = false
        await load(false)
      }
    }
    setResult({ nodes: null, busy: true })
    loader.current = { load, startedAt: () => startedAt }
    return () => { mounted = false; loader.current = IDLE }
  }, [client])
  useEffect(() => {
    if (!active) return
    const { load, startedAt } = loader.current
    const last = startedAt()
    const wait = last === null ? 0 : Math.max(0, last + POLL_MS - Date.now())
    if (wait === 0) void load(false)
    let timer = setTimeout(function poll() {
      void load(false)
      timer = setTimeout(poll, POLL_MS)
    }, wait === 0 ? POLL_MS : wait)
    return () => clearTimeout(timer)
  }, [client, active])
  const seen = useRef(changed)
  useEffect(() => {
    if (seen.current === changed) return
    seen.current = changed
    if (active) void loader.current.load(false)
  }, [changed, active])
  return { ...result, refresh: () => void loader.current.load(true) }
}

/** The accounts of the server's own machine, as `/accounts` in its TUI lists them. */
export function useAccounts(active = true) {
  const { nodes, busy, refresh } = usePolledAccounts(active, () => OWN_SOURCES, "")
  const own = nodes?.[0]
  return { data: own?.accounts ?? null, error: own?.problem?.text ?? null, busy, refresh }
}

/** What links each paired node, and whether it lets this server manage it: a change lists again. */
function managementKey(nodes: readonly LinkedNode[]): string {
  return nodes.map(node => `${node.id}:${node.online}:${node.managed}:${node.revoked_at}`).join(",")
}

/** The accounts of the server's own machine and of each paired node, read from every node that lets this server
 * manage it. A node that does not, or is offline or too old, lists why. */
export function useFleetAccounts(active = true) {
  const hub = useApp(hubName)
  const listing = useApp(state => state.nodeListing)
  const refreshNodes = useApp(state => state.refreshNodes)
  const nodes = listing?.kind === "listed" ? listing.nodes : NO_NODES
  useEffect(() => {
    if (listing === null) void refreshNodes()
  }, [listing, refreshNodes])
  return usePolledAccounts(active, () => accountsSources(hub, nodes), managementKey(nodes))
}
