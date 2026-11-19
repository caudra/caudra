import { useEffect, useRef, useState } from "react"
import { useApp } from "@/store"
import type { RequestRef, SearchQuery, SearchResult } from "@/integrations/schema"
import { sameHost } from "@/integrations/connection"
import { chunks, SEARCH_BATCH, SEARCH_CAP, SEARCH_PAGE, SEARCH_STALE_MS, type SearchBatch, type SearchRow } from "./search-model"
import { requestKey } from "./sweep-model"

type Page = { rows: SearchRow[]; cursor: string | null; errors: SearchResult["errors_by_repo"] }
type Snapshot = { pages: Record<string, Page>; failures: Record<string, string>; busy: boolean; loaded: boolean; capped: boolean }
const EMPTY: Snapshot = { pages: {}, failures: {}, busy: false, loaded: false, capped: false }
type Query = Omit<SearchQuery, "repos" | "cursor" | "limit">

export function useRequestSearch(batches: SearchBatch[], query: Query, shown: boolean, valid: boolean) {
  const client = useApp(state => state.integrationsClient)
  const [snapshot, setSnapshot] = useState<Snapshot>(EMPTY)
  const current = useRef(snapshot)
  const generation = useRef(0)
  const lastRead = useRef(0)
  const settings = useRef({ batches, query, shown, valid })
  settings.current = { batches, query, shown, valid }
  const key = JSON.stringify([batches, query, valid])
  const update = (value: Snapshot) => { current.current = value; setSnapshot(value) }
  const run = async (more = false) => {
    const { batches, query, valid } = settings.current
    if (!valid || !batches.length || current.current.busy) return
    const token = ++generation.current
    const before = current.current
    const count = Object.values(before.pages).reduce((sum, page) => sum + page.rows.length, 0)
    const candidates = batches.filter(batch => !more || !before.pages[batch.key] || before.pages[batch.key]?.cursor !== null)
    const budget = more ? SEARCH_CAP - count : SEARCH_CAP
    if (!candidates.length || budget <= 0) return
    const selected = candidates.slice(0, budget)
    const limit = Math.min(SEARCH_PAGE, Math.floor(budget / selected.length))
    update({ ...before, busy: true, failures: {} })
    const results = await Promise.all(selected.map(async batch => {
      try {
        const data = await client.search(batch.host, { ...query, repos: batch.repos, cursor: more ? before.pages[batch.key]?.cursor ?? null : null, limit })
        return { batch, data }
      } catch (error) { return { batch, error: error instanceof Error ? error.message : String(error) } }
    }))
    if (generation.current !== token) return
    const pages = { ...before.pages }
    const failures: Record<string, string> = {}
    const fresh: SearchRow[] = []
    let capped = false
    for (const result of results) {
      if (result.error !== undefined) { failures[result.batch.key] = result.error; continue }
      const { batch, data } = result
      if (!data) continue
      const rows = data.entries.filter(row => batch.repos.includes(row.repo)).map(row => ({ ...row, host: batch.host }))
      fresh.push(...rows)
      const previous = before.pages[batch.key]?.rows ?? []
      const merged = [...new Map([...(more ? previous : previous.filter(row => data.errors_by_repo[row.repo])), ...rows].map(row => [requestKey(row), row])).values()]
      pages[batch.key] = { rows: merged, cursor: data.cursor, errors: data.errors_by_repo }
    }
    let remaining = SEARCH_CAP
    for (const batch of batches) {
      const page = pages[batch.key]
      if (!page) continue
      if (page.rows.length > remaining) capped = true
      pages[batch.key] = { ...page, rows: page.rows.slice(0, remaining) }
      remaining -= pages[batch.key]!.rows.length
    }
    lastRead.current = Date.now()
    update({ pages, failures, capped, busy: false, loaded: true })
    const hosts = [...new Set(fresh.map(row => row.host))]
    await Promise.all(hosts.flatMap(host => chunks(fresh.filter(row => sameHost(row.host, host)), SEARCH_BATCH).map(async rows => {
      try {
        const stats = await client.stats(host, rows.map(({ repo, number }) => ({ repo, number })))
        if (generation.current !== token) return
        const counts = new Map(stats.items.map(item => [requestKey({ ...item, host }), item]))
        const updated = Object.fromEntries(Object.entries(current.current.pages).map(([key, page]) => [key, { ...page, rows: page.rows.map(row => ({ ...row, ...counts.get(requestKey(row)) })) }]))
        update({ ...current.current, pages: updated })
      } catch {}
    })))
  }
  const runRef = useRef(run)
  runRef.current = run
  useEffect(() => {
    generation.current++
    lastRead.current = 0
    update(EMPTY)
    if (settings.current.shown) void runRef.current()
    return () => { generation.current++ }
  }, [key, client])
  useEffect(() => {
    const refreshIfStale = () => {
      if (settings.current.shown && !document.hidden && Date.now() - lastRead.current >= SEARCH_STALE_MS) void runRef.current()
    }
    refreshIfStale()
    window.addEventListener("focus", refreshIfStale)
    document.addEventListener("visibilitychange", refreshIfStale)
    return () => { window.removeEventListener("focus", refreshIfStale); document.removeEventListener("visibilitychange", refreshIfStale) }
  }, [shown])
  const rows = Object.values(snapshot.pages).flatMap(page => page.rows)
  const patch = (ref: RequestRef, change: Partial<SearchRow>) => {
    const pages = Object.fromEntries(Object.entries(current.current.pages).map(([key, page]) => [key, { ...page, rows: page.rows.map(row => requestKey(row) === requestKey(ref) ? { ...row, ...change } : row).filter(row => settings.current.query.state === "all" || row.state === settings.current.query.state) }]))
    update({ ...current.current, pages })
  }
  const refresh = () => {
    if (current.current.busy) { generation.current++; update({ ...current.current, busy: false }) }
    void runRef.current()
  }
  const more = Object.keys(snapshot.pages).length > 0 && batches.some(batch => !snapshot.pages[batch.key] || snapshot.pages[batch.key]?.cursor !== null)
  const errors = batches.flatMap(batch => Object.entries(snapshot.pages[batch.key]?.errors ?? {}).map(([repo, error]) => ({ host: batch.host, repo, message: error.error })))
  return { rows, busy: snapshot.busy, loaded: snapshot.loaded, errors, failures: Object.values(snapshot.failures), more, capped: snapshot.capped || rows.length >= SEARCH_CAP, refresh, patch, loadMore: () => { void runRef.current(true) } }
}
