import { useContext, useEffect, useMemo, useRef, useState } from "react"

import { loginRisks, quotaRisks, STALE_MS, type LoginRisk, type QuotaMachine, type QuotaRisk } from "@/attention/quota-model"
import { QUOTA_POLL_MS } from "@/attention/quota-store"
import { NODE_OFFLINE, providerAccountsSources } from "@/provider-accounts/fleet"
import { hubName, listedNodes, StoreContext, useApp, type AppState } from "@/store"

export type { LoginRisk, QuotaRisk } from "@/attention/quota-model"

const JITTER_MS = 5_000
const MAX_DELAY_MS = 2_147_483_647
const sources = (state: AppState) => providerAccountsSources(hubName(state), listedNodes(state))
const managementKey = (state: AppState) => JSON.stringify(sources(state).map(({ node, skipped }) => [node, skipped]))

/** Read cached listings only. Each GET publishes independently, even if another machine never answers. */
function useQuotaPoll(active: boolean) {
  const store = useContext(StoreContext)!
  const online = useApp(state => state.connection === "online")
  const hub = useApp(state => state.info?.node_id)
  const listing = useApp(state => state.nodeListing)
  const changed = useMemo(() => managementKey(store.getState()), [listing, store])
  const previous = useRef<string | null>(null)
  useEffect(() => {
    if (!online) previous.current = null
    if (!online || !active) return
    const force = changed !== previous.current
    previous.current = changed
    const cancel = new AbortController()
    const { signal } = cancel
    let timer: ReturnType<typeof setTimeout>
    const poll = (immediate: boolean) => {
      const state = store.getState()
      const now = Date.now()
      const due = (at = 0) => immediate || at <= now + JITTER_MS
      if (due(state.quotaHub?.due)) void state.quotaFleet(signal).catch(() => {})
      for (const { node, skipped } of sources(state)) {
        if (!skipped && due(state.quotaNodes[node]?.due)) void state.quotaList(node, signal).catch(() => {})
      }
      if (!state.nodeListing || !immediate) void state.refreshNodes(signal)
      timer = setTimeout(() => poll(false), QUOTA_POLL_MS + Math.random() * JITTER_MS)
    }
    // Defer until committed, avoiding a duplicate first pass under StrictMode.
    void Promise.resolve().then(() => { if (!signal.aborted) poll(force) })
    return () => {
      clearTimeout(timer)
      cancel.abort()
    }
  }, [store, active, online, changed, hub])
}

type Coverage = "checking" | "ready" | "stale" | "unavailable"

export function useQuotaRisks(active: boolean): { risks: QuotaRisk[]; logins: LoginRisk[]; state: Coverage } {
  useQuotaPoll(active)
  const connection = useApp(state => state.connection)
  const hubId = useApp(state => state.info?.node_id)
  const label = useApp(hubName)
  const hub = useApp(state => state.quotaHub)
  const nodes = useApp(state => state.quotaNodes)
  const listing = useApp(state => state.nodeListing)
  const failed = useApp(state => state.nodesError !== null)
  const [tick, wake] = useState(0)
  const running = active && connection === "online"
  const result = useMemo(() => {
    const now = Date.now()
    const machines: QuotaMachine[] = []
    let checking = !hub || (!listing && !failed)
    let incomplete = !running || failed || !!hub?.failures || listing?.kind === "unavailable"
    for (const { node, skipped, label: machine } of providerAccountsSources(label, listedNodes({ nodeListing: listing }))) {
      if (skipped && skipped !== NODE_OFFLINE) continue
      const cached = nodes[node]
      checking ||= !cached && !skipped
      const stale = !running || !!skipped || !!cached?.failures
      incomplete ||= stale
      if (cached?.value) machines.push({ node, label: machine, accounts: cached.value, stale })
    }
    const risks = quotaRisks(machines, hub?.value?.provider_accounts, label, !running || !!hub?.failures, now, hubId)
    const state: Coverage = checking && running ? "checking" : !hub?.value && !machines.length ? "unavailable"
      : incomplete || risks.some(risk => risk.stale) ? "stale" : "ready"
    return { risks, logins: loginRisks(machines, now), state }
  }, [hub, nodes, listing, label, hubId, failed, running, tick])
  useEffect(() => {
    if (!running) return
    let reset = Infinity
    for (const risk of result.risks) {
      if (risk.resetsAt !== null) reset = Math.min(reset, risk.resetsAt)
      if (!risk.stale && risk.observedAt !== null) reset = Math.min(reset, risk.observedAt + STALE_MS)
    }
    if (!Number.isFinite(reset)) return
    const timer = setTimeout(() => wake(value => value + 1), Math.min(MAX_DELAY_MS, Math.max(0, reset - Date.now())))
    return () => clearTimeout(timer)
  }, [running, result])
  return result
}
