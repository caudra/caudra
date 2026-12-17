import { useCallback, useEffect, useRef, useState } from "react"

import type { workbenchClient } from "@/workbench/client"
import { errorMessage } from "@/lib/error-message"
import { sharedBy } from "@/lib/share"
import type { GitGraph, GraphQuery } from "@/workbench/schema"
import { rowGraph, type GraphRow, type RowGraph } from "./lanes"
import { originTarget } from "./origin"
import type { OriginTarget } from "#web/sessions/origin-chip"

export const PAGE = 100
/** Rows a virtualized graph renders past each edge of its viewport. */
export const OVERSCAN = 10
/** How many pages a search or a jump to a commit reads looking for it before it gives up. */
export const MAX_SEEK_PAGES = 20
export const MAX_PAGE = 200
const KEPT_GRAPHS = 8

type Client = ReturnType<typeof workbenchClient>
export type GraphCommit = GitGraph["commits"][number]
/** A row of the graph and its commit, which an incoming or outgoing row lacks,
 * and the session that made the commit, where Caudra recorded one. */
export type GraphItem = { row: GraphRow; commit: GraphCommit | null; origin?: OriginTarget }
export type GraphState = {
  items: GraphItem[]
  next: number | null
  head: string | null
  upstream: GitGraph["upstream"]
  shallow: boolean
  loading: boolean
  error: string | null
  /** The query, as JSON, that the rows answer. */
  query: string
}

const EMPTY: GraphState = { items: [], next: null, head: null, upstream: null, shallow: false, loading: true, error: null, query: "" }

/** What names an item among the rows: its commit, or which marker row it is. */
export const itemKey = ({ commit, row }: GraphItem) => commit?.id ?? row.kind

const itemGraphs = new WeakMap<GraphItem, RowGraph>()

/** The lanes of `item`, the same object for as long as the item lives, so a
 * row a further page left alone keeps its props. */
export function itemGraph(item: GraphItem): RowGraph {
  let graph = itemGraphs.get(item)
  if (!graph) itemGraphs.set(item, graph = rowGraph(item.row, item.commit?.parents.length ?? 0, item.commit?.boundary, item.commit?.remote_only))
  return graph
}

/** The rows of `page`, each with its commit and the session that made it. */
export function graphItems(page: GitGraph, client: Client): GraphItem[] {
  const commits = new Map(page.commits.map(commit => [commit.id, commit]))
  return page.layout.rows.map(row => {
    const origin = row.id === null ? undefined : page.origins[row.id]
    return { row, commit: row.id === null ? null : commits.get(row.id) ?? null, ...origin ? { origin: originTarget(origin, client) } : {} }
  })
}

export async function readTop(client: Client, query: GraphQuery, count: number): Promise<GitGraph> {
  const first = await client.graph({ ...query, offset: 0, limit: Math.min(MAX_PAGE, count) })
  const commits = [...first.commits]
  const rows = [...first.layout.rows]
  const origins = { ...first.origins }
  let page = first
  let lanes = first.layout.max_lanes
  while (page.next !== null && commits.length < count) {
    page = await client.graph({ ...query, offset: page.next, limit: Math.min(MAX_PAGE, count - commits.length) })
    commits.push(...page.commits)
    rows.push(...page.layout.rows)
    Object.assign(origins, page.origins)
    lanes = Math.max(lanes, page.layout.max_lanes)
  }
  return { ...first, commits, origins, next: page.next, shallow: page.shallow, layout: { rows, max_lanes: lanes } }
}

export function keepLatest<K, V>(map: Map<K, V>, key: K, value: V, limit: number) {
  map.delete(key)
  map.set(key, value)
  if (map.size > limit) map.delete(map.keys().next().value!)
}

export function mapIn<V>(maps: WeakMap<object, Map<string, V>>, scope: object): Map<string, V> {
  let map = maps.get(scope)
  if (!map) maps.set(scope, map = new Map())
  return map
}

type Kept = { state: GraphState; shown: number }
export type KeepAs = { scope: object; name: string }

const kept = new WeakMap<object, Map<string, Kept>>()

/** The graph of `query`, a page at a time. A change of `reload` reads it
 * again from the top, as many commits as were shown, so the scroll stays,
 * and keeps each item that reads back unchanged. A change while such a read
 * runs reads once more after it, so a busy repository still shows its rows.
 * Showing the view again reads nothing unless `reload` moved meanwhile.
 * Under `keepAs`, a view that opens again starts from the rows it showed last.
 * It reads as loading until the rows answer the latest query. */
export function useGraph(client: Client, query: GraphQuery, reload: string, keepAs?: KeepAs) {
  const key = JSON.stringify(query)
  const scope = keepAs?.scope
  const name = keepAs?.name
  const [restored] = useState(() => {
    const found = scope === undefined || name === undefined ? undefined : kept.get(scope)?.get(name)
    return found?.state.query === key ? found : undefined
  })
  const [state, setState] = useState(restored?.state ?? EMPTY)
  const [retry, setRetry] = useState(0)
  const request = useRef(0)
  const shown = useRef(restored?.shown ?? 0)
  const atEnd = useRef(restored?.state.next === null)
  const shownKey = useRef(key)
  const asked = useRef<{ client: Client; target: string } | null>(null)
  const reading = useRef<number | null>(null)
  const again = useRef(false)
  useEffect(() => {
    const target = `${key}\n${reload}`
    if (asked.current?.client === client && asked.current.target === target) return
    const fresh = shownKey.current !== key
    if (!fresh && reading.current !== null) { again.current = true; return }
    asked.current = { client, target }
    const id = ++request.current
    if (fresh) { shownKey.current = key; shown.current = 0; again.current = false; setState({ ...EMPTY, query: key }) }
    else setState(previous => ({ ...previous, loading: true, error: null }))
    reading.current = id
    const limit = shown.current + (atEnd.current ? PAGE : 0)
    readTop(client, query, Math.max(PAGE, limit)).then(page => {
      if (id !== request.current) return
      const next = graphItems(page, client)
      shown.current = page.commits.length
      atEnd.current = page.next === null
      setState(previous => ({ items: sharedBy(previous.items, next, itemKey), next: page.next, head: page.head, upstream: page.upstream, shallow: page.shallow, loading: false, error: null, query: key }))
    }, error => {
      if (id !== request.current) return
      asked.current = null
      setState(previous => ({ ...previous, loading: false, error: errorMessage(error) }))
    }).finally(() => {
      if (reading.current !== id) return
      reading.current = null
      if (again.current) { again.current = false; setRetry(count => count + 1) }
    })
  }, [client, key, reload, retry])
  useEffect(() => {
    if (scope === undefined || name === undefined || state.loading || state.error !== null || state.query !== key) return
    keepLatest(mapIn(kept, scope), name, { state, shown: shown.current }, KEPT_GRAPHS)
  }, [scope, name, state, key])
  const more = useCallback(() => {
    if (state.loading || state.next === null || reading.current !== null) return
    const id = ++request.current
    setState(previous => ({ ...previous, loading: true }))
    client.graph({ ...query, offset: state.next, limit: PAGE }).then(page => {
      if (id !== request.current) return
      shown.current += page.commits.length
      atEnd.current = page.next === null
      setState(previous => ({ ...previous, items: [...previous.items, ...graphItems(page, client)], next: page.next, loading: false }))
    }, error => { if (id === request.current) setState(previous => ({ ...previous, loading: false, error: errorMessage(error) })) })
  }, [client, key, state.loading, state.next])
  return { ...state, loading: state.loading || state.query !== key, more }
}

/** Reads further pages while `seeking` names something the loaded rows lack,
 * up to `MAX_SEEK_PAGES` for each thing sought. True once it gave up. */
export function useSeek(seeking: string | null, graph: ReturnType<typeof useGraph>) {
  const [seek, setSeek] = useState({ key: "", pages: 0 })
  const pages = seek.key === seeking ? seek.pages : 0
  const { loading, next, more } = graph
  useEffect(() => {
    if (seeking === null || loading || next === null || pages >= MAX_SEEK_PAGES) return
    setSeek({ key: seeking, pages: pages + 1 })
    more()
  }, [seeking, loading, next, more, pages])
  return seeking !== null && (next === null || pages >= MAX_SEEK_PAGES) && !loading
}
